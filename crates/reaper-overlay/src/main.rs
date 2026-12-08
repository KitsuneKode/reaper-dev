mod bridge_client;
mod fixed_thumb;
mod fonts;
mod freeze_shot;
mod glass;
mod hypr;
mod icons;
mod mark_spec;
mod ocr;
mod overlay_socket;
mod park;
mod pill_drag;
mod pins_tray;
mod provenance;
mod quick_annotate;
mod sfx;
mod text_scale;
mod toast;
#[allow(dead_code)] // The generator emits the full shared palette for native painting.
mod tokens_gen;

use bridge_client::{
    runtime_dir, BridgeAudioInventory, BridgeCameraInventory, BridgeClient, BridgeStatus,
    HyprWindowItem, RegionRect, StartRecordPayload,
};
use glass::{GlassTheme, Rgba, EAR_WIDTH};
use gtk4::accessible::Property as A11y;
use gtk4::cairo;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{gdk, gio};
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, ContentFit, DrawingArea,
    EventControllerKey, EventControllerMotion, EventSequenceState, GestureClick, Label,
    Orientation, Overflow, Overlay, Picture, Popover, PositionType, Revealer,
    RevealerTransitionType, Stack, StackTransitionType, StateFlags, Switch, Widget,
    STYLE_PROVIDER_PRIORITY_USER,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use icons::{Icon, IconView};
use pins_tray::{CaptureKind, PinsTray, Placement, Prefs};
use provenance::Source;
use serde::{Deserialize, Serialize};
use sfx::Sound;
use std::cell::{Cell, RefCell};
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const OVERLAY_CSS: &str = concat!(
    include_str!("../../../tokens/overlay-tokens.css"),
    "\n",
    include_str!("theme.css")
);
const DEFAULT_BOTTOM: i32 = 28;
const TRAY_GAP: i32 = 10;
const SLIDE_MS: f64 = tokens_gen::DUR_BASE_MS as f64;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum PillSource {
    Region,
    Window,
    Screen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum StopState {
    Ready,
    Pending,
    Failed,
}

impl PillSource {
    const ALL: [Self; 3] = [Self::Region, Self::Window, Self::Screen];

    fn as_str(self) -> &'static str {
        match self {
            Self::Screen => "screen",
            Self::Region => "region",
            Self::Window => "window",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == raw)
    }

    fn index(self) -> usize {
        match self {
            Self::Region => 0,
            Self::Window => 1,
            Self::Screen => 2,
        }
    }

    fn icon(self) -> Icon {
        match self {
            Self::Region => Icon::SourceArea,
            Self::Window => Icon::SourceWindow,
            Self::Screen => Icon::SourceMonitor,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Region => "Region",
            Self::Window => "Window",
            Self::Screen => "Monitor",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Region => "Drag out the region to record",
            Self::Window => "Focused window · click again to pick one",
            Self::Screen => "Pill display · click again to pick one",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PillState {
    source: PillSource,
    selected_display: Option<String>,
    selected_window: Option<String>,
    system_audio: bool,
    mic_enabled: bool,
    selected_output: Option<String>,
    selected_mic: Option<String>,
    selected_app_audio: Option<String>,
    webcam_enabled: bool,
    selected_camera: Option<String>,
    auto_zoom: bool,
    follow_monitor: bool,
    recording: bool,
    starting: bool,
    saving: bool,
    pause_pending: bool,
    stop: StopState,
    status_misses: u32,
    /// The bridge went silent mid-recording, so `recording` was cleared without a
    /// confirmed stop. The pill keeps asking, more slowly, until the bridge answers.
    lost: bool,
    paused: bool,
    elapsed_ms: u64,
    popover_open: bool,
    #[serde(skip, default = "Instant::now")]
    last_visible_at: Instant,
}

impl Default for PillState {
    fn default() -> Self {
        Self {
            source: PillSource::Region,
            selected_display: None,
            selected_window: None,
            system_audio: true,
            mic_enabled: true,
            selected_output: None,
            selected_mic: None,
            selected_app_audio: None,
            webcam_enabled: false,
            selected_camera: None,
            auto_zoom: true,
            follow_monitor: false,
            recording: false,
            starting: false,
            saving: false,
            pause_pending: false,
            stop: StopState::Ready,
            status_misses: 0,
            lost: false,
            paused: false,
            elapsed_ms: 0,
            popover_open: false,
            last_visible_at: Instant::now(),
        }
    }
}

impl PillState {
    fn audio_mode(&self) -> String {
        match (self.system_audio, self.mic_enabled) {
            (true, true) => "both".into(),
            (true, false) => "system".into(),
            (false, true) => "mic".into(),
            (false, false) => "none".into(),
        }
    }

    fn sync_recording_status(&mut self, status: BridgeStatus) {
        if self.stop == StopState::Pending || (self.stop == StopState::Failed && !status.recording)
        {
            return;
        }
        self.recording = status.recording;
        self.saving = status.phase == "stopping";
        self.paused = status.paused;
        self.elapsed_ms = status.elapsed_ms;
    }

    /// Folds one status poll in. A failed poll is not "stopped": the last confirmed
    /// `recording` holds (and the Stop control with it) until the bridge has been silent for
    /// more than `MAX_STATUS_MISSES` polls in a row. Then the recording counts as `lost`
    /// until the bridge answers again.
    fn poll_result(&mut self, result: Result<BridgeStatus, String>) {
        match result {
            Ok(status) => {
                self.status_misses = 0;
                self.lost = false;
                self.sync_recording_status(status);
            }
            Err(_) => {
                self.status_misses = self.status_misses.saturating_add(1);
                if self.status_misses > bridge_client::MAX_STATUS_MISSES {
                    let was = self.recording;
                    self.sync_recording_status(BridgeStatus::default());
                    self.lost |= was && !self.recording;
                }
            }
        }
    }

    /// The bridge said the recording is over, so a pill the recording moved or hid can
    /// come back. A silent bridge never counts: the recording may still be running.
    fn stop_confirmed(&self) -> bool {
        !self.recording && !self.lost && !self.saving && !self.starting
    }
}

/// One poll every `LOST_POLL_EVERY` ticks while the bridge is silent after a recording.
const LOST_POLL_EVERY: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollTick {
    /// Ask the bridge for its status.
    Ask,
    /// Skip this tick.
    Wait,
    /// Nothing is recording: the idle exit may run.
    Idle,
}

/// Wakes the overlay's poll timer once it exists; set when the timer is built.
type WakeSlot = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

/// How often the overlay looks at the bridge and the pill while it is awake.
const POLL_EVERY: Duration = Duration::from_millis(500);
/// A shot that takes this long says "Saving…", but only once its pixels are read.
const SAVING_DELAY: Duration = Duration::from_millis(300);
const SAVING_CHECK: Duration = Duration::from_millis(100);
/// An idle overlay stays awake this long after a command, for the replies it may bring.
const POLL_GRACE: Duration = Duration::from_secs(3);
/// When an asleep overlay looks again whether it may exit, at the soonest.
const IDLE_RECHECK: Duration = Duration::from_secs(5);

/// Nothing records, the pill is hidden and no command came in lately: the overlay stops its
/// timer and is woken by a command, the pill showing or a recording starting.
fn should_sleep(pill_visible: bool, parked: bool, starting: bool, since_command: Duration) -> bool {
    !pill_visible && !parked && !starting && since_command >= POLL_GRACE
}

/// How long an asleep overlay waits before it checks its idle exit again; `None` when it
/// never exits on its own.
fn idle_recheck(idle_exit_secs: u64, since_command: Duration) -> Option<Duration> {
    (idle_exit_secs > 0).then(|| {
        Duration::from_secs(idle_exit_secs)
            .saturating_sub(since_command)
            .max(IDLE_RECHECK)
    })
}

fn poll_tick(recording: bool, lost: bool, tick: u32) -> PollTick {
    if recording || (lost && tick.is_multiple_of(LOST_POLL_EVERY)) {
        PollTick::Ask
    } else if lost {
        PollTick::Wait
    } else {
        PollTick::Idle
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct PillPos {
    left: i32,
    bottom: i32,
}

fn pill_pos_path() -> PathBuf {
    pins_tray::reaper_state_dir().join("pill-pos.json")
}

#[derive(Default, Serialize, Deserialize)]
struct DisplayPositions {
    displays: std::collections::BTreeMap<String, [f64; 2]>,
}

fn load_pill_pos(path: &Path, monitor: Option<&gdk::Monitor>) -> Option<PillPos> {
    let bytes = fs::read(path).ok()?;
    if let Ok(positions) = serde_json::from_slice::<DisplayPositions>(&bytes) {
        let monitor = monitor?;
        let connector = monitor.connector()?;
        let [left, bottom] = positions.displays.get(connector.as_str())?;
        let geometry = monitor_layout(monitor)?;
        return Some(PillPos {
            left: (left * f64::from(geometry.width())).round() as i32,
            bottom: (bottom * f64::from(geometry.height())).round() as i32,
        });
    }
    serde_json::from_slice(&bytes).ok()
}

fn save_pill_pos(path: &Path, pos: Option<PillPos>, monitor: Option<&gdk::Monitor>) {
    let result = if let Some((geometry, connector)) =
        monitor.and_then(|monitor| monitor_layout(monitor).zip(monitor.connector()))
    {
        let mut positions = fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<DisplayPositions>(&bytes).ok())
            .unwrap_or_default();
        if let Some(pos) = pos {
            positions.displays.insert(
                connector.to_string(),
                [
                    f64::from(pos.left) / f64::from(geometry.width().max(1)),
                    f64::from(pos.bottom) / f64::from(geometry.height().max(1)),
                ],
            );
        } else {
            positions.displays.remove(connector.as_str());
        }
        pins_tray::write_private_json(path, &positions)
    } else if let Some(pos) = pos {
        pins_tray::write_private_json(path, &pos)
    } else {
        match fs::remove_file(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    };
    if let Err(error) = result {
        eprintln!("reaper-overlay: couldn't save pill position: {error}");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PillViewport {
    rect: gdk::Rectangle,
    reserved: [i32; 4],
}

impl PillViewport {
    fn bounds(self, size: (i32, i32), gap: i32) -> (PillPos, PillPos) {
        let [left, top, right, bottom] = self.reserved;
        let width = (self.rect.width() - size.0).max(0);
        let height = (self.rect.height() - size.1).max(0);
        let axis = |extent: i32, start: i32, end: i32| {
            let lo = start.clamp(0, extent);
            let hi = (extent - end).clamp(lo, extent);
            let gap = gap.min((hi - lo) / 2);
            (lo + gap, hi - gap)
        };
        let (left, right) = axis(width, left, right);
        let (bottom, top) = axis(height, bottom, top);
        (
            PillPos { left, bottom },
            PillPos {
                left: right,
                bottom: top,
            },
        )
    }

    fn clamp(self, pos: PillPos, size: (i32, i32)) -> PillPos {
        let (min, max) = self.bounds(size, 0);
        PillPos {
            left: pos.left.clamp(min.left, max.left),
            bottom: pos.bottom.clamp(min.bottom, max.bottom),
        }
    }
}

fn pill_viewport(monitor: &gdk::Monitor) -> Option<PillViewport> {
    let connector = monitor.connector()?;
    let output = hypr::monitors().into_iter().find(|m| m.name == connector)?;
    let (x, y, width, height) = output.logical_rect();
    let mut reserved = output.reserved.map(|inset| inset.max(0));
    // A resting island without a reservation still occupies the top strip.
    if reserved[1] == 0 && hypr::has_kuwai_island(&connector) {
        reserved[1] = 64;
    }
    Some(PillViewport {
        rect: gdk::Rectangle::new(x, y, width, height),
        reserved,
    })
}

fn window_pill_viewport(win: &ApplicationWindow) -> Option<PillViewport> {
    pill_viewport(&LayerShell::monitor(win).or_else(|| pill_monitor(win))?)
}

fn pill_monitor(win: &ApplicationWindow) -> Option<gdk::Monitor> {
    LayerShell::monitor(win).or_else(|| {
        let surface = win.surface()?;
        WidgetExt::display(win).monitor_at_surface(&surface)
    })
}

fn monitor_size(win: &ApplicationWindow) -> Option<(i32, i32)> {
    let g = monitor_layout(&LayerShell::monitor(win).or_else(|| pill_monitor(win))?)?;
    Some((g.width(), g.height()))
}

fn gdk_monitors() -> Vec<gdk::Monitor> {
    let Some(display) = gdk::Display::default() else {
        return Vec::new();
    };
    let list = display.monitors();
    (0..list.n_items())
        .filter_map(|i| list.item(i)?.downcast::<gdk::Monitor>().ok())
        .collect()
}

fn monitor_named(name: &str) -> Option<gdk::Monitor> {
    gdk_monitors()
        .into_iter()
        .find(|m| m.connector().as_deref() == Some(name))
}

fn monitor_layout(monitor: &gdk::Monitor) -> Option<gdk::Rectangle> {
    let connector = monitor.connector()?;
    let output = hypr::monitors().into_iter().find(|m| m.name == connector)?;
    let (x, y, width, height) = output.logical_rect();
    Some(gdk::Rectangle::new(x, y, width, height))
}

fn pointer_hypr_monitor(monitors: &[hypr::MonitorInfo]) -> Option<&hypr::MonitorInfo> {
    hypr::cursor_pos()
        .and_then(|point| {
            monitors.iter().find(|monitor| {
                let (x, y, w, h) = monitor.logical_rect();
                point.x >= f64::from(x)
                    && point.x < f64::from(x + w)
                    && point.y >= f64::from(y)
                    && point.y < f64::from(y + h)
            })
        })
        .or_else(|| monitors.iter().find(|monitor| monitor.focused))
}

fn kuwai_hosts_recording() -> bool {
    kuwai_host(true)
}

/// kuwai is running and hosts Reaper (`host-ui`), so its clipboard island shows every copy.
pub(crate) fn kuwai_hosts() -> bool {
    kuwai_host(false)
}

fn kuwai_host(with_controls: bool) -> bool {
    let Ok(host) = fs::read_to_string(runtime_dir().join("host-ui")) else {
        return false;
    };
    let mut lines = host.lines();
    let mut fields = lines.next().unwrap_or_default().split_whitespace();
    if fields.next() != Some("kuwai") {
        return false;
    }
    let Some(pid) = fields.next().and_then(|pid| pid.parse::<u32>().ok()) else {
        return false;
    };
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    if with_controls {
        host_controls_available(lines, &stat)
    } else {
        host_alive(lines, &stat)
    }
}

/// The host process is alive and is the one that wrote the file (same start time).
fn host_alive<'a>(lines: impl Iterator<Item = &'a str>, stat: &str) -> bool {
    host_controls_available(lines.filter(|line| !line.starts_with("controls")), stat)
}

fn host_controls_available<'a>(mut lines: impl Iterator<Item = &'a str>, stat: &str) -> bool {
    let Some((_, fields)) = stat.rsplit_once(") ") else {
        return false;
    };
    let mut fields = fields.split_whitespace();
    if !matches!(fields.next(), Some(state) if state != "Z" && state != "X") {
        return false;
    }
    let start_ticks = fields.nth(18);
    lines.all(|line| {
        let mut words = line.split_whitespace();
        match words.next() {
            Some("controls") => words.next() == Some("1"),
            Some("started") => matches!(words.next(), Some(ticks) if Some(ticks) == start_ticks),
            _ => true,
        }
    })
}

fn pointer_gdk_monitor() -> Option<gdk::Monitor> {
    let monitors = hypr::monitors();
    monitor_named(&pointer_hypr_monitor(&monitors)?.name)
}

fn recording_overlay_monitor() -> Option<gdk::Monitor> {
    let Ok(status) = fs::read_to_string(runtime_dir().join("recording.active")) else {
        return pointer_gdk_monitor().or_else(|| gdk_monitors().into_iter().next());
    };
    let mut fields = status.trim_end_matches('\n').split('\t');
    let connector = fields.nth(6).filter(|name| !name.is_empty())?;
    // Follow records all tracks concurrently; regions and windows may span outputs.
    if fields.next() != Some("display") {
        return None;
    }
    let safe = |monitor: &gdk::Monitor| {
        monitor
            .connector()
            .is_some_and(|name| name.as_str() != connector)
    };
    pointer_gdk_monitor()
        .filter(safe)
        .or_else(|| gdk_monitors().into_iter().find(safe))
}

fn focused_gdk_monitor() -> Option<gdk::Monitor> {
    let monitors = hypr::monitors();
    let focused = monitors.iter().find(|m| m.focused)?;
    monitor_named(&focused.name)
}

fn move_pill_to_monitor(
    win: &ApplicationWindow,
    pos: &Rc<Cell<Option<PillPos>>>,
    target: &gdk::Monitor,
) {
    let current_conn = LayerShell::monitor(win)
        .or_else(|| pill_monitor(win))
        .and_then(|m| m.connector());
    let target_conn = target.connector();
    if current_conn == target_conn {
        return;
    }
    let was_visible = win.is_visible();
    if was_visible {
        win.set_visible(false);
        let win_idle = win.clone();
        let pos_idle = Rc::clone(pos);
        let target_idle = target.clone();
        glib::idle_add_local_once(move || {
            win_idle.set_monitor(Some(&target_idle));
            let applied =
                if let Some((p, viewport)) = pos_idle.get().zip(pill_viewport(&target_idle)) {
                    let clamped = viewport.clamp(p, pill_extent(&win_idle));
                    pos_idle.set(Some(clamped));
                    place_pill(&win_idle, Some(clamped));
                    Some(clamped)
                } else {
                    place_pill(&win_idle, None);
                    None
                };
            win_idle.set_visible(true);
            let win_draw = win_idle.clone();
            glib::idle_add_local_once(move || {
                place_pill(&win_draw, applied);
                win_draw.queue_draw();
            });
        });
        return;
    }
    win.set_monitor(Some(target));
    if let Some((p, viewport)) = pos.get().zip(pill_viewport(target)) {
        let clamped = viewport.clamp(p, pill_extent(win));
        pos.set(Some(clamped));
        place_pill(win, Some(clamped));
    } else {
        place_pill(win, None);
    }
}

fn place_pill(win: &ApplicationWindow, pos: Option<PillPos>) {
    let pos = pos.or_else(|| {
        let viewport = window_pill_viewport(win)?;
        let (min, max) = viewport.bounds(pill_extent(win), 0);
        Some(PillPos {
            left: (min.left + max.left) / 2,
            bottom: (min.bottom + DEFAULT_BOTTOM).min(max.bottom),
        })
    });
    win.set_anchor(Edge::Left, pos.is_some());
    win.set_margin(Edge::Left, pos.map_or(0, |point| point.left));
    win.set_margin(
        Edge::Bottom,
        pos.map_or(DEFAULT_BOTTOM, |point| point.bottom),
    );
}

/// Where the pill was before a recording moved it out of frame, and whether the recording
/// hid it.
struct Parked {
    pos: Option<PillPos>,
    monitor_connector: Option<String>,
    hidden: bool,
}

/// How long the compositor gets to drop a hidden or moved surface before a capture's first
/// frame is taken.
const CAPTURE_SETTLE: Duration = Duration::from_millis(120);

/// How long a capture that just hid the overlay waits for the compositor: nothing if nothing
/// was showing.
fn capture_settle(any_visible: bool) -> Duration {
    if any_visible {
        CAPTURE_SETTLE
    } else {
        Duration::ZERO
    }
}

/// Which floating pins a capture would see.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PinCover {
    /// The capture may land on any monitor.
    All,
    /// Only pins on a monitor that overlaps this area.
    Area(park::Rect),
}

impl PinCover {
    /// Whether a pin on `monitor` would be in frame; a pin whose monitor is unknown is.
    fn sees(self, monitor: Option<park::Rect>) -> bool {
        match self {
            Self::All => true,
            Self::Area(area) => monitor.is_none_or(|m| m.intersects(area)),
        }
    }
}

/// The pins a recording of `source` over `area` would capture: a region is picked with
/// `slurp` on any monitor, so it hides all of them.
fn record_pin_cover(source: PillSource, area: Option<park::Rect>) -> PinCover {
    match (source, area) {
        (PillSource::Region, _) | (_, None) => PinCover::All,
        (_, Some(area)) => PinCover::Area(area),
    }
}

/// What a capture took off screen: whether anything was showing, whether the pill was hidden,
/// and the pins to give back once the capture is done.
#[derive(Default)]
struct HiddenSurfaces {
    any: bool,
    pill: bool,
    pins: Vec<glib::WeakRef<gtk4::Window>>,
}

fn surface_monitor_rect(win: &gtk4::Window) -> Option<park::Rect> {
    let surface = win.surface()?;
    let monitor = WidgetExt::display(win).monitor_at_surface(&surface)?;
    let g = monitor_layout(&monitor)?;
    Some(park::Rect::new((g.x(), g.y(), g.width(), g.height())))
}

/// Shows again the pins a capture hid, unless the user closed them meanwhile.
fn restore_pins(pins: Vec<glib::WeakRef<gtk4::Window>>) {
    for pin in pins.iter().filter_map(glib::WeakRef::upgrade) {
        if pin.application().is_some() {
            pin.set_visible(true);
        }
    }
}

/// Gives `pins` back once the screenshot that `pending` tracks has finished.
fn restore_pins_after_shot(pending: &Rc<Cell<bool>>, pins: Vec<glib::WeakRef<gtk4::Window>>) {
    if pins.is_empty() {
        return;
    }
    let pending = Rc::clone(pending);
    let mut pins = Some(pins);
    glib::timeout_add_local(Duration::from_millis(100), move || {
        if pending.get() {
            return glib::ControlFlow::Continue;
        }
        if let Some(pins) = pins.take() {
            restore_pins(pins);
        }
        glib::ControlFlow::Break
    });
}

/// The area a recording of `snap` will capture in layout pixels; `None` when it may follow
/// focus onto any monitor.
fn capture_area(snap: &PillState) -> Option<park::Rect> {
    let monitors = hypr::monitors();
    let monitor_rect = |name: Option<&str>| {
        monitors
            .iter()
            .find(|m| name.map_or(m.focused, |n| m.name == n))
            .or_else(|| monitors.iter().find(|m| m.focused))
            .map(|m| park::Rect::new(m.logical_rect()))
    };
    match snap.source {
        PillSource::Screen if snap.follow_monitor => None,
        PillSource::Screen => monitor_rect(snap.selected_display.as_deref()),
        PillSource::Window => snap
            .selected_window
            .as_deref()
            .map_or_else(hypr::active_window, hypr::window)
            .map(|w| park::Rect::new(w.rect()))
            .or_else(|| monitor_rect(None)),
        PillSource::Region => monitor_rect(None),
    }
}

fn plan_parking(win: &ApplicationWindow, area: Option<park::Rect>) -> park::Park {
    let Some(area) = area else {
        return park::Park::Hide;
    };
    let Some(connector) = LayerShell::monitor(win)
        .or_else(|| pill_monitor(win))
        .and_then(|m| m.connector())
    else {
        return park::Park::Hide;
    };
    let monitors: Vec<_> = hypr::monitors()
        .into_iter()
        .map(|m| (m.name.clone(), park::Rect::new(m.logical_rect())))
        .collect();
    let Some((_, current)) = monitors.iter().find(|(name, _)| name == connector.as_str()) else {
        return park::Park::Hide;
    };
    park::plan(area, *current, &monitors)
}

fn apply_parking(
    win: &ApplicationWindow,
    pos: &Rc<Cell<Option<PillPos>>>,
    plan: &park::Park,
) -> Option<Parked> {
    let saved = Parked {
        pos: pos.get(),
        monitor_connector: LayerShell::monitor(win)
            .or_else(|| pill_monitor(win))
            .and_then(|m| m.connector().map(String::from)),
        hidden: false,
    };
    match plan {
        park::Park::Stay => return None,
        park::Park::Monitor(name) => {
            let monitor = monitor_named(name)?;
            let viewport = pill_viewport(&monitor)?;
            let (min, max) = viewport.bounds(pill_extent(win), 0);
            let finish = PillPos {
                left: (min.left + max.left) / 2,
                bottom: (min.bottom + DEFAULT_BOTTOM).min(max.bottom),
            };
            let start = PillPos {
                bottom: min.bottom,
                ..finish
            };
            win.set_visible(false);
            pos.set(Some(start));
            move_pill_to_monitor(win, pos, &monitor);
            win.set_visible(true);
            pill_drag::spring(win, pos, start, finish);
        }
        park::Park::Hide => {}
    }
    Some(saved)
}

fn update_host_controls(
    win: &ApplicationWindow,
    pos: &Rc<Cell<Option<PillPos>>>,
    parked: &RefCell<Option<Parked>>,
    hidden_by_bridge: bool,
) {
    if kuwai_hosts_recording() {
        if win.is_visible() {
            let mut parked = parked.borrow_mut();
            if parked.is_none() {
                *parked = apply_parking(win, pos, &park::Park::Hide);
            }
            if let Some(saved) = parked.as_mut() {
                saved.hidden = true;
            }
            win.set_visible(false);
        }
    } else if !win.is_visible() {
        let mut parked = parked.borrow_mut();
        if !hidden_by_bridge && !parked.as_ref().is_some_and(|saved| saved.hidden) {
            return;
        }
        let Some(connector) = recording_overlay_monitor().and_then(|monitor| monitor.connector())
        else {
            return;
        };
        if let Some(original) = apply_parking(win, pos, &park::Park::Monitor(connector.to_string()))
        {
            parked.get_or_insert(original).hidden = false;
        }
    }
}

fn pill_extent(win: &ApplicationWindow) -> (i32, i32) {
    let w = win.width();
    let h = win.height();
    (
        if w > 0 { w } else { 320 },
        if h > 0 { h } else { glass::PILL_HEIGHT as i32 },
    )
}

/// A region drawn with `slurp`, for when the freeze picker can't open (no layer shell, or
/// not Hyprland). `None` when it is cancelled or missing.
fn slurp_region() -> Option<RegionRect> {
    let out = if Path::new("/usr/bin/setpriv").is_file() {
        Command::new("/usr/bin/setpriv")
            .args(["--pdeathsig=TERM", "--", "slurp"])
            .output()
    } else {
        Command::new("slurp").output()
    };
    out.ok()
        .filter(|o| o.status.success())
        .and_then(|o| parse_slurp_region(&String::from_utf8_lossy(&o.stdout)))
}

fn parse_slurp_region(raw: &str) -> Option<RegionRect> {
    let (pos, dim) = raw.trim().split_once(' ')?;
    let (xs, ys) = pos.split_once(',')?;
    let (ws, hs) = dim.split_once('x')?;
    let width = ws.parse::<i32>().ok()?;
    let height = hs.parse::<i32>().ok()?;
    (width > 1 && height > 1).then_some(RegionRect {
        x: xs.parse().ok()?,
        y: ys.parse().ok()?,
        width,
        height,
    })
}

/// Puts the pill back where it was before the recording and shows it again if the recording
/// hid it.
fn unpark(win: &ApplicationWindow, pos: &Rc<Cell<Option<PillPos>>>, saved: Parked) {
    pos.set(saved.pos);
    if let Some(m) = saved.monitor_connector.as_deref().and_then(monitor_named) {
        move_pill_to_monitor(win, pos, &m);
    } else {
        let Some(m) = pointer_gdk_monitor().or_else(|| gdk_monitors().into_iter().next()) else {
            return;
        };
        pos.set(None);
        move_pill_to_monitor(win, pos, &m);
    }
    place_pill(win, pos.get());
    if saved.hidden {
        win.set_visible(true);
    }
}

fn overlay_socket_path() -> PathBuf {
    overlay_socket::socket_path()
}

fn acquire_overlay_lock() -> std::io::Result<fs::File> {
    let file = fs::File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(overlay_socket::lock_path())?;
    file.try_lock()?;
    Ok(file)
}

/// Hands `cmd` to the running overlay; an error when none is listening or it refused.
fn send_ipc_command(cmd: &str) -> Result<(), overlay_socket::SendError> {
    overlay_socket::send_to(
        &overlay_socket::socket_path(),
        &overlay_socket::lock_path(),
        cmd,
        overlay_socket::REPLY_BUDGET,
    )
}

fn format_timer(ms: u64) -> String {
    let secs = ms / 1000;
    if secs < 3600 {
        format!("{}:{:02}", secs / 60, secs % 60)
    } else {
        format!("{}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
    }
}

/// What every surface shares: one bridge, one set of preferences, one glass theme.
struct Ui {
    app: Application,
    client: Rc<RefCell<BridgeClient>>,
    prefs: Rc<RefCell<Prefs>>,
    theme: Rc<Cell<GlassTheme>>,
    tray: Rc<PinsTray>,
    settings: Option<gio::Settings>,
    look_monitors: RefCell<Vec<gio::FileMonitor>>,
    _text_scale: Option<Rc<text_scale::TextScale>>,
    captures_changed: RefCell<Option<Rc<dyn Fn()>>>,
}

thread_local! {
    static UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) };
    static BUSY: Cell<u32> = const { Cell::new(0) };
}

/// Keeps the overlay from idling out while a background export still has work to finish.
pub(crate) struct BusyGuard(());

impl BusyGuard {
    pub(crate) fn new() -> Self {
        BUSY.with(|b| b.set(b.get().saturating_add(1)));
        Self(())
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.with(|b| b.set(b.get().saturating_sub(1)));
    }
}

fn busy() -> bool {
    BUSY.with(|b| b.get() > 0)
}

fn ui() -> Option<Rc<Ui>> {
    UI.with(|cell| cell.borrow().clone())
}

fn current_theme() -> GlassTheme {
    ui().map(|u| u.theme.get()).unwrap_or_default()
}

fn theme_cell() -> Rc<Cell<GlassTheme>> {
    ui().map_or_else(
        || Rc::new(Cell::new(GlassTheme::default())),
        |u| Rc::clone(&u.theme),
    )
}

fn notify_captures_changed() {
    let callback = ui().and_then(|u| u.captures_changed.borrow().clone());
    if let Some(callback) = callback {
        callback();
    }
}

/// Re-reads the theme and restyles every open surface.
fn apply_theme(ui: &Ui) {
    let pref = ui.prefs.borrow().theme;
    let theme = glass::detect_theme(pref, ui.settings.as_ref());
    ui.theme.set(theme);
    for win in ui.app.windows() {
        theme.apply_class(&win);
        glass::redraw_tree(win.upcast_ref());
    }
    notify_captures_changed();
}

fn watch_theme(ui: &Rc<Ui>) {
    if let Some(settings) = &ui.settings {
        let weak = Rc::downgrade(ui);
        settings.connect_changed(Some("color-scheme"), move |_, _| {
            if let Some(ui) = weak.upgrade() {
                apply_theme(&ui);
            }
        });
    }
    let pending = Rc::new(Cell::new(false));
    let watched = [
        gio::File::for_path(glass::reaper_appearance_file())
            .monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE),
        gio::File::for_path(glass::kuwai_look_dir())
            .monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE),
        gio::File::for_path(glass::kuwai_theme_file())
            .monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE),
    ];
    for monitor in watched.into_iter().flatten() {
        let weak = Rc::downgrade(ui);
        let pending = Rc::clone(&pending);
        monitor.connect_changed(move |_, _, _, _| {
            if pending.replace(true) {
                return;
            }
            let weak = weak.clone();
            let pending = Rc::clone(&pending);
            glib::timeout_add_local_once(Duration::from_millis(200), move || {
                pending.set(false);
                if let Some(ui) = weak.upgrade() {
                    apply_theme(&ui);
                }
            });
        });
        ui.look_monitors.borrow_mut().push(monitor);
    }
}

fn attach_custom_tooltip<W: IsA<Widget>>(widget: &W, title: &'static str, desc: &'static str) {
    widget.set_has_tooltip(true);
    widget.connect_query_tooltip(move |_, _, _, _, tooltip| {
        let box_w = GtkBox::new(Orientation::Vertical, 2);
        box_w.add_css_class("reaper-tip");
        current_theme().apply_class(&box_w);
        let lbl_t = Label::new(Some(title));
        lbl_t.set_halign(Align::Start);
        lbl_t.add_css_class("reaper-tip-title");
        box_w.append(&lbl_t);
        if !desc.is_empty() {
            let lbl_d = Label::new(Some(desc));
            lbl_d.set_halign(Align::Start);
            lbl_d.add_css_class("reaper-tip-desc");
            box_w.append(&lbl_d);
        }
        tooltip.set_custom(Some(&box_w));
        true
    });
}

fn surface_window(
    app: &Application,
    class: &str,
    namespace: &str,
    layer: Layer,
) -> ApplicationWindow {
    let win = ApplicationWindow::builder()
        .application(app)
        .title("Reaper")
        .decorated(false)
        .resizable(false)
        .build();
    win.add_css_class("reaper-window");
    win.add_css_class(class);
    current_theme().apply_class(&win);
    win.init_layer_shell();
    win.set_layer(layer);
    win.set_namespace(Some(namespace));
    win.set_exclusive_zone(-1);
    win.set_keyboard_mode(KeyboardMode::None);
    win
}

fn small_icon_button(icon: Icon, class: &str, label: &str) -> Button {
    let btn = Button::new();
    btn.set_child(Some(IconView::new(icon).widget()));
    btn.add_css_class(class);
    btn.set_tooltip_text(Some(label));
    btn.update_property(&[A11y::Label(label)]);
    btn
}

fn close_on_click(btn: &Button, win: &ApplicationWindow) {
    let weak = win.downgrade();
    btn.connect_clicked(move |_| {
        if let Some(w) = weak.upgrade() {
            w.close();
        }
    });
}

/// Floating preview of one capture; a recording shows its poster with an Open in Studio action.
const PIN_W: i32 = 420;
const PIN_H: i32 = 260;

/// A GPU texture of a decoded pixbuf.
fn pixbuf_texture(pb: &gtk4::gdk_pixbuf::Pixbuf) -> gdk::Texture {
    gdk::MemoryTexture::new(
        pb.width(),
        pb.height(),
        if pb.has_alpha() {
            gdk::MemoryFormat::R8g8b8a8
        } else {
            gdk::MemoryFormat::R8g8b8
        },
        &pb.read_pixel_bytes(),
        usize::try_from(pb.rowstride()).unwrap_or(0),
    )
    .upcast()
}

pub(crate) fn open_floating_pin(app: &Application, image: &Path, is_video: bool) {
    let Some(monitor) = recording_overlay_monitor() else {
        return;
    };
    let rendered;
    let image = if is_video {
        image
    } else {
        rendered = provenance::share_path(image);
        &rendered
    };
    let win = surface_window(app, "reaper-pin-window", "reaper-pin", Layer::Top);
    win.set_monitor(Some(&monitor));
    win.set_anchor(Edge::Top, true);
    win.set_anchor(Edge::Right, true);
    win.set_margin(Edge::Top, 28);
    win.set_margin(Edge::Right, 28);

    let body = GtkBox::new(Orientation::Vertical, 6);
    body.add_css_class("shot-pin-body");
    let top = GtkBox::new(Orientation::Horizontal, 4);
    let title = Label::new(Some(if is_video {
        "Last Recording"
    } else {
        "Pinned Capture"
    }));
    title.add_css_class("shot-toast-meta");
    title.set_hexpand(true);
    title.set_halign(Align::Start);
    top.append(&title);
    if !is_video {
        let copy = small_icon_button(Icon::Copy, "pill-close", "Copy image");
        let path = image.to_path_buf();
        let label = title.downgrade();
        copy.connect_clicked(move |_| {
            let path = path.clone();
            let label = label.clone();
            pins_tray::in_background(
                move || pins_tray::copy_image_file(&path),
                move |ok| {
                    if let Some(l) = label.upgrade() {
                        l.set_text(if ok { "Copied" } else { "Couldn't copy" });
                    }
                },
            );
        });
        top.append(&copy);
    }
    let studio = small_icon_button(Icon::Annotate, "pill-close", "Open in Studio");
    let project = provenance::resolve(image, &pins_tray::media_dir(), &pins_tray::pictures_dir())
        .project_id
        .filter(|_| !is_video);
    studio.connect_clicked(move |_| open_studio_project(project.as_deref()));
    top.append(&studio);
    let close_b = small_icon_button(Icon::Close, "pill-close", "Close");
    close_on_click(&close_b, &win);
    top.append(&close_b);
    body.append(&top);

    let frame = GtkBox::new(Orientation::Vertical, 0);
    frame.add_css_class("shot-toast-thumb");
    frame.set_overflow(Overflow::Hidden);
    let pic = Picture::new();
    pic.set_content_fit(ContentFit::Contain);
    pic.set_can_shrink(true);
    pic.set_size_request(PIN_W, PIN_H);
    frame.append(&pic);
    body.append(&frame);
    let drag_image: Rc<RefCell<Option<gtk4::gdk_pixbuf::Pixbuf>>> = Rc::new(RefCell::new(None));
    let dims = gtk4::gdk_pixbuf::Pixbuf::file_info(image).map_or((16, 10), |(_, w, h)| (w, h));
    let drag_size = toast::thumb_size(dims.0, dims.1);
    {
        let weak = pic.downgrade();
        let drag_image = Rc::clone(&drag_image);
        pins_tray::load_pixbuf(image.to_path_buf(), PIN_W * 2, PIN_H * 2, move |pb| {
            let Some(pb) = pb else {
                return;
            };
            if !is_video {
                *drag_image.borrow_mut() = pb.scale_simple(
                    drag_size.0 * 2,
                    drag_size.1 * 2,
                    gtk4::gdk_pixbuf::InterpType::Bilinear,
                );
            }
            if let Some(pic) = weak.upgrade() {
                let (w, h) = fixed_thumb::fit_within(pb.width(), pb.height(), PIN_W, PIN_H);
                let texture = pixbuf_texture(&pb);
                pic.set_paintable(Some(&fixed_thumb::FixedThumb::new(&texture, w, h)));
            }
        });
    }
    if !is_video {
        frame.set_cursor_from_name(Some("grab"));
        frame.add_controller(toast::capture_drag_source(
            image.to_path_buf(),
            Rc::clone(&drag_image),
            drag_size,
            {
                let frame = frame.downgrade();
                move |active| {
                    if let Some(f) = frame.upgrade() {
                        if active {
                            f.add_css_class("is-dragging");
                        } else {
                            f.remove_css_class("is-dragging");
                        }
                    }
                }
            },
            |_| {},
        ));
    }
    win.connect_close_request(move |_| {
        drag_image.borrow_mut().take();
        glib::Propagation::Proceed
    });

    let surface = GtkBox::new(Orientation::Vertical, 0);
    surface.add_css_class("shot-pin-surface");
    surface.append(&body);
    win.set_child(Some(&surface));
    win.present();
}

/// Opens Quick-Annotate on a capture from anywhere that has no bridge client of its own.
pub(crate) fn open_quick_annotate(app: &Application, path: &Path) {
    let client = ui().map_or_else(
        || Rc::new(RefCell::new(BridgeClient::from_env())),
        |u| Rc::clone(&u.client),
    );
    let source = provenance::resolve(path, &pins_tray::media_dir(), &pins_tray::pictures_dir());
    quick_annotate::open(app, &client, source);
}

pub(crate) fn open_last_shot(app: &Application) {
    let prefs = ui().map_or_else(Prefs::load, |u| u.prefs.borrow().clone());
    let Some(last) = pins_tray::recent_captures(&prefs, 1).into_iter().next() else {
        show_shot_status(app, "No recent captures yet");
        return;
    };
    match (last.kind, last.thumb) {
        (CaptureKind::Image, _) => open_floating_pin(app, &last.path, false),
        (CaptureKind::Video, Some(poster)) => open_floating_pin(app, &poster, true),
        (CaptureKind::Video, None) => {
            show_shot_status(app, "Opening your last recording in Studio");
            open_studio_window();
        }
    }
}

fn corner_window(app: &Application) -> Option<ApplicationWindow> {
    let monitor = recording_overlay_monitor()?;
    let win = surface_window(app, "reaper-toast-window", "reaper-toast", Layer::Overlay);
    win.set_monitor(Some(&monitor));
    win.set_anchor(Edge::Bottom, true);
    win.set_anchor(Edge::Right, true);
    win.set_margin(Edge::Bottom, 20);
    win.set_margin(Edge::Right, 20);
    Some(win)
}

/// A whisper-quiet chip that pointer events pass straight through.
fn show_chip(app: &Application, message: &str, icon: Icon, for_ms: u64) {
    let Some(win) = corner_window(app) else {
        return;
    };
    let row = GtkBox::new(Orientation::Horizontal, 7);
    row.add_css_class("shot-chip");
    row.append(IconView::new(icon).widget());
    row.append(&Label::new(Some(message)));
    win.set_child(Some(&glass::glass_surface(&row, 17.0, &theme_cell())));
    win.connect_map(|win| {
        if let Some(surface) = win.surface() {
            surface.set_input_region(Some(&cairo::Region::create()));
        }
    });
    win.present();
    let weak = win.downgrade();
    glib::timeout_add_local_once(Duration::from_millis(for_ms), move || {
        if let Some(w) = weak.upgrade() {
            w.close();
        }
    });
}

fn spawn_reaped(mut cmd: Command) {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Ok(mut child) = cmd.spawn() {
        thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

/// Opens `path` in the person's default app, in its own systemd scope so it outlives the
/// overlay (`xdg-open` directly when there is no user manager).
#[allow(dead_code)]
pub(crate) fn open_in_default_app(path: &Path) {
    let mut scoped = Command::new("systemd-run");
    scoped
        .args([
            "--user",
            "--scope",
            "--collect",
            "--quiet",
            "--",
            "xdg-open",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Ok(mut child) = scoped.spawn() {
        thread::spawn(move || {
            let _ = child.wait();
        });
        return;
    }
    let mut direct = Command::new("xdg-open");
    direct.arg(path);
    spawn_reaped(direct);
}

fn show_recording_problem(app: &Application, action: &str, reason: &str) {
    eprintln!("reaper-overlay: couldn't {action}: {reason}");
    let reason = reason.to_ascii_lowercase();
    let detail = if reason.contains("export") {
        "Finish the active export first."
    } else if reason.contains("disk space") {
        "Free more disk space and try again."
    } else if reason.contains("no longer connected") {
        "Choose a connected display."
    } else if reason.contains("no longer available") || reason.contains("target window") {
        "Choose a window that is still open."
    } else if reason.contains("already") {
        "A recording is already in progress."
    } else if reason.contains("no active recording") {
        "The recording has already ended."
    } else if reason.contains("every display") {
        "Check the recorded displays and try again."
    } else if reason.contains("device found") || reason.contains("kms") {
        "The recorder could not access the selected display."
    } else if reason.contains("read-only") || reason.contains("permission denied") {
        "Check write access to the captures folder."
    } else if reason.contains("audio") || reason.contains("microphone") {
        "Check the selected audio devices."
    } else {
        "Check the recording setup and try again."
    };
    show_shot_status(app, &format!("Couldn’t {action}. {detail}"));
}

fn show_shot_status(app: &Application, message: &str) {
    if gdk::Display::default().is_none() || !gtk4_layer_shell::is_supported() {
        let mut cmd = Command::new("notify-send");
        cmd.args(["Reaper", message]);
        spawn_reaped(cmd);
        return;
    }
    show_chip(app, message, Icon::Screenshot, 3000);
}

fn show_corner_screenshot_toast(
    app: &Application,
    client: &Rc<RefCell<BridgeClient>>,
    source: Source,
    status: &str,
) {
    if let Some(ui) = ui() {
        ui.tray.refresh();
    }
    notify_captures_changed();
    let (fast, kuwai_skips) = ui().map_or((false, true), |u| {
        let prefs = u.prefs.borrow();
        (prefs.fast_paste, prefs.kuwai_skips_thumbnail)
    });
    if (kuwai_skips && kuwai_hosts()) || hypr::session_locked() {
        return;
    }
    if fast || gdk::Display::default().is_none() || !gtk4_layer_shell::is_supported() {
        show_shot_status(app, status);
        return;
    }
    toast::show_thumbnail(app, client, source, status);
}

fn reaper_program() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("reaper-studio");
            if sibling.exists() {
                return sibling;
            }
        }
        if let Some(root) = exe
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
        {
            let cli = root.join("bin/reaper");
            if cli.exists() {
                return cli;
            }
        }
    }
    PathBuf::from("reaper-studio")
}

pub(crate) fn open_studio_window() {
    open_studio_project(None);
}

/// Opens Studio in its own collected systemd user scope so it outlives the overlay and never
/// leaves a zombie child process behind.
pub(crate) fn open_studio_project(project: Option<&str>) {
    let program = reaper_program();
    let project_id = project.filter(|id| bridge_client::valid_project_id(id));
    let mut scoped = Command::new("systemd-run");
    scoped
        .args(["--user", "--scope", "--collect", "--quiet", "--"])
        .arg(&program)
        .arg("studio");
    if let Some(id) = project_id {
        scoped.args(["--project", id]);
    }
    scoped
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Ok(mut child) = scoped.spawn() {
        thread::spawn(move || {
            let _ = child.wait();
        });
        return;
    }
    let mut fallback = Command::new(program);
    fallback.arg("studio");
    if let Some(id) = project_id {
        fallback.args(["--project", id]);
    }
    spawn_reaped(fallback);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShotRequest {
    Freeze(freeze_shot::Mode),
    Direct(&'static str),
    All,
}

impl ShotRequest {
    fn from_command(command: &str) -> Option<Self> {
        match command {
            "freeze-shot" => Some(Self::Freeze(freeze_shot::Mode::Screenshot)),
            "ocr-shot" => Some(Self::Freeze(freeze_shot::Mode::Ocr)),
            "annotate-shot" => Some(Self::Freeze(freeze_shot::Mode::Annotate)),
            "quick-shot" => Some(Self::Freeze(freeze_shot::Mode::Quick)),
            "scroll-shot" => Some(Self::Freeze(freeze_shot::Mode::Scroll)),
            "all-shot" => Some(Self::All),
            "window-shot" => Some(Self::Direct("window")),
            "monitor-shot" => Some(Self::Direct("screen")),
            _ => None,
        }
    }

    /// Needs a selector, a focused window or an editor, so it never starts while the
    /// session is locked. Whole-monitor and every-monitor shots still work there.
    fn interactive(self) -> bool {
        match self {
            Self::Freeze(_) => true,
            Self::Direct(source) => source == "window",
            Self::All => false,
        }
    }

    fn command(self) -> &'static str {
        match self {
            Self::Freeze(freeze_shot::Mode::Screenshot) => "freeze-shot",
            Self::Freeze(freeze_shot::Mode::Ocr) => "ocr-shot",
            Self::Freeze(freeze_shot::Mode::Annotate) => "annotate-shot",
            Self::Freeze(freeze_shot::Mode::Quick) => "quick-shot",
            Self::Freeze(freeze_shot::Mode::Scroll) => "scroll-shot",
            Self::All => "all-shot",
            Self::Direct("window") => "window-shot",
            Self::Direct(_) => "monitor-shot",
        }
    }

    fn start(
        self,
        app: &Application,
        client: &Rc<RefCell<BridgeClient>>,
        pending: &Rc<Cell<bool>>,
    ) {
        match self {
            Self::Freeze(mode) => freeze_shot::open(app, client, pending, mode),
            Self::All => freeze_shot::open_all(app, client, pending),
            Self::Direct(source) => {
                let what = if source == "window" {
                    freeze_shot::Direct::Window
                } else {
                    freeze_shot::Direct::Monitor
                };
                freeze_shot::open_direct(app, client, pending, what);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum IpcCommand {
    Show,
    Hide,
    Toggle,
    Quit,
    Pins,
    LastShot,
    AnnotateFile(PathBuf),
    Stop,
    ToggleRecord,
    UpdateExecutable,
    /// Clears every overlay surface off screen before the bridge takes a capture itself.
    HideForCapture,
    /// Gives back the pins `HideForCapture` took away.
    RestoreAfterCapture,
    /// A capture, after a `delay`-second countdown when non-zero, with what the request
    /// adds to the preferences.
    Shot(ShotRequest, u32, freeze_shot::ShotOptions),
    /// Answers `ok` and does nothing: whether a warm overlay is listening.
    Ping,
    /// A region recording, picked on the frozen desk like a region screenshot.
    RecordRegion,
}

/// The longest countdown `--shot-delay` accepts.
const MAX_SHOT_DELAY: u32 = 10;

impl IpcCommand {
    fn parse(command: &str) -> Option<Self> {
        if let Some(rest) = command.strip_prefix("annotate-file ") {
            let trimmed = rest.trim();
            if trimmed.is_empty() || trimmed.contains(['\0', '\n', '\r']) {
                return None;
            }
            return Some(Self::AnnotateFile(PathBuf::from(trimmed)));
        }
        let mut words = command.split(' ');
        let first = words.next()?;
        let options = |words: std::str::Split<'_, char>| {
            let mut options = freeze_shot::ShotOptions::default();
            for word in words {
                options.take_word(word)?;
            }
            Some(options)
        };
        if first == "delay" {
            let secs: u32 = words.next()?.parse().ok()?;
            let shot = ShotRequest::from_command(words.next()?)?;
            if !(1..=MAX_SHOT_DELAY).contains(&secs) {
                return None;
            }
            return Some(Self::Shot(shot, secs, options(words)?));
        }
        if let Some(shot) = ShotRequest::from_command(first) {
            return Some(Self::Shot(shot, 0, options(words)?));
        }
        if words.next().is_some() {
            return None;
        }
        Some(match first {
            "show" => Self::Show,
            "hide" => Self::Hide,
            "toggle" => Self::Toggle,
            "quit" => Self::Quit,
            "pins" => Self::Pins,
            "last-shot" => Self::LastShot,
            "stop" => Self::Stop,
            "toggle-record" => Self::ToggleRecord,
            "update-executable" => Self::UpdateExecutable,
            "hide-for-capture" => Self::HideForCapture,
            "restore-after-capture" => Self::RestoreAfterCapture,
            "ping" => Self::Ping,
            "record-region" => Self::RecordRegion,
            _ => return None,
        })
    }

    fn line(&self) -> String {
        match self {
            Self::Shot(shot, secs, options) => {
                let mut words = if *secs == 0 {
                    vec![shot.command().to_owned()]
                } else {
                    vec![
                        "delay".to_owned(),
                        secs.to_string(),
                        shot.command().to_owned(),
                    ]
                };
                words.extend(options.words());
                words.join(" ")
            }
            Self::Ping => "ping".into(),
            Self::RecordRegion => "record-region".into(),
            Self::Show => "show".into(),
            Self::Hide => "hide".into(),
            Self::Toggle => "toggle".into(),
            Self::Quit => "quit".into(),
            Self::Pins => "pins".into(),
            Self::LastShot => "last-shot".into(),
            Self::AnnotateFile(path) => format!("annotate-file {}", path.to_string_lossy()),
            Self::Stop => "stop".into(),
            Self::ToggleRecord => "toggle-record".into(),
            Self::UpdateExecutable => "update-executable".into(),
            Self::HideForCapture => "hide-for-capture".into(),
            Self::RestoreAfterCapture => "restore-after-capture".into(),
        }
    }
}

/// CLI flags that become an IPC command for the running overlay.
fn flag_command(arg: &str) -> Option<&'static str> {
    match arg {
        "--pins-tray" => Some("pins"),
        "--last-shot" => Some("last-shot"),
        "--freeze-shot" => Some("freeze-shot"),
        "--ocr-shot" => Some("ocr-shot"),
        "--annotate-shot" => Some("annotate-shot"),
        "--scroll-shot" => Some("scroll-shot"),
        "--window-shot" => Some("window-shot"),
        "--monitor-shot" => Some("monitor-shot"),
        "--shot-quick" => Some("quick-shot"),
        "--shot-all" => Some("all-shot"),
        "--stop" => Some("stop"),
        "--toggle-record" => Some("toggle-record"),
        "--record-region" => Some("record-region"),
        _ => None,
    }
}

/// The command a whole argument list asks for: one action flag, and `--shot-delay N` turns a
/// capture (a freeze-shot when no other capture flag is given) into a countdown first.
fn args_command(args: &[String]) -> Option<IpcCommand> {
    if let Some(path) = args
        .windows(2)
        .find(|w| w[0] == "--annotate-file")
        .map(|w| w[1].as_str())
        .or_else(|| args.iter().find_map(|a| a.strip_prefix("--annotate-file=")))
        .filter(|p| !p.trim().is_empty())
    {
        return Some(IpcCommand::AnnotateFile(PathBuf::from(path)));
    }
    let delay = args
        .windows(2)
        .find(|w| w[0] == "--shot-delay")
        .and_then(|w| w[1].parse::<u32>().ok())
        .or_else(|| {
            args.iter()
                .find_map(|a| a.strip_prefix("--shot-delay=")?.parse().ok())
        })
        .map(|s| s.clamp(1, MAX_SHOT_DELAY));
    let action = args
        .iter()
        .find_map(|a| flag_command(a))
        .and_then(IpcCommand::parse);
    match (action, delay) {
        (Some(IpcCommand::Shot(shot, _, options)), Some(secs)) => {
            Some(IpcCommand::Shot(shot, secs, options))
        }
        (None, Some(secs)) => Some(IpcCommand::Shot(
            ShotRequest::Freeze(freeze_shot::Mode::Screenshot),
            secs,
            freeze_shot::ShotOptions::default(),
        )),
        (action, _) => action,
    }
}

/// What `-l`/`--ocr-lang` and `--ocr-json` add to a capture asked for on the command line.
fn shot_options_arg(
    args: &[String],
) -> Result<freeze_shot::ShotOptions, reaper_core::ocr::OcrError> {
    Ok(freeze_shot::ShotOptions {
        lang: ocr::lang_arg(args)?,
        ocr_json: args.iter().any(|a| a == "--ocr-json"),
    })
}

fn has_idle_exit_arg(args: &[String]) -> bool {
    args.iter().any(|a| {
        a == "--idle-exit" || a == "--idle-exit-secs" || a.starts_with("--idle-exit-secs=")
    })
}

fn idle_exit_arg(args: &[String]) -> u64 {
    args.windows(2)
        .find(|w| w[0] == "--idle-exit" || w[0] == "--idle-exit-secs")
        .and_then(|w| w[1].parse::<u64>().ok())
        .or_else(|| {
            args.iter()
                .find_map(|a| a.strip_prefix("--idle-exit-secs=")?.parse().ok())
        })
        .unwrap_or(120)
}

/// The pill's input region: its drawn silhouette (grown 1px to forgive the antialiased rim),
/// so clicks on the transparent corners reach whatever is underneath.
fn pill_input_bands(width: f64, height: f64) -> Vec<(i32, i32, i32, i32)> {
    let [((x, y, w, h), (rl, rr)), _] = glass::pill_geometry(width, height, EAR_WIDTH);
    let max_x = width.ceil() as i32;
    let max_y = height.ceil() as i32;
    glass::silhouette_bands((x - 1.0, y - 1.0, w + 2.0, h + 2.0), rl + 1.0, rr + 1.0)
        .into_iter()
        .filter_map(|(bx, by, bw, bh)| {
            let x0 = bx.clamp(0, max_x);
            let y0 = by.clamp(0, max_y);
            let x1 = (bx + bw).clamp(0, max_x);
            let y1 = (by + bh).clamp(0, max_y);
            (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
        })
        .collect()
}

/// Returns the pill silhouette's input bands, or `None` when the widget has not yet been
/// laid out to a valid size (so the caller resets the Wayland input region to full-surface
/// rather than locking the pill into an empty 0x0 click-through region).
fn effective_input_bands(width: f64, height: f64) -> Option<Vec<(i32, i32, i32, i32)>> {
    if width < 16.0 || height < 16.0 {
        return None;
    }
    let bands = pill_input_bands(width, height);
    (!bands.is_empty()).then_some(bands)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputRegionKey {
    Full,
    Bands { ox: i32, oy: i32, w: i32, h: i32 },
}

fn update_input_region(
    window: &ApplicationWindow,
    hit: &impl IsA<Widget>,
    popover_open: bool,
    last: &Rc<Cell<Option<InputRegionKey>>>,
) {
    let Some(surface) = window.surface() else {
        return;
    };
    let next = if popover_open {
        None
    } else {
        hit.compute_bounds(window).and_then(|bounds| {
            let w = f64::from(bounds.width());
            let h = f64::from(bounds.height());
            let bands = effective_input_bands(w, h)?;
            let ox = bounds.x().floor() as i32;
            let oy = bounds.y().floor() as i32;
            let key = InputRegionKey::Bands {
                ox,
                oy,
                w: w.round() as i32,
                h: h.round() as i32,
            };
            Some((key, ox, oy, bands))
        })
    };
    let key = next.as_ref().map_or(InputRegionKey::Full, |n| n.0);
    if last.get() == Some(key) {
        return;
    }
    match next {
        Some((_, ox, oy, bands)) => {
            let region = cairo::Region::create();
            for (x, y, w, h) in bands {
                let _ = region.union_rectangle(&cairo::RectangleInt::new(ox + x, oy + y, w, h));
            }
            surface.set_input_region(Some(&region));
        }
        None => surface.set_input_region(None),
    }
    last.set(Some(key));
    // GTK4 defers wl_surface.set_input_region until the next surface commit; scheduling a single
    // draw flushes the updated region immediately without looping (key deduplicates).
    window.queue_draw();
}

fn make_pop_heading(text: &str) -> Label {
    let lbl = Label::new(Some(text));
    lbl.set_halign(Align::Start);
    lbl.add_css_class("pop-heading");
    lbl
}

fn make_pop_sep() -> GtkBox {
    let sep = GtkBox::new(Orientation::Horizontal, 0);
    sep.add_css_class("pop-sep");
    sep
}

fn make_pop_item(
    icon: Option<Icon>,
    label: &str,
    subtitle: Option<&str>,
    selected: bool,
) -> Button {
    let btn = Button::new();
    btn.add_css_class("pop-item");
    if selected {
        btn.add_css_class("is-selected");
    }
    let row = GtkBox::new(Orientation::Horizontal, 9);
    if let Some(icon) = icon {
        row.append(IconView::new(icon).widget());
    }
    let text_col = GtkBox::new(Orientation::Vertical, 1);
    text_col.set_hexpand(true);
    text_col.set_valign(Align::Center);

    let main_lbl = Label::new(Some(label));
    main_lbl.set_halign(Align::Start);
    main_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    main_lbl.set_max_width_chars(28);
    text_col.append(&main_lbl);

    if let Some(sub) = subtitle {
        let sub_lbl = Label::new(Some(sub));
        sub_lbl.set_halign(Align::Start);
        sub_lbl.add_css_class("pop-item-sub");
        sub_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        sub_lbl.set_max_width_chars(30);
        text_col.append(&sub_lbl);
    }
    row.append(&text_col);

    if selected {
        let chk = Label::new(Some("✓"));
        chk.add_css_class("pop-check");
        row.append(&chk);
    }
    btn.set_child(Some(&row));
    btn
}

fn clear_box(box_w: &GtkBox) {
    while let Some(child) = box_w.first_child() {
        box_w.remove(&child);
    }
}

fn pick(
    box_w: &GtkBox,
    pop: &Popover,
    on_refresh: &Rc<dyn Fn()>,
    item: Button,
    apply: impl Fn() + 'static,
) {
    let pop = pop.clone();
    let refresh = Rc::clone(on_refresh);
    item.connect_clicked(move |_| {
        apply();
        refresh();
        pop.popdown();
    });
    box_w.append(&item);
}

fn rebuild_source_popover(
    box_w: &GtkBox,
    pop: &Popover,
    state: &Rc<RefCell<PillState>>,
    kind: PillSource,
    monitors: &[String],
    windows: &[HyprWindowItem],
    on_refresh: &Rc<dyn Fn()>,
) {
    clear_box(box_w);
    let st = state.borrow().clone();
    match kind {
        PillSource::Screen => {
            box_w.append(&make_pop_heading("Record Display"));
            let focused = make_pop_item(
                Some(Icon::SourceMonitor),
                "Pill display",
                Some("Records where the pill is placed"),
                st.source == PillSource::Screen && st.selected_display.is_none(),
            );
            let s = Rc::clone(state);
            pick(box_w, pop, on_refresh, focused, move || {
                let mut s = s.borrow_mut();
                s.source = PillSource::Screen;
                s.selected_display = None;
            });
            for mon in monitors {
                let selected = st.source == PillSource::Screen
                    && st.selected_display.as_deref() == Some(mon.as_str());
                let item = make_pop_item(Some(Icon::SourceMonitor), mon, None, selected);
                let s = Rc::clone(state);
                let mon = mon.clone();
                pick(box_w, pop, on_refresh, item, move || {
                    let mut s = s.borrow_mut();
                    s.source = PillSource::Screen;
                    s.selected_display = Some(mon.clone());
                });
            }
            if monitors.len() > 1 {
                box_w.append(&make_pop_sep());
                let s = Rc::clone(state);
                switch_row(
                    box_w,
                    "Follow active monitor",
                    st.follow_monitor,
                    on_refresh,
                    move |on| {
                        let mut s = s.borrow_mut();
                        s.follow_monitor = on;
                        if on {
                            s.source = PillSource::Screen;
                        }
                    },
                );
            }
        }
        PillSource::Window | PillSource::Region => {
            box_w.append(&make_pop_heading("Record Window"));
            let active = make_pop_item(
                Some(Icon::SourceWindow),
                "Active window",
                Some("Whatever has focus when you press Record"),
                st.source == PillSource::Window && st.selected_window.is_none(),
            );
            let s = Rc::clone(state);
            pick(box_w, pop, on_refresh, active, move || {
                let mut s = s.borrow_mut();
                s.source = PillSource::Window;
                s.selected_window = None;
            });
            if !windows.is_empty() {
                box_w.append(&make_pop_sep());
                box_w.append(&make_pop_heading("Open Windows"));
            }
            for w in windows.iter().take(8) {
                let selected = st.source == PillSource::Window
                    && st.selected_window.as_deref() == Some(w.address.as_str());
                let title = if w.title.is_empty() {
                    w.class.as_str()
                } else {
                    w.title.as_str()
                };
                let item = make_pop_item(None, title, Some(&w.class), selected);
                let s = Rc::clone(state);
                let addr = w.address.clone();
                pick(box_w, pop, on_refresh, item, move || {
                    let mut s = s.borrow_mut();
                    s.source = PillSource::Window;
                    s.selected_window = Some(addr.clone());
                });
            }
        }
    }
}

fn switch_row(
    box_w: &GtkBox,
    label: &str,
    active: bool,
    on_refresh: &Rc<dyn Fn()>,
    apply: impl Fn(bool) + 'static,
) {
    let row = GtkBox::new(Orientation::Horizontal, 8);
    row.add_css_class("pop-row");
    let lbl = Label::new(Some(label));
    lbl.set_hexpand(true);
    lbl.set_halign(Align::Start);
    let sw = Switch::new();
    sw.set_active(active);
    sw.set_valign(Align::Center);
    sw.update_property(&[A11y::Label(label)]);
    let refresh = Rc::clone(on_refresh);
    sw.connect_state_set(move |_, on| {
        apply(on);
        refresh();
        glib::Propagation::Proceed
    });
    row.append(&lbl);
    row.append(&sw);
    box_w.append(&row);
}

fn rebuild_audio_popover(
    box_w: &GtkBox,
    pop: &Popover,
    state: &Rc<RefCell<PillState>>,
    inv: &BridgeAudioInventory,
    on_refresh: &Rc<dyn Fn()>,
) {
    clear_box(box_w);
    let st = state.borrow().clone();
    box_w.append(&make_pop_heading("Audio Tracks (Separate Stems)"));
    {
        let s = Rc::clone(state);
        switch_row(
            box_w,
            "System Audio",
            st.system_audio,
            on_refresh,
            move |on| {
                s.borrow_mut().system_audio = on;
            },
        );
        let s = Rc::clone(state);
        switch_row(box_w, "Microphone", st.mic_enabled, on_refresh, move |on| {
            s.borrow_mut().mic_enabled = on;
        });
    }

    if !inv.outputs.is_empty() {
        box_w.append(&make_pop_sep());
        box_w.append(&make_pop_heading("System Audio Output"));
        for dev in inv.outputs.iter().take(4) {
            let selected = st.selected_app_audio.is_none()
                && (st.selected_output.as_deref() == Some(dev.id.as_str())
                    || (st.selected_output.is_none() && dev.id == "default_output"));
            let item = make_pop_item(None, &dev.label, None, selected);
            let s = Rc::clone(state);
            let id = dev.id.clone();
            pick(box_w, pop, on_refresh, item, move || {
                let mut s = s.borrow_mut();
                s.selected_output = Some(id.clone());
                s.selected_app_audio = None;
                s.system_audio = true;
            });
        }
    }

    if !inv.inputs.is_empty() {
        box_w.append(&make_pop_sep());
        box_w.append(&make_pop_heading("Microphone Input"));
        for dev in inv.inputs.iter().take(5) {
            let selected = st.selected_mic.as_deref() == Some(dev.id.as_str())
                || (st.selected_mic.is_none() && dev.id == "default_input");
            let item = make_pop_item(Some(Icon::Mic), &dev.label, None, selected);
            let s = Rc::clone(state);
            let id = dev.id.clone();
            pick(box_w, pop, on_refresh, item, move || {
                let mut s = s.borrow_mut();
                s.selected_mic = Some(id.clone());
                s.mic_enabled = true;
            });
        }
    }

    if !inv.apps.is_empty() {
        box_w.append(&make_pop_sep());
        box_w.append(&make_pop_heading("Per-App System Audio"));
        let all = make_pop_item(
            None,
            "All Desktop Audio",
            None,
            st.selected_app_audio.is_none(),
        );
        let s = Rc::clone(state);
        pick(box_w, pop, on_refresh, all, move || {
            s.borrow_mut().selected_app_audio = None;
        });
        for app in inv.apps.iter().take(5) {
            let selected = st.selected_app_audio.as_deref() == Some(app.as_str());
            let item = make_pop_item(None, app, Some("Isolate app audio"), selected);
            let s = Rc::clone(state);
            let app = app.clone();
            pick(box_w, pop, on_refresh, item, move || {
                let mut s = s.borrow_mut();
                s.selected_app_audio = Some(app.clone());
                s.system_audio = true;
            });
        }
    }
}

fn rebuild_camera_popover(
    box_w: &GtkBox,
    pop: &Popover,
    state: &Rc<RefCell<PillState>>,
    inv: &BridgeCameraInventory,
    on_refresh: &Rc<dyn Fn()>,
) {
    clear_box(box_w);
    let st = state.borrow().clone();
    box_w.append(&make_pop_heading("Camera Overlay"));
    let s = Rc::clone(state);
    switch_row(
        box_w,
        "Record Camera Bubble",
        st.webcam_enabled,
        on_refresh,
        move |on| {
            s.borrow_mut().webcam_enabled = on;
        },
    );
    if inv.devices.is_empty() {
        let none = Label::new(Some("No cameras found"));
        none.add_css_class("pop-item-sub");
        none.add_css_class("pop-row");
        none.set_halign(Align::Start);
        box_w.append(&none);
        return;
    }
    box_w.append(&make_pop_sep());
    box_w.append(&make_pop_heading("V4L2 Devices"));
    for cam in inv.devices.iter().take(5) {
        let selected = st.selected_camera.as_deref() == Some(cam.device.as_str())
            || (st.selected_camera.is_none() && cam.device == "/dev/video0");
        let item = make_pop_item(Some(Icon::Camera), &cam.name, Some(&cam.device), selected);
        let s = Rc::clone(state);
        let dev = cam.device.clone();
        pick(box_w, pop, on_refresh, item, move || {
            let mut s = s.borrow_mut();
            s.selected_camera = Some(dev.clone());
            s.webcam_enabled = true;
        });
    }
}

fn rebuild_shot_popover(box_w: &GtkBox, pop: &Popover, start: &Rc<dyn Fn(ShotRequest)>) {
    clear_box(box_w);
    box_w.append(&make_pop_heading("Screenshot"));
    let items: [(Icon, &str, &str, ShotRequest); 6] = [
        (
            Icon::SourceArea,
            "Freeze & select",
            "Click a window or drag a region",
            ShotRequest::Freeze(freeze_shot::Mode::Screenshot),
        ),
        (
            Icon::SourceArea,
            "Scroll capture",
            "Select a region, scroll & stitch",
            ShotRequest::Freeze(freeze_shot::Mode::Scroll),
        ),
        (
            Icon::Text,
            "Copy text",
            "Select a region to copy its text",
            ShotRequest::Freeze(freeze_shot::Mode::Ocr),
        ),
        (
            Icon::Annotate,
            "Capture & annotate",
            "Mark up, redact, then copy",
            ShotRequest::Freeze(freeze_shot::Mode::Annotate),
        ),
        (
            Icon::SourceWindow,
            "Focused window",
            "Instant",
            ShotRequest::Direct("window"),
        ),
        (
            Icon::SourceMonitor,
            "Whole display",
            "Instant",
            ShotRequest::Direct("screen"),
        ),
    ];
    for (icon, label, sub, shot) in items {
        let item = make_pop_item(Some(icon), label, Some(sub), false);
        let start = Rc::clone(start);
        let pop = pop.clone();
        item.connect_clicked(move |_| {
            pop.popdown();
            start(shot);
        });
        box_w.append(&item);
    }
}

fn rebuild_pins_popover(
    box_w: &GtkBox,
    pop: &Popover,
    ui: &Rc<Ui>,
    window: &ApplicationWindow,
    on_refresh: &Rc<dyn Fn()>,
) {
    clear_box(box_w);
    box_w.append(&make_pop_heading("Captures"));
    let app = ui.app.clone();
    pick(
        box_w,
        pop,
        on_refresh,
        make_pop_item(Some(Icon::Screenshot), "Open last capture", None, false),
        move || open_last_shot(&app),
    );
    let tray = Rc::clone(&ui.tray);
    pick(
        box_w,
        pop,
        on_refresh,
        make_pop_item(
            Some(Icon::PinsTray),
            "Recent captures",
            Some("Copy, drag or annotate"),
            false,
        ),
        move || tray.toggle(),
    );
    let fast = ui.prefs.borrow().fast_paste;
    let prefs = Rc::clone(&ui.prefs);
    pick(
        box_w,
        pop,
        on_refresh,
        make_pop_item(
            Some(Icon::Copy),
            "Fast Paste",
            Some("Copy, then only a quiet chip"),
            fast,
        ),
        move || {
            let mut p = prefs.borrow_mut();
            p.fast_paste = !p.fast_paste;
            p.save();
        },
    );
    let sounds = ui.prefs.borrow().sfx_enabled;
    let prefs = Rc::clone(&ui.prefs);
    pick(
        box_w,
        pop,
        on_refresh,
        make_pop_item(
            None,
            "Sound effects",
            Some("Shutter, copy, pin and record chimes"),
            sounds,
        ),
        move || {
            let mut p = prefs.borrow_mut();
            p.sfx_enabled = !p.sfx_enabled;
            p.save();
        },
    );
    let compact = ui.prefs.borrow().compact;
    let prefs = Rc::clone(&ui.prefs);
    pick(
        box_w,
        pop,
        on_refresh,
        make_pop_item(
            Some(Icon::Collapse),
            "Compact mode",
            Some("Grip, Record, Screenshot · middle-click the grip"),
            compact,
        ),
        move || {
            let mut p = prefs.borrow_mut();
            p.compact = !p.compact;
            p.save();
        },
    );
    box_w.append(&make_pop_sep());
    let pref = ui.prefs.borrow().theme;
    box_w.append(&make_pop_heading(&format!(
        "Glass · {}",
        ui.theme.get().label()
    )));
    for choice in [
        glass::ThemePref::Auto,
        glass::ThemePref::Light,
        glass::ThemePref::Dark,
    ] {
        let weak = Rc::downgrade(ui);
        pick(
            box_w,
            pop,
            on_refresh,
            make_pop_item(None, choice.label(), None, pref == choice),
            move || {
                if let Some(ui) = weak.upgrade() {
                    {
                        let mut p = ui.prefs.borrow_mut();
                        p.theme = choice;
                        p.save();
                    }
                    apply_theme(&ui);
                }
            },
        );
    }
    box_w.append(&make_pop_sep());
    pick(
        box_w,
        pop,
        on_refresh,
        make_pop_item(Some(Icon::Annotate), "Open Reaper Studio", None, false),
        open_studio_window,
    );
    let win = window.downgrade();
    pick(
        box_w,
        pop,
        on_refresh,
        make_pop_item(
            Some(Icon::Close),
            "Hide pill",
            Some("Super+Shift+K or reaper pill brings it back"),
            false,
        ),
        move || {
            if let Some(w) = win.upgrade() {
                w.set_visible(false);
            }
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn rebuild_ear_popover(
    box_w: &GtkBox,
    pop: &Popover,
    prefs: &Rc<RefCell<Prefs>>,
    window: &ApplicationWindow,
    pos: &Rc<Cell<Option<PillPos>>>,
    pos_path: &Path,
    recording: bool,
    user_shown_while_recording: &Rc<Cell<bool>>,
    recenter: &Rc<dyn Fn()>,
    on_refresh: &Rc<dyn Fn()>,
) {
    clear_box(box_w);
    box_w.append(&make_pop_heading("Pill"));
    if !recording || kuwai_hosts_recording() {
        let win = window.downgrade();
        let user_shown = Rc::clone(user_shown_while_recording);
        pick(
            box_w,
            pop,
            on_refresh,
            make_pop_item(
                Some(Icon::Close),
                "Hide pill",
                Some("Hold grip or Super+Shift+K to toggle"),
                false,
            ),
            move || {
                user_shown.set(false);
                if let Some(w) = win.upgrade() {
                    w.set_visible(false);
                }
            },
        );
    }
    let cur_conn = pill_monitor(window).and_then(|m| m.connector());
    for mon in gdk_monitors() {
        let Some(conn) = mon.connector() else {
            continue;
        };
        if cur_conn.as_deref() == Some(conn.as_str()) {
            continue;
        }
        let label = format!("Move to {conn}");
        let win_m = window.clone();
        let pos_m = Rc::clone(pos);
        let path_m = pos_path.to_path_buf();
        let prefs_m = Rc::clone(prefs);
        let mon_m = mon.clone();
        let conn_str = conn.to_string();
        pick(
            box_w,
            pop,
            on_refresh,
            make_pop_item(Some(Icon::SourceMonitor), &label, None, false),
            move || {
                pos_m.set(load_pill_pos(&path_m, Some(&mon_m)));
                move_pill_to_monitor(&win_m, &pos_m, &mon_m);
                if !recording {
                    let mut p = prefs_m.borrow_mut();
                    p.pill_display = Some(conn_str.clone());
                    p.save();
                }
            },
        );
    }
    let hide_on_rec = prefs.borrow().hide_during_recording;
    let p_rec = Rc::clone(prefs);
    pick(
        box_w,
        pop,
        on_refresh,
        make_pop_item(
            None,
            "Hide while recording",
            Some("Instead of moving to another screen"),
            hide_on_rec,
        ),
        move || {
            let mut p = p_rec.borrow_mut();
            p.hide_during_recording = !p.hide_during_recording;
            p.save();
        },
    );
    let compact = prefs.borrow().compact;
    let p = Rc::clone(prefs);
    pick(
        box_w,
        pop,
        on_refresh,
        make_pop_item(
            Some(if compact {
                Icon::Expand
            } else {
                Icon::Collapse
            }),
            if compact {
                "Expand pill"
            } else {
                "Compact mode"
            },
            Some("Middle-click the grip"),
            false,
        ),
        move || {
            let mut p = p.borrow_mut();
            p.compact = !p.compact;
            p.save();
        },
    );
    let recenter = Rc::clone(recenter);
    pick(
        box_w,
        pop,
        on_refresh,
        make_pop_item(None, "Re-centre", Some("Double-click the grip"), false),
        move || recenter(),
    );
}

fn pill_button(icon: Icon, title: &'static str, desc: &'static str) -> (Button, IconView) {
    let view = IconView::new(icon);
    let btn = Button::new();
    btn.set_child(Some(view.widget()));
    btn.add_css_class("pill-btn");
    btn.update_property(&[A11y::Label(title)]);
    attach_custom_tooltip(&btn, title, desc);
    (btn, view)
}

fn divider() -> DrawingArea {
    let area = DrawingArea::new();
    area.set_content_width(1);
    area.set_content_height(21);
    area.set_valign(Align::Center);
    area.add_css_class("pill-divider");
    area.set_draw_func(|area, cr, _, h| {
        glass::set_surface_scale(area, cr);
        let _ = glass::draw_dashed_divider(cr, 0.0, 0.0, f64::from(h), Rgba::from(area.color()));
    });
    area
}

fn popover_for(parent: &impl IsA<Widget>) -> (Popover, GtkBox) {
    let content = GtkBox::new(Orientation::Vertical, 2);
    let pop = Popover::builder()
        .child(&content)
        .position(PositionType::Top)
        .has_arrow(false)
        .build();
    pop.add_css_class("pill-popover");
    pop.set_offset(0, -8);
    pop.set_parent(parent);
    let owned = pop.clone();
    parent.connect_destroy(move |_| owned.unparent());
    (pop, content)
}

fn on_secondary_click(widget: &impl IsA<Widget>, action: impl Fn() + 'static) {
    let gesture = GestureClick::new();
    gesture.set_button(gdk::BUTTON_SECONDARY);
    gesture.connect_pressed(move |g, _, _, _| {
        g.set_state(EventSequenceState::Claimed);
        action();
    });
    widget.add_controller(gesture);
}

/// The `( ● Record )` pill-in-pill, painted in Cairo so it nests exactly in the glass.
pub(crate) fn cta_button(
    theme: &Rc<Cell<GlassTheme>>,
    lead: &impl IsA<Widget>,
    label: &Label,
) -> Button {
    let btn = Button::new();
    btn.add_css_class("pill-cta");
    let overlay = Overlay::new();
    let bg = DrawingArea::new();
    bg.set_can_target(false);
    {
        let weak = btn.downgrade();
        let theme = Rc::clone(theme);
        bg.set_draw_func(move |area, cr, w, h| {
            glass::set_surface_scale(area, cr);
            let flags = weak
                .upgrade()
                .map_or(StateFlags::NORMAL, |b| b.state_flags());
            let _ = glass::draw_cta_capsule(
                cr,
                f64::from(w),
                f64::from(h),
                theme.get(),
                flags.contains(StateFlags::PRELIGHT),
                flags.contains(StateFlags::ACTIVE),
            );
        });
    }
    let row = GtkBox::new(Orientation::Horizontal, 7);
    row.add_css_class("pill-cta-row");
    row.set_halign(Align::Center);
    row.set_valign(Align::Center);
    row.append(lead);
    row.append(label);
    overlay.set_child(Some(&bg));
    overlay.add_overlay(&row);
    overlay.set_measure_overlay(&row, true);
    btn.set_child(Some(&overlay));
    let bg_weak = bg.downgrade();
    btn.connect_state_flags_changed(move |_, _| {
        if let Some(bg) = bg_weak.upgrade() {
            bg.queue_draw();
        }
    });
    btn
}

/// The accent square that glides behind the active source on an ease-out tick.
struct Slide {
    area: DrawingArea,
    buttons: Vec<Button>,
    index: Cell<usize>,
    from: Cell<f64>,
    x: Cell<f64>,
    started: Cell<Option<Instant>>,
}

fn ease_out(t: f64) -> f64 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(4)
}

impl Slide {
    fn new(buttons: Vec<Button>, theme: &Rc<Cell<GlassTheme>>, index: usize) -> Rc<Self> {
        let area = DrawingArea::new();
        area.set_can_target(false);
        let slide = Rc::new(Self {
            area,
            buttons,
            index: Cell::new(index),
            from: Cell::new(f64::NAN),
            x: Cell::new(f64::NAN),
            started: Cell::new(None),
        });
        let weak = Rc::downgrade(&slide);
        let theme = Rc::clone(theme);
        slide.area.set_draw_func(move |area, cr, _, _| {
            glass::set_surface_scale(area, cr);
            let Some(s) = weak.upgrade() else {
                return;
            };
            let Some(bounds) = s
                .buttons
                .get(s.index.get())
                .and_then(|b| b.compute_bounds(area))
            else {
                return;
            };
            let target = f64::from(bounds.x());
            let x = match s.started.get() {
                Some(t0) if s.from.get().is_finite() => {
                    let t = t0.elapsed().as_secs_f64() * 1000.0 / SLIDE_MS;
                    if t >= 1.0 {
                        s.started.set(None);
                    }
                    s.from.get() + (target - s.from.get()) * ease_out(t)
                }
                _ => target,
            };
            s.x.set(x);
            let _ = glass::draw_source_highlight(
                cr,
                x,
                f64::from(bounds.y()),
                f64::from(bounds.width()),
                f64::from(bounds.height()),
                theme.get(),
            );
        });
        slide
    }

    fn set(self: &Rc<Self>, index: usize) {
        if self.index.replace(index) == index {
            return;
        }
        if glass::reduce_motion() {
            self.started.set(None);
            self.area.queue_draw();
            return;
        }
        self.from.set(self.x.get());
        self.started.set(Some(Instant::now()));
        let weak = Rc::downgrade(self);
        self.area.add_tick_callback(move |area, _| {
            area.queue_draw();
            match weak.upgrade() {
                Some(s) if s.started.get().is_some() => glib::ControlFlow::Continue,
                _ => glib::ControlFlow::Break,
            }
        });
    }
}

fn replacement_executable() -> Option<PathBuf> {
    let executable = fs::read_link("/proc/self/exe").ok()?;
    let path = executable
        .as_os_str()
        .as_bytes()
        .strip_suffix(b" (deleted)")?;
    Some(PathBuf::from(std::ffi::OsString::from_vec(path.to_vec())))
}

pub(crate) fn executable_is_deleted() -> bool {
    replacement_executable().is_some()
}

fn build_ui(
    app: &Application,
    start_visible: bool,
    idle_exit_secs: u64,
    initial: Option<IpcCommand>,
) {
    glass::read_motion_setting();
    let text_scale = text_scale::TextScale::install(OVERLAY_CSS, STYLE_PROVIDER_PRIORITY_USER + 10);
    match quick_annotate::recover_pending_save() {
        Ok(true) => {
            thread::spawn(|| BridgeClient::from_env().signal_catalog_change());
        }
        Ok(false) => {}
        Err(error) => eprintln!("reaper-overlay: could not finish an annotation save: {error:#}"),
    }
    provenance::sweep_drafts(&runtime_dir());
    provenance::sweep_ocr_scratch(&pins_tray::media_dir());

    let prefs = Rc::new(RefCell::new(Prefs::load()));
    let settings = glass::color_scheme_settings();
    let theme = Rc::new(Cell::new(glass::detect_theme(
        prefs.borrow().theme,
        settings.as_ref(),
    )));
    let mut pill = PillState::default();
    if let Some(source) = prefs.borrow().source.as_deref().and_then(PillSource::parse) {
        pill.source = source;
    }
    if let Some(restored) = std::env::var("REAPER_OVERLAY_RESUME_STATE")
        .ok()
        .and_then(|json| serde_json::from_str::<PillState>(&json).ok())
    {
        pill = restored;
        pill.popover_open = false;
    }
    let state = Rc::new(RefCell::new(pill));
    let client = Rc::new(RefCell::new(BridgeClient::from_env()));
    let shot_pending = Rc::new(Cell::new(false));
    let user_shown_while_recording = Rc::new(Cell::new(false));

    let window = ApplicationWindow::builder()
        .application(app)
        .title("Reaper Pill")
        .decorated(false)
        .resizable(false)
        .build();
    window.add_css_class("reaper-window");
    window.add_css_class("reaper-pill-window");
    theme.get().apply_class(&window);
    window.init_layer_shell();
    window.set_layer(Layer::Overlay);
    window.set_namespace(Some("reaper-pill"));
    window.set_anchor(Edge::Bottom, true);
    window.set_exclusive_zone(-1);
    window.set_keyboard_mode(KeyboardMode::OnDemand);
    let pos_path = pill_pos_path();
    let home_monitor = pointer_gdk_monitor()
        .or_else(focused_gdk_monitor)
        .or_else(|| {
            prefs
                .borrow()
                .pill_display
                .as_deref()
                .and_then(monitor_named)
        });
    let pos = Rc::new(Cell::new(load_pill_pos(&pos_path, home_monitor.as_ref())));
    if let Some(monitor) = home_monitor.as_ref() {
        window.set_monitor(Some(monitor));
        if let Some((p, viewport)) = pos.get().zip(pill_viewport(monitor)) {
            pos.set(Some(viewport.clamp(p, pill_extent(&window))));
        }
    }
    place_pill(&window, pos.get());

    let placement: Box<dyn Fn() -> Placement> = {
        let win = window.downgrade();
        let pos = Rc::clone(&pos);
        Box::new(move || {
            let Some(win) = win.upgrade().filter(|w| w.is_visible()) else {
                return Placement {
                    left: None,
                    bottom: DEFAULT_BOTTOM + glass::PILL_HEIGHT as i32 + TRAY_GAP,
                    monitor: recording_overlay_monitor(),
                };
            };
            let monitor = pill_monitor(&win);
            let mon_h = monitor
                .as_ref()
                .and_then(monitor_layout)
                .map(|g| g.height());
            let pill_bottom = win.margin(Edge::Bottom);
            let above = pill_bottom + win.height() + TRAY_GAP;
            let room = mon_h.map_or(i32::MAX, |h| h - above - 8);
            let bottom = if room < pins_tray::TRAY_HEIGHT_EST {
                (pill_bottom - TRAY_GAP - pins_tray::TRAY_HEIGHT_EST).max(8)
            } else {
                above
            };
            let left = pos.get().map(|p| {
                let tray_w = pins_tray::TRAY_WIDTH + 2;
                let centre = p.left + win.width() / 2 - tray_w / 2;
                let max = monitor_size(&win).map_or(centre, |(mw, _)| (mw - tray_w - 8).max(8));
                centre.clamp(8, max.max(8))
            });
            Placement {
                left,
                bottom,
                monitor,
            }
        })
    };
    let tray = PinsTray::new(
        app,
        Rc::clone(&prefs),
        Rc::clone(&theme),
        placement,
        Box::new(notify_captures_changed),
    );
    let shared = Rc::new(Ui {
        app: app.clone(),
        client: Rc::clone(&client),
        prefs: Rc::clone(&prefs),
        theme: Rc::clone(&theme),
        tray: Rc::clone(&tray),
        settings,
        look_monitors: RefCell::new(Vec::new()),
        _text_scale: text_scale,
        captures_changed: RefCell::new(None),
    });
    UI.with(|cell| *cell.borrow_mut() = Some(Rc::clone(&shared)));
    watch_theme(&shared);

    let stage = GtkBox::new(Orientation::Horizontal, 0);
    stage.add_css_class("pill-stage");
    let glass_overlay = Overlay::new();
    let glass_bg = DrawingArea::new();
    glass_bg.set_hexpand(true);
    glass_bg.set_vexpand(true);
    glass_bg.set_can_target(false);
    {
        let st = Rc::clone(&state);
        let theme = Rc::clone(&theme);
        glass_bg.set_draw_func(move |area, cr, w, h| {
            glass::set_surface_scale(area, cr);
            let _ = glass::draw_pill_backdrop(
                cr,
                f64::from(w),
                f64::from(h),
                theme.get(),
                st.borrow().recording,
                EAR_WIDTH,
            );
        });
    }
    let capsule = GtkBox::new(Orientation::Horizontal, 0);
    capsule.add_css_class("pill-capsule");
    capsule.set_valign(Align::Center);
    glass_overlay.set_child(Some(&glass_bg));
    glass_overlay.add_overlay(&capsule);
    glass_overlay.set_measure_overlay(&capsule, true);
    stage.append(&glass_overlay);
    window.set_child(Some(&stage));

    let ear_box = GtkBox::new(Orientation::Horizontal, 0);
    ear_box.add_css_class("pill-ear");
    ear_box.set_size_request(EAR_WIDTH as i32, -1);
    let grip = IconView::new(Icon::GripDots);
    grip.widget().add_css_class("pill-grip");
    grip.widget().set_hexpand(true);
    ear_box.append(grip.widget());
    let ear = Overlay::new();
    ear.add_css_class("pill-ear-wrap");
    ear.set_child(Some(&ear_box));
    ear_box.set_cursor_from_name(Some("grab"));
    ear_box.update_property(&[A11y::Label("Move pill (hold or right-click for menu)")]);
    capsule.append(&ear);

    let body = Stack::new();
    body.set_transition_type(StackTransitionType::Crossfade);
    body.set_transition_duration(200);
    body.set_interpolate_size(true);
    body.set_hhomogeneous(false);
    body.set_vhomogeneous(false);
    capsule.append(&body);

    let idle_box = GtkBox::new(Orientation::Horizontal, 2);
    idle_box.add_css_class("pill-body");
    idle_box.set_valign(Align::Center);

    let source_row = GtkBox::new(Orientation::Horizontal, 2);
    let mut source_buttons = Vec::new();
    for source in PillSource::ALL {
        let (btn, _) = pill_button(source.icon(), source.title(), source.hint());
        btn.add_css_class("pill-source");
        source_row.append(&btn);
        source_buttons.push(btn);
    }
    let slide = Slide::new(
        source_buttons.clone(),
        &theme,
        state.borrow().source.index(),
    );
    let source_strip = Overlay::new();
    source_strip.set_child(Some(&slide.area));
    source_strip.add_overlay(&source_row);
    source_strip.set_measure_overlay(&source_row, true);
    idle_box.append(&source_strip);
    idle_box.append(&divider());

    let (mic_btn, mic_view) = pill_button(
        Icon::Mic,
        "Microphone",
        "Click to mute · right-click for audio tracks",
    );
    let (zoom_btn, _) = pill_button(
        Icon::CursorZoom,
        "Auto-zoom on clicks",
        "Spring camera follows your clicks",
    );
    let (cam_btn, cam_view) = pill_button(
        Icon::CameraOff,
        "Camera bubble",
        "Click to toggle · right-click for devices",
    );
    let (pins_btn, pins_view) = pill_button(
        Icon::PinsTray,
        "Recent captures",
        "Click for the tray · right-click for more",
    );
    let (shot_btn, _) = pill_button(
        Icon::Screenshot,
        "Screenshot",
        "Select a region · right-click for more options",
    );
    let (fold_btn, _) = pill_button(
        Icon::Collapse,
        "Compact",
        "Tuck the pill down to Record and Screenshot",
    );
    fold_btn.add_css_class("pill-fold");
    for b in [
        &mic_btn, &zoom_btn, &cam_btn, &pins_btn, &shot_btn, &fold_btn,
    ] {
        idle_box.append(b);
    }
    idle_box.append(&divider());

    let rec_dot = GtkBox::new(Orientation::Horizontal, 0);
    rec_dot.add_css_class("pill-rec-dot");
    rec_dot.set_valign(Align::Center);
    let rec_lbl = Label::new(Some("Record"));
    rec_lbl.add_css_class("pill-cta-label");
    let cta_btn = cta_button(&theme, &rec_dot, &rec_lbl);
    cta_btn.update_property(&[A11y::Label("Record")]);
    attach_custom_tooltip(&cta_btn, "Record", "Right-click for screenshot modes");
    let (hide_btn, _) = pill_button(Icon::Close, "Hide pill", "Super+Shift+K to bring it back");
    hide_btn.add_css_class("pill-fold");
    let hide_revealer = Revealer::builder()
        .transition_type(RevealerTransitionType::SlideRight)
        .transition_duration(160)
        .reveal_child(false)
        .child(&hide_btn)
        .build();
    idle_box.append(&cta_btn);
    idle_box.append(&hide_revealer);

    let rec_box = GtkBox::new(Orientation::Horizontal, 2);
    rec_box.add_css_class("pill-body");
    rec_box.set_valign(Align::Center);
    let live = GtkBox::new(Orientation::Horizontal, 7);
    live.add_css_class("pill-live");
    live.set_cursor_from_name(Some("grab"));
    live.update_property(&[A11y::Label("Move recording pill (right-click for menu)")]);
    let live_dot = GtkBox::new(Orientation::Horizontal, 0);
    live_dot.add_css_class("pill-live-dot");
    live_dot.set_valign(Align::Center);
    let timer_lbl = Label::new(Some("0:00"));
    timer_lbl.add_css_class("pill-timer");
    let mic_level = Rc::new(Cell::new(0.0_f64));
    let vu_meter = DrawingArea::new();
    vu_meter.set_content_width(22);
    vu_meter.set_content_height(16);
    vu_meter.set_valign(Align::Center);
    vu_meter.set_visible(false);
    {
        let mic_level = Rc::clone(&mic_level);
        vu_meter.set_draw_func(move |_, cr, w, h| {
            let lvl = mic_level.get().clamp(0.0, 1.0);
            let weights = [0.62_f64, 1.0, 0.84, 0.54];
            let bar_w = 3.0_f64;
            let gap = 2.5_f64;
            let total_w = weights.len() as f64 * bar_w + (weights.len() - 1) as f64 * gap;
            let x0 = (f64::from(w) - total_w) * 0.5;
            let max_h = f64::from(h) - 2.0;
            for (i, weight) in weights.iter().enumerate() {
                let bh = (3.0 + lvl * weight * (max_h - 3.0)).clamp(3.0, max_h);
                let bx = x0 + i as f64 * (bar_w + gap);
                let by = (f64::from(h) - bh) * 0.5;
                if lvl > 0.08 {
                    cr.set_source_rgba(0.20, 0.83, 0.60, 0.92);
                } else {
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.34);
                }
                let r = bar_w * 0.5;
                cr.new_sub_path();
                cr.arc(bx + r, by + r, r, std::f64::consts::PI, 0.0);
                cr.arc(bx + r, by + bh - r, r, 0.0, std::f64::consts::PI);
                cr.close_path();
                let _ = cr.fill();
            }
        });
    }
    live.append(&live_dot);
    live.append(&timer_lbl);
    live.append(&vu_meter);
    let start_vu: Rc<dyn Fn()> = {
        let st_c = Rc::clone(&state);
        let cli_c = Rc::clone(&client);
        let mic_level_c = Rc::clone(&mic_level);
        let vu_c = vu_meter.clone();
        let running = Rc::new(Cell::new(false));
        let inflight = Rc::new(Cell::new(false));
        Rc::new(move || {
            if running.replace(true) {
                return;
            }
            let st_c = Rc::clone(&st_c);
            let cli_c = Rc::clone(&cli_c);
            let mic_level_c = Rc::clone(&mic_level_c);
            let vu_c = vu_c.clone();
            let running = Rc::clone(&running);
            let inflight = Rc::clone(&inflight);
            glib::timeout_add_local(Duration::from_millis(140), move || {
                let active = {
                    let s = st_c.borrow();
                    s.recording && s.mic_enabled && !s.paused && s.stop != StopState::Pending
                };
                if !active {
                    running.set(false);
                    mic_level_c.set(0.0);
                    vu_c.queue_draw();
                    return glib::ControlFlow::Break;
                }
                if !inflight.replace(true) {
                    let bridge = cli_c.borrow().clone();
                    let mic_level = Rc::clone(&mic_level_c);
                    let vu = vu_c.clone();
                    let inflight = Rc::clone(&inflight);
                    glib::spawn_future_local(async move {
                        let level = gio::spawn_blocking(move || bridge.audio_level(true))
                            .await
                            .ok()
                            .flatten();
                        inflight.set(false);
                        let next = level.map_or(0.0, |lvl| {
                            if lvl.mic_muted {
                                0.0
                            } else {
                                f64::from(lvl.mic_level.max(lvl.mic_peak * 0.72)).clamp(0.0, 1.0)
                            }
                        });
                        if (next - mic_level.get()).abs() > 0.001 {
                            mic_level.set(next);
                            vu.queue_draw();
                        }
                    });
                }
                glib::ControlFlow::Continue
            });
        })
    };
    rec_box.append(&live);
    rec_box.append(&divider());
    let (pause_btn, pause_view) =
        pill_button(Icon::Pause, "Pause / Resume", "Default Super+Shift+P");
    rec_box.append(&pause_btn);
    rec_box.append(&divider());
    let stop_icon = IconView::new(Icon::Stop);
    stop_icon.widget().add_css_class("pill-stop-icon");
    let stop_lbl = Label::new(Some("Stop"));
    stop_lbl.add_css_class("pill-cta-label");
    let stop_btn = cta_button(&theme, stop_icon.widget(), &stop_lbl);
    stop_btn.update_property(&[A11y::Label("Stop recording")]);
    attach_custom_tooltip(
        &stop_btn,
        "Stop recording",
        "Save & open in Reaper Studio · default Super+Ctrl+Shift+R",
    );
    rec_box.append(&stop_btn);

    let compact_box = GtkBox::new(Orientation::Horizontal, 2);
    compact_box.add_css_class("pill-body");
    compact_box.add_css_class("is-compact");
    compact_box.set_valign(Align::Center);
    let compact_dot = GtkBox::new(Orientation::Horizontal, 0);
    compact_dot.add_css_class("pill-rec-dot");
    compact_dot.set_valign(Align::Center);
    let compact_lbl = Label::new(Some("Rec"));
    compact_lbl.add_css_class("pill-cta-label");
    let compact_cta = cta_button(&theme, &compact_dot, &compact_lbl);
    compact_cta.update_property(&[A11y::Label("Record")]);
    attach_custom_tooltip(&compact_cta, "Record", "Right-click for screenshot modes");
    let (compact_shot, _) = pill_button(
        Icon::Screenshot,
        "Screenshot",
        "Select a region · right-click for more options",
    );
    let (expand_btn, _) = pill_button(Icon::Expand, "Expand", "Bring back every control");
    expand_btn.add_css_class("pill-fold");
    let (compact_hide, _) = pill_button(Icon::Close, "Hide pill", "Super+Shift+K to bring it back");
    compact_hide.add_css_class("pill-fold");
    let compact_hide_revealer = Revealer::builder()
        .transition_type(RevealerTransitionType::SlideRight)
        .transition_duration(160)
        .reveal_child(false)
        .child(&compact_hide)
        .build();
    compact_box.append(&compact_cta);
    compact_box.append(&compact_shot);
    compact_box.append(&expand_btn);
    compact_box.append(&compact_hide_revealer);

    body.add_named(&idle_box, Some("idle"));
    body.add_named(&rec_box, Some("rec"));
    body.add_named(&compact_box, Some("compact"));

    let last_input_region: Rc<Cell<Option<InputRegionKey>>> = Rc::new(Cell::new(None));
    let refresh_ui: Rc<dyn Fn()> = {
        let application = app.clone();
        let idle_inhibitor = Cell::new(None::<u32>);
        let state = Rc::clone(&state);
        let window = window.clone();
        let hit = glass_overlay.clone();
        let last_region = Rc::clone(&last_input_region);
        let glass_bg = glass_bg.clone();
        let body = body.clone();
        let sources = source_buttons.clone();
        let slide = Rc::clone(&slide);
        let mic_btn = mic_btn.clone();
        let zoom_btn = zoom_btn.clone();
        let cam_btn = cam_btn.clone();
        let live_dot = live_dot.clone();
        let timer_lbl = timer_lbl.clone();
        let vu_meter = vu_meter.clone();
        let pause_btn = pause_btn.clone();
        let stop_btn = stop_btn.clone();
        let stop_lbl = stop_lbl.clone();
        let cta_btn = cta_btn.clone();
        let compact_cta = compact_cta.clone();
        let rec_lbl = rec_lbl.clone();
        let compact_lbl = compact_lbl.clone();
        let prefs = Rc::clone(&prefs);
        let start_vu = Rc::clone(&start_vu);
        Rc::new(move || {
            let st = state.borrow().clone();
            if st.recording && idle_inhibitor.get().is_none() {
                let cookie = application.inhibit(
                    None::<&gtk4::Window>,
                    gtk4::ApplicationInhibitFlags::IDLE,
                    Some("Reaper is recording"),
                );
                idle_inhibitor.set(Some(cookie));
            } else if st.stop_confirmed() {
                if let Some(cookie) = idle_inhibitor.take().filter(|cookie| *cookie != 0) {
                    application.uninhibit(cookie);
                }
            }
            cta_btn.set_sensitive(!st.starting && !st.saving);
            compact_cta.set_sensitive(!st.starting && !st.saving);
            rec_lbl.set_text(if st.starting { "Starting…" } else { "Record" });
            compact_lbl.set_text(if st.starting { "Starting…" } else { "Rec" });
            body.set_visible_child_name(if st.recording || st.saving {
                "rec"
            } else if prefs.borrow().compact {
                "compact"
            } else {
                "idle"
            });
            if st.recording || st.saving {
                timer_lbl.set_text(&format_timer(st.elapsed_ms));
                let live_mic = st.mic_enabled && !st.paused;
                vu_meter.set_visible(live_mic);
                if live_mic && st.stop != StopState::Pending {
                    start_vu();
                }
                stop_btn.set_sensitive(!st.saving && st.stop != StopState::Pending);
                pause_btn.set_sensitive(
                    !st.saving && !st.pause_pending && st.stop != StopState::Pending,
                );
                stop_lbl.set_text(match (st.saving, st.stop) {
                    (true, _) | (_, StopState::Pending) => "Saving…",
                    (_, StopState::Ready) => "Stop",
                    (_, StopState::Failed) => "Retry stop",
                });
                let saving = st.saving || st.stop == StopState::Pending;
                if saving {
                    live_dot.add_css_class("is-saving");
                } else {
                    live_dot.remove_css_class("is-saving");
                }
                if st.paused {
                    live_dot.add_css_class("is-paused");
                    pause_view.set_icon(Icon::Play);
                } else {
                    live_dot.remove_css_class("is-paused");
                    pause_view.set_icon(Icon::Pause);
                }
            } else {
                for (source, btn) in PillSource::ALL.iter().zip(&sources) {
                    if *source == st.source {
                        btn.add_css_class("is-active");
                    } else {
                        btn.remove_css_class("is-active");
                    }
                }
                slide.set(st.source.index());
                let src = Some(st.source.as_str().to_owned());
                if prefs.borrow().source != src {
                    let mut p = prefs.borrow_mut();
                    p.source = src;
                    p.save();
                }
                mic_view.set_icon(if st.mic_enabled {
                    Icon::Mic
                } else {
                    Icon::MicOff
                });
                for (btn, off) in [(&mic_btn, !st.mic_enabled), (&cam_btn, !st.webcam_enabled)] {
                    if off {
                        btn.add_css_class("is-muted");
                    } else {
                        btn.remove_css_class("is-muted");
                    }
                }
                cam_view.set_icon(if st.webcam_enabled {
                    Icon::Camera
                } else {
                    Icon::CameraOff
                });
                for (btn, on) in [(&zoom_btn, st.auto_zoom), (&cam_btn, st.webcam_enabled)] {
                    if on {
                        btn.add_css_class("is-on");
                    } else {
                        btn.remove_css_class("is-on");
                    }
                }
            }
            glass_bg.queue_draw();
            let win = window.clone();
            let hit = hit.clone();
            let open = st.popover_open;
            let last_region = Rc::clone(&last_region);
            glib::idle_add_local_once(move || {
                update_input_region(&win, &hit, open, &last_region);
            });
        })
    };

    {
        let tray = Rc::downgrade(&tray);
        let theme = Rc::clone(&theme);
        let pins_btn = pins_btn.clone();
        let changed: Rc<dyn Fn()> = Rc::new(move || {
            let Some(tray) = tray.upgrade() else {
                return;
            };
            let open = tray.is_open();
            if open {
                pins_view.set_badge(None);
                pins_btn.add_css_class("is-on");
            } else {
                pins_btn.remove_css_class("is-on");
                let weak = Rc::downgrade(&tray);
                let pins_view = pins_view.clone();
                let theme = Rc::clone(&theme);
                tray.check_unseen(move |unseen| {
                    let still_closed = weak.upgrade().is_some_and(|t| !t.is_open());
                    pins_view.set_badge((unseen && still_closed).then(|| theme.get().accent()));
                });
            }
        });
        *shared.captures_changed.borrow_mut() = Some(changed);
    }

    {
        let hit = glass_overlay.clone();
        let st = Rc::clone(&state);
        let last_region = Rc::clone(&last_input_region);
        window.connect_map(move |win| {
            last_region.set(None);
            if let Some(surface) = win.surface() {
                surface.set_input_region(None);
                last_region.set(Some(InputRegionKey::Full));
                win.queue_draw();
            }
            let win = win.clone();
            let hit = hit.clone();
            let open = st.borrow().popover_open;
            let last_region = Rc::clone(&last_region);
            glib::idle_add_local_once(move || {
                update_input_region(&win, &hit, open, &last_region);
            });
        });
    }
    {
        let win = window.clone();
        let hit = glass_overlay.clone();
        let st = Rc::clone(&state);
        let pos = Rc::clone(&pos);
        let last_region = Rc::clone(&last_input_region);
        glass_bg.connect_resize(move |_, _, _| {
            if let (Some(p), Some(viewport)) = (pos.get(), window_pill_viewport(&win)) {
                let clamped = viewport.clamp(p, pill_extent(&win));
                if clamped != p {
                    pos.set(Some(clamped));
                    place_pill(&win, Some(clamped));
                }
            } else if pos.get().is_none() {
                place_pill(&win, None);
            }
            let win = win.clone();
            let hit = hit.clone();
            let open = st.borrow().popover_open;
            let last_region = Rc::clone(&last_region);
            glib::idle_add_local_once(move || {
                update_input_region(&win, &hit, open, &last_region);
            });
        });
    }

    let recenter: Rc<dyn Fn()> = {
        let win = window.clone();
        let pos = Rc::clone(&pos);
        let path = pos_path.clone();
        Rc::new(move || {
            pos.set(None);
            place_pill(&win, None);
            save_pill_pos(&path, None, pill_monitor(&win).as_ref());
        })
    };
    let set_compact: Rc<dyn Fn(bool)> = {
        let prefs = Rc::clone(&prefs);
        let refresh = Rc::clone(&refresh_ui);
        Rc::new(move |on| {
            {
                let mut p = prefs.borrow_mut();
                if p.compact == on {
                    return;
                }
                p.compact = on;
                p.save();
            }
            refresh();
        })
    };

    let popovers: Rc<RefCell<Vec<glib::WeakRef<Popover>>>> = Rc::new(RefCell::new(Vec::new()));
    let track_popover = |pop: &Popover, on_show: Rc<dyn Fn()>| {
        popovers.borrow_mut().push(pop.downgrade());
        let st = Rc::clone(&state);
        let win = window.clone();
        let hit = glass_overlay.clone();
        let last_region = Rc::clone(&last_input_region);
        pop.connect_show(move |_| {
            {
                let mut s = st.borrow_mut();
                s.popover_open = true;
                s.last_visible_at = Instant::now();
            }
            win.set_keyboard_mode(KeyboardMode::OnDemand);
            update_input_region(&win, &hit, true, &last_region);
            on_show();
        });
        let st = Rc::clone(&state);
        let win = window.clone();
        let hit = glass_overlay.clone();
        let last_region = Rc::clone(&last_input_region);
        pop.connect_closed(move |_| {
            st.borrow_mut().popover_open = false;
            win.set_keyboard_mode(KeyboardMode::None);
            let w = win.clone();
            let h = hit.clone();
            let lr = Rc::clone(&last_region);
            glib::idle_add_local_once(move || update_input_region(&w, &h, false, &lr));
        });
    };

    let open_ear_menu: Rc<dyn Fn()> = {
        let (pop, content) = popover_for(&ear_box);
        let prefs = Rc::clone(&prefs);
        let win = window.clone();
        let pos_c = Rc::clone(&pos);
        let path_c = pos_path.clone();
        let st_c = Rc::clone(&state);
        let user_shown = Rc::clone(&user_shown_while_recording);
        let recenter = Rc::clone(&recenter);
        let refresh = Rc::clone(&refresh_ui);
        let pop_c = pop.clone();
        track_popover(
            &pop,
            Rc::new(move || {
                rebuild_ear_popover(
                    &content,
                    &pop_c,
                    &prefs,
                    &win,
                    &pos_c,
                    &path_c,
                    st_c.borrow().recording,
                    &user_shown,
                    &recenter,
                    &refresh,
                );
            }),
        );
        let pop_open = pop.clone();
        on_secondary_click(&ear_box, move || pop_open.popup());
        let pop_live = pop.clone();
        on_secondary_click(&live, move || pop_live.popup());
        Rc::new(move || pop.popup())
    };

    let cancel_drag = pill_drag::connect(
        &window,
        &ear_box,
        &[live.upcast_ref()],
        &glass_overlay,
        &pos,
        &pos_path,
        &prefs,
        &state,
        &recenter,
        &open_ear_menu,
    );
    {
        let tuck = GestureClick::new();
        tuck.set_button(gdk::BUTTON_MIDDLE);
        let prefs = Rc::clone(&prefs);
        let set = Rc::clone(&set_compact);
        tuck.connect_pressed(move |g, _, _, _| {
            g.set_state(EventSequenceState::Claimed);
            let on = !prefs.borrow().compact;
            set(on);
        });
        ear_box.add_controller(tuck);
    }
    for (btn, on) in [(&fold_btn, true), (&expand_btn, false)] {
        let set = Rc::clone(&set_compact);
        btn.connect_clicked(move |_| set(on));
    }
    for (trigger, revealer) in [
        (cta_btn.upcast_ref::<Widget>(), &hide_revealer),
        (expand_btn.upcast_ref::<Widget>(), &compact_hide_revealer),
    ] {
        let hover_count = Rc::new(Cell::new(0u32));
        let gen = Rc::new(Cell::new(0u64));
        let sync_region = {
            let win = window.clone();
            let hit = glass_overlay.clone();
            let glass = glass_bg.clone();
            let st = Rc::clone(&state);
            let lr = Rc::clone(&last_input_region);
            Rc::new(move || {
                glass.queue_draw();
                let open = st.borrow().popover_open;
                let w = win.clone();
                let h = hit.clone();
                let lr = Rc::clone(&lr);
                glib::idle_add_local_once(move || update_input_region(&w, &h, open, &lr));
            })
        };
        {
            let sync = Rc::clone(&sync_region);
            revealer.connect_child_revealed_notify(move |_| sync());
        }
        for target in [trigger, revealer.upcast_ref::<Widget>()] {
            let motion = EventControllerMotion::new();
            {
                let count = Rc::clone(&hover_count);
                let gen = Rc::clone(&gen);
                let rev = revealer.clone();
                let sync = Rc::clone(&sync_region);
                motion.connect_enter(move |_, _, _| {
                    count.set(count.get().saturating_add(1));
                    gen.set(gen.get().wrapping_add(1));
                    if !rev.reveals_child() {
                        rev.set_reveal_child(true);
                        sync();
                        let sync_later = Rc::clone(&sync);
                        glib::timeout_add_local_once(Duration::from_millis(180), move || {
                            sync_later();
                        });
                    }
                });
            }
            {
                let count = Rc::clone(&hover_count);
                let gen = Rc::clone(&gen);
                let rev = revealer.clone();
                let sync = Rc::clone(&sync_region);
                motion.connect_leave(move |_| {
                    count.set(count.get().saturating_sub(1));
                    if count.get() == 0 {
                        let ticket = gen.get().wrapping_add(1);
                        gen.set(ticket);
                        let count_c = Rc::clone(&count);
                        let gen_c = Rc::clone(&gen);
                        let rev_c = rev.clone();
                        let sync_c = Rc::clone(&sync);
                        glib::timeout_add_local_once(Duration::from_millis(320), move || {
                            if gen_c.get() == ticket && count_c.get() == 0 && rev_c.reveals_child()
                            {
                                rev_c.set_reveal_child(false);
                                sync_c();
                            }
                        });
                    }
                });
            }
            target.add_controller(motion);
        }
    }
    for btn in [&hide_btn, &compact_hide] {
        let hide_rev = hide_revealer.clone();
        let compact_rev = compact_hide_revealer.clone();
        btn.connect_clicked(move |_| {
            hide_rev.set_reveal_child(false);
            compact_rev.set_reveal_child(false);
        });
    }
    for btn in [&hide_btn, &compact_hide] {
        let win_h = window.clone();
        btn.connect_clicked(move |_| win_h.set_visible(false));
    }

    for (index, source) in PillSource::ALL.into_iter().enumerate() {
        let btn = &source_buttons[index];
        let picker = (source != PillSource::Region).then(|| {
            let (pop, content) = popover_for(btn);
            let st = Rc::clone(&state);
            let cli = Rc::clone(&client);
            let refresh = Rc::clone(&refresh_ui);
            let pop_c = pop.clone();
            track_popover(
                &pop,
                Rc::new(move || {
                    let mut c = cli.borrow_mut();
                    c.refresh_token();
                    let (monitors, windows) = match source {
                        PillSource::Screen => (c.capabilities().monitors, Vec::new()),
                        _ => (Vec::new(), c.windows()),
                    };
                    rebuild_source_popover(
                        &content, &pop_c, &st, source, &monitors, &windows, &refresh,
                    );
                }),
            );
            let right = pop.clone();
            on_secondary_click(btn, move || right.popup());
            pop
        });
        let st = Rc::clone(&state);
        let refresh = Rc::clone(&refresh_ui);
        btn.connect_clicked(move |_| {
            let already = st.borrow().source == source;
            if already {
                if let Some(pop) = picker.as_ref() {
                    pop.popup();
                    return;
                }
            }
            {
                let mut s = st.borrow_mut();
                s.source = source;
                match source {
                    PillSource::Screen => s.selected_window = None,
                    PillSource::Window => {
                        s.selected_display = None;
                        s.follow_monitor = false;
                    }
                    PillSource::Region => {
                        s.selected_window = None;
                        s.selected_display = None;
                        s.follow_monitor = false;
                    }
                }
            }
            refresh();
        });
    }

    {
        let st = Rc::clone(&state);
        let refresh = Rc::clone(&refresh_ui);
        mic_btn.connect_clicked(move |_| {
            {
                let mut s = st.borrow_mut();
                s.mic_enabled = !s.mic_enabled;
            }
            refresh();
        });
        let (pop, content) = popover_for(&mic_btn);
        let st = Rc::clone(&state);
        let cli = Rc::clone(&client);
        let refresh = Rc::clone(&refresh_ui);
        let pop_c = pop.clone();
        track_popover(
            &pop,
            Rc::new(move || {
                let mut c = cli.borrow_mut();
                c.refresh_token();
                let inv = c.audio_inventory();
                rebuild_audio_popover(&content, &pop_c, &st, &inv, &refresh);
            }),
        );
        on_secondary_click(&mic_btn, move || pop.popup());
    }
    {
        let st = Rc::clone(&state);
        let refresh = Rc::clone(&refresh_ui);
        zoom_btn.connect_clicked(move |_| {
            {
                let mut s = st.borrow_mut();
                s.auto_zoom = !s.auto_zoom;
            }
            refresh();
        });
    }
    {
        let st = Rc::clone(&state);
        let refresh = Rc::clone(&refresh_ui);
        cam_btn.connect_clicked(move |_| {
            {
                let mut s = st.borrow_mut();
                s.webcam_enabled = !s.webcam_enabled;
            }
            refresh();
        });
        let (pop, content) = popover_for(&cam_btn);
        let st = Rc::clone(&state);
        let cli = Rc::clone(&client);
        let refresh = Rc::clone(&refresh_ui);
        let pop_c = pop.clone();
        track_popover(
            &pop,
            Rc::new(move || {
                let mut c = cli.borrow_mut();
                c.refresh_token();
                let inv = c.cameras();
                rebuild_camera_popover(&content, &pop_c, &st, &inv, &refresh);
            }),
        );
        on_secondary_click(&cam_btn, move || pop.popup());
    }
    {
        let tray = Rc::clone(&tray);
        pins_btn.connect_clicked(move |_| tray.toggle());
        let (pop, content) = popover_for(&pins_btn);
        let shared = Rc::downgrade(&shared);
        let win = window.clone();
        let refresh = Rc::clone(&refresh_ui);
        let pop_c = pop.clone();
        track_popover(
            &pop,
            Rc::new(move || {
                if let Some(ui) = shared.upgrade() {
                    rebuild_pins_popover(&content, &pop_c, &ui, &win, &refresh);
                }
            }),
        );
        on_secondary_click(&pins_btn, move || pop.popup());
    }

    let hide_transient_surfaces: Rc<dyn Fn(bool, PinCover) -> HiddenSurfaces> = {
        let app = app.clone();
        let win = window.clone();
        let tray = Rc::clone(&tray);
        let popovers = Rc::clone(&popovers);
        Rc::new(move |hide_pill: bool, pins: PinCover| {
            cancel_drag();
            let mut hidden = HiddenSurfaces::default();
            popovers.borrow_mut().retain(|weak| {
                let Some(pop) = weak.upgrade() else {
                    return false;
                };
                if pop.is_visible() {
                    pop.popdown();
                    hidden.any = true;
                }
                true
            });
            if tray.is_open() {
                tray.close();
                hidden.any = true;
            }
            for other in app.windows() {
                if !other.is_visible() {
                    continue;
                }
                if other.has_css_class("reaper-toast-window") {
                    other.close();
                    hidden.any = true;
                } else if other.has_css_class("reaper-pin-window")
                    && pins.sees(surface_monitor_rect(&other))
                {
                    other.set_visible(false);
                    hidden.pins.push(other.downgrade());
                    hidden.any = true;
                }
            }
            if hide_pill && win.is_visible() {
                win.set_visible(false);
                hidden.pill = true;
                hidden.any = true;
            }
            if hidden.any {
                WidgetExt::display(&win).sync();
            }
            hidden
        })
    };

    let record_pending = Rc::new(Cell::new(false));
    let countdown = Rc::new(RefCell::new(None::<glib::WeakRef<ApplicationWindow>>));
    let cancel_countdown: Rc<dyn Fn() -> bool> = {
        let countdown = Rc::clone(&countdown);
        Rc::new(move || {
            if let Some(win) = countdown
                .take()
                .and_then(|weak| weak.upgrade())
                .filter(|win| win.is_visible())
            {
                win.close();
                true
            } else {
                false
            }
        })
    };
    let prepare_executable = {
        let app = app.clone();
        let window = window.clone();
        let state = Rc::clone(&state);
        let shot_pending = Rc::clone(&shot_pending);
        let record_pending = Rc::clone(&record_pending);
        let pos = Rc::clone(&pos);
        let pos_path = pos_path.clone();
        let prefs = Rc::clone(&prefs);
        Rc::new(move |action: Option<IpcCommand>| {
            let Some(path) = replacement_executable() else {
                return true;
            };
            let busy_now = busy()
                || shot_pending.get()
                || record_pending.get()
                || runtime_dir().join("recording.active").exists()
                || app.windows().iter().any(|other| {
                    other != window.upcast_ref::<gtk4::Window>() && other.is_visible()
                });
            if busy_now {
                if matches!(action, Some(IpcCommand::Shot(..))) {
                    return true;
                }
                if action.is_some() {
                    show_shot_status(&app, "Finish the open Reaper task before capturing");
                }
                return false;
            }
            if let Some(monitor) = pill_monitor(&window).or_else(|| LayerShell::monitor(&window)) {
                let mut prefs = prefs.borrow_mut();
                prefs.pill_display = monitor.connector().map(String::from);
                prefs.save();
            }
            save_pill_pos(&pos_path, pos.get(), pill_monitor(&window).as_ref());
            let mut next = Command::new(path);
            next.args([
                "--resume-overlay",
                "--idle-exit",
                &idle_exit_secs.to_string(),
            ]);
            if !window.is_visible() {
                next.arg("--hidden");
            }
            if let Some(ref command) = action {
                next.arg(format!("--resume-action={}", command.line()));
            }
            if let Ok(json) = serde_json::to_string(&*state.borrow()) {
                next.env("REAPER_OVERLAY_RESUME_STATE", json);
            }
            let error = next.exec();
            if action.is_some() {
                eprintln!("reaper-overlay: could not load the updated executable: {error}");
                show_shot_status(&app, "Reaper is updating. Try the capture again.");
            }
            false
        })
    };
    let start_shot: Rc<dyn Fn(ShotRequest)> = {
        let app = app.clone();
        let window = window.clone();
        let cli = Rc::clone(&client);
        let pending = Rc::clone(&shot_pending);
        let st = Rc::clone(&state);
        let user_shown = Rc::clone(&user_shown_while_recording);
        let hide_surfaces = Rc::clone(&hide_transient_surfaces);
        let prepare = Rc::clone(&prepare_executable);
        Rc::new(move |shot: ShotRequest| {
            let options = freeze_shot::take_next_options();
            if shot.interactive() && hypr::session_locked() {
                return;
            }
            if !prepare(Some(IpcCommand::Shot(shot, 0, options.clone()))) {
                return;
            }
            if pending.get() {
                if let Some(selector) = app
                    .windows()
                    .into_iter()
                    .find(|window| window.has_css_class("reaper-freeze-window"))
                {
                    selector.close();
                }
                if pending.get() {
                    return;
                }
            }
            if matches!(shot, ShotRequest::Freeze(_))
                && runtime_dir().join("recording.active").is_file()
            {
                let allowed = recording_overlay_monitor()
                    .and_then(|monitor| monitor.connector())
                    .zip(pointer_gdk_monitor().and_then(|monitor| monitor.connector()))
                    .is_some_and(|(safe, target)| safe == target);
                if !allowed {
                    show_shot_status(
                        &app,
                        "Move to an unrecorded display to select a screenshot.",
                    );
                    return;
                }
            }
            st.borrow_mut().last_visible_at = Instant::now();
            let hidden = hide_surfaces(true, PinCover::All);
            let restore_pill = hidden.pill
                && (st.borrow().recording || runtime_dir().join("recording.active").is_file());
            let window = window.clone();
            let app = app.clone();
            let cli = Rc::clone(&cli);
            let pending = Rc::clone(&pending);
            let user_shown = Rc::clone(&user_shown);
            let run = move || {
                freeze_shot::set_next_options(options);
                shot.start(&app, &cli, &pending);
                let capture_pending = Rc::clone(&pending);
                let capture_app = app.clone();
                let asked = Instant::now();
                glib::timeout_add_local(SAVING_CHECK, move || {
                    if !capture_pending.get() {
                        return glib::ControlFlow::Break;
                    }
                    if asked.elapsed() < SAVING_DELAY || freeze_shot::grabbing() {
                        return glib::ControlFlow::Continue;
                    }
                    if !capture_app.windows().iter().any(|window| {
                        window.has_css_class("reaper-freeze-window")
                            || window.has_css_class("reaper-scroll-window")
                    }) {
                        show_shot_status(&capture_app, "Saving…");
                    }
                    glib::ControlFlow::Break
                });
                restore_pins_after_shot(&pending, hidden.pins);
                if restore_pill {
                    glib::timeout_add_local(Duration::from_millis(100), move || {
                        if pending.get() {
                            return glib::ControlFlow::Continue;
                        }
                        if !runtime_dir().join("recording.active").is_file()
                            || user_shown.get()
                            || (!kuwai_hosts_recording()
                                && LayerShell::monitor(&window)
                                    .zip(recording_overlay_monitor())
                                    .is_some_and(|(window_output, safe)| window_output == safe))
                        {
                            window.set_visible(true);
                        }
                        glib::ControlFlow::Break
                    });
                }
            };
            if hidden.any {
                glib::timeout_add_local_once(CAPTURE_SETTLE, run);
            } else {
                run();
            }
        })
    };
    {
        for btn in [&shot_btn, &compact_shot] {
            let start = Rc::clone(&start_shot);
            btn.connect_clicked(move |_| {
                start(ShotRequest::Freeze(freeze_shot::Mode::Screenshot));
            });
        }
        for parent in [
            shot_btn.upcast_ref::<Widget>(),
            cta_btn.upcast_ref::<Widget>(),
            compact_shot.upcast_ref::<Widget>(),
            compact_cta.upcast_ref::<Widget>(),
        ] {
            let (pop, content) = popover_for(parent);
            let start = Rc::clone(&start_shot);
            let pop_c = pop.clone();
            track_popover(
                &pop,
                Rc::new(move || rebuild_shot_popover(&content, &pop_c, &start)),
            );
            on_secondary_click(parent, move || pop.popup());
        }
    }

    let parked: Rc<RefCell<Option<Parked>>> = Rc::new(RefCell::new(None));
    let record_pins: Rc<RefCell<Vec<glib::WeakRef<gtk4::Window>>>> =
        Rc::new(RefCell::new(Vec::new()));
    let start_record: Rc<dyn Fn(bool)> = {
        let countdown = Rc::clone(&countdown);
        let cancel_countdown = Rc::clone(&cancel_countdown);
        let prepare = Rc::clone(&prepare_executable);
        let pending = Rc::clone(&record_pending);
        let app = app.clone();
        let st_c = Rc::clone(&state);
        let cli_c = Rc::clone(&client);
        let ref_c = Rc::clone(&refresh_ui);
        let win_c = window.clone();
        let pos_c = Rc::clone(&pos);
        let parked_c = Rc::clone(&parked);
        let pins_c = Rc::clone(&record_pins);
        let prefs_c = Rc::clone(&prefs);
        let user_shown_c = Rc::clone(&user_shown_while_recording);
        let hide_surfaces = Rc::clone(&hide_transient_surfaces);
        Rc::new(move |hotkey| {
            if cancel_countdown() {
                return;
            }
            if st_c.borrow().recording
                || st_c.borrow().saving
                || pending.get()
                || runtime_dir().join("recording.active").is_file()
                || app.windows().iter().any(|window| {
                    window.has_css_class("reaper-freeze-window")
                        || window.has_css_class("reaper-scroll-window")
                })
                || !prepare(Some(IpcCommand::ToggleRecord))
            {
                return;
            }
            pending.set(true);
            user_shown_c.set(false);
            let mut snap = {
                let mut state = st_c.borrow_mut();
                state.last_visible_at = Instant::now();
                state.starting = true;
                let snapshot = state.clone();
                state.selected_display = None;
                state.selected_window = None;
                snapshot
            };
            ref_c();
            if snap.source == PillSource::Screen && snap.selected_display.is_none() {
                snap.selected_display = if hotkey || snap.follow_monitor {
                    pointer_hypr_monitor(&hypr::monitors()).map(|monitor| monitor.name.clone())
                } else {
                    pill_monitor(&win_c)
                        .or_else(|| LayerShell::monitor(&win_c))
                        .and_then(|monitor| monitor.connector().map(String::from))
                };
            }
            if snap.source == PillSource::Window && snap.selected_window.is_none() {
                snap.selected_window = hypr::active_window().map(|window| window.address);
                if snap.selected_window.is_none() {
                    show_shot_status(&app, "Couldn’t start recording. Choose a window.");
                    pending.set(false);
                    st_c.borrow_mut().starting = false;
                    ref_c();
                    return;
                }
            }
            let is_region_source = snap.source == PillSource::Region;
            let launch_with_region = {
                let countdown = Rc::clone(&countdown);
                let pending = Rc::clone(&pending);
                let app = app.clone();
                let st_c = Rc::clone(&st_c);
                let cli_c = Rc::clone(&cli_c);
                let ref_c = Rc::clone(&ref_c);
                let win_c = win_c.clone();
                let pos_c = Rc::clone(&pos_c);
                let parked_c = Rc::clone(&parked_c);
                let pins_c = Rc::clone(&pins_c);
                let prefs_c = Rc::clone(&prefs_c);
                let hide_surfaces = Rc::clone(&hide_surfaces);
                move |picked_region: Option<RegionRect>, already_hidden: bool| {
                    let area = match picked_region {
                        Some(r) => Some(park::Rect::new((r.x, r.y, r.width, r.height))),
                        None => capture_area(&snap),
                    };
                    let hidden = if already_hidden {
                        HiddenSurfaces::default()
                    } else {
                        hide_surfaces(false, record_pin_cover(snap.source, area))
                    };
                    pins_c.borrow_mut().extend(hidden.pins);
                    let mut cli = cli_c.borrow().clone();
                    cli.refresh_token();
                    let payload = StartRecordPayload {
                        source: snap.source.as_str().into(),
                        fps: 60,
                        audio: snap.audio_mode(),
                        preset: "sharp".into(),
                        display: snap.selected_display.clone(),
                        window_address: snap.selected_window.clone(),
                        region: picked_region,
                        track_cursor: true,
                        auto_zoom: snap.auto_zoom,
                        webcam_enabled: snap.webcam_enabled,
                        system_audio_device: snap.selected_output.clone(),
                        mic_audio_device: snap.selected_mic.clone(),
                        app_audio: snap.selected_app_audio.clone(),
                        camera_device: snap.selected_camera.clone(),
                        follow_monitor: snap.follow_monitor && snap.source == PillSource::Screen,
                        overlay_managed: true,
                    };
                    let hosted = kuwai_hosts_recording();
                    let plan = if hosted || prefs_c.borrow().hide_during_recording {
                        park::Park::Hide
                    } else {
                        plan_parking(&win_c, area)
                    };
                    let mut hide = plan == park::Park::Hide;
                    let mut saved = apply_parking(&win_c, &pos_c, &plan);
                    if saved.is_none() && plan != park::Park::Stay {
                        hide = true;
                        saved = apply_parking(&win_c, &pos_c, &park::Park::Hide);
                    }
                    if let Some(s) = saved.as_mut() {
                        s.hidden = hide;
                    }
                    let moved = saved.is_some();
                    if moved {
                        *parked_c.borrow_mut() = saved;
                    }
                    let pill_off = hide && win_c.is_visible();
                    if pill_off {
                        win_c.set_visible(false);
                    }
                    WidgetExt::display(&win_c).sync();
                    let (tx, rx) = mpsc::channel::<Result<Option<BridgeStatus>, String>>();
                    let cancelled = tx.clone();
                    let begin = move || {
                        thread::spawn(move || {
                            let _ = tx.send(cli.start_recording(&payload).map(Some));
                        });
                    };
                    if hide && !hosted && gdk_monitors().len() == 1 {
                        *countdown.borrow_mut() = toast::countdown(&app, 3, move |ready| {
                            if ready {
                                glib::timeout_add_local_once(CAPTURE_SETTLE, begin);
                            } else {
                                let _ = cancelled.send(Ok(None));
                            }
                        });
                    } else if hidden.any || moved || pill_off {
                        glib::timeout_add_local_once(CAPTURE_SETTLE, begin);
                    } else {
                        begin();
                    }
                    let st_done = Rc::clone(&st_c);
                    let ref_done = Rc::clone(&ref_c);
                    let win_done = win_c.clone();
                    let pos_done = Rc::clone(&pos_c);
                    let parked_done = Rc::clone(&parked_c);
                    let pins_done = Rc::clone(&pins_c);
                    let app_done = app.clone();
                    let pending = Rc::clone(&pending);
                    glib::timeout_add_local(Duration::from_millis(40), move || {
                        let result = match rx.try_recv() {
                            Ok(result) => result,
                            Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                            Err(mpsc::TryRecvError::Disconnected) => {
                                Err("start worker exited".into())
                            }
                        };
                        pending.set(false);
                        st_done.borrow_mut().starting = false;
                        match result {
                            Ok(Some(status)) => {
                                {
                                    let mut s = st_done.borrow_mut();
                                    s.recording = status.recording;
                                    s.paused = status.paused;
                                    s.elapsed_ms = status.elapsed_ms;
                                    s.status_misses = 0;
                                    s.lost = false;
                                    s.last_visible_at = Instant::now();
                                }
                                if status.recording {
                                    sfx::play(Sound::RecordStart);
                                } else {
                                    if let Some(saved) = parked_done.borrow_mut().take() {
                                        unpark(&win_done, &pos_done, saved);
                                    }
                                    restore_pins(pins_done.take());
                                }
                                win_done.set_visible(!hide || !status.recording);
                            }
                            Ok(None) => {
                                if let Some(saved) = parked_done.borrow_mut().take() {
                                    unpark(&win_done, &pos_done, saved);
                                }
                                restore_pins(pins_done.take());
                            }
                            Err(e) => {
                                eprintln!("reaper-overlay: capture error: {e}");
                                show_recording_problem(&app_done, "start recording", &e);
                                if runtime_dir().join("recording.active").exists() {
                                    win_done.set_visible(false);
                                    ref_done();
                                    return glib::ControlFlow::Break;
                                }
                                if let Some(saved) = parked_done.borrow_mut().take() {
                                    unpark(&win_done, &pos_done, saved);
                                }
                                restore_pins(pins_done.take());
                                win_done.set_visible(true);
                            }
                        }
                        ref_done();
                        glib::ControlFlow::Break
                    });
                }
            };

            if is_region_source {
                let hidden = hide_surfaces(true, PinCover::All);
                pins_c.borrow_mut().extend(hidden.pins);
                let finish = {
                    let win_cancel = win_c.clone();
                    let pins_cancel = Rc::clone(&pins_c);
                    let pending = Rc::clone(&pending);
                    let state = Rc::clone(&st_c);
                    let refresh = Rc::clone(&ref_c);
                    let app = app.clone();
                    move |result: Result<Option<RegionRect>, String>| {
                        if let Ok(Some(rect)) = result {
                            launch_with_region(Some(rect), true);
                            return;
                        }
                        if let Err(error) = result {
                            show_recording_problem(&app, "start region recording", &error);
                        }
                        pending.set(false);
                        state.borrow_mut().starting = false;
                        restore_pins(pins_cancel.take());
                        win_cancel.set_visible(hidden.pill);
                        refresh();
                    }
                };
                let mut bridge = cli_c.borrow().clone();
                let picker_app = app.clone();
                let pick = move || {
                    glib::spawn_future_local(async move {
                        let export = gio::spawn_blocking(move || {
                            bridge.refresh_token();
                            bridge.export_active()
                        })
                        .await
                        .unwrap_or_else(|_| Err("Export check ended".into()));
                        match export {
                            Ok(false) => {}
                            Ok(true) => {
                                finish(Err("Finish the active export before recording".into()));
                                return;
                            }
                            Err(error) => {
                                finish(Err(error));
                                return;
                            }
                        }
                        freeze_shot::pick_record_region(&picker_app, move |picked| match picked {
                            Ok(Some(region)) => {
                                glib::timeout_add_local_once(CAPTURE_SETTLE, move || {
                                    finish(Ok(Some(region)));
                                });
                            }
                            Ok(None) => finish(Ok(None)),
                            Err(error) => {
                                eprintln!(
                                    "reaper-overlay: freeze picker unavailable ({error:#}); using slurp"
                                );
                                glib::spawn_future_local(async move {
                                    let picked =
                                        gio::spawn_blocking(slurp_region).await.unwrap_or(None);
                                    finish(Ok(picked));
                                });
                            }
                        });
                    });
                };
                if hidden.any {
                    glib::timeout_add_local_once(CAPTURE_SETTLE, pick);
                } else {
                    pick();
                }
            } else {
                launch_with_region(None, false);
            }
        })
    };
    for btn in [&cta_btn, &compact_cta] {
        let start = Rc::clone(&start_record);
        btn.connect_clicked(move |_| start(false));
    }

    {
        let state = Rc::clone(&state);
        let client = Rc::clone(&client);
        let refresh = Rc::clone(&refresh_ui);
        let app = app.clone();
        pause_btn.connect_clicked(move |_| {
            if state.borrow().pause_pending {
                return;
            }
            let pause = !state.borrow().paused;
            let action = if !pause {
                "resume recording"
            } else {
                "pause recording"
            };
            state.borrow_mut().pause_pending = true;
            refresh();
            let mut bridge = client.borrow().clone();
            let state = Rc::clone(&state);
            let refresh = Rc::clone(&refresh);
            let app = app.clone();
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(move || {
                    bridge.refresh_token();
                    bridge.set_paused(pause)
                })
                .await
                .unwrap_or_else(|_| Err("Pause request ended".into()));
                state.borrow_mut().pause_pending = false;
                match result {
                    Ok(status) => state.borrow_mut().sync_recording_status(status),
                    Err(error) => show_recording_problem(&app, action, &error),
                }
                refresh();
            });
        });
    }

    let stop_record: Rc<dyn Fn()> = {
        let app = app.clone();
        let st_c = Rc::clone(&state);
        let cli_c = Rc::clone(&client);
        let ref_c = Rc::clone(&refresh_ui);
        let win_c = window.clone();
        let pos_c = Rc::clone(&pos);
        let parked_c = Rc::clone(&parked);
        let pins_c = Rc::clone(&record_pins);
        let user_shown_c = Rc::clone(&user_shown_while_recording);
        Rc::new(move || {
            {
                let mut state = st_c.borrow_mut();
                if state.stop == StopState::Pending || (!state.recording && !state.lost) {
                    return;
                }
                state.stop = StopState::Pending;
            }
            ref_c();
            let mut cli = cli_c.borrow().clone();
            let (tx, rx) = mpsc::channel::<Result<Option<String>, String>>();
            thread::spawn(move || {
                cli.refresh_token();
                let _ = tx.send(cli.stop_recording());
            });
            let st_done = Rc::clone(&st_c);
            let ref_done = Rc::clone(&ref_c);
            let win_done = win_c.clone();
            let pos_done = Rc::clone(&pos_c);
            let parked_done = Rc::clone(&parked_c);
            let pins_done = Rc::clone(&pins_c);
            let user_shown_done = Rc::clone(&user_shown_c);
            let app = app.clone();
            glib::timeout_add_local(Duration::from_millis(40), move || {
                let result = match rx.try_recv() {
                    Ok(res) => res,
                    Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => Err("stop worker exited".into()),
                };
                match result {
                    Ok(project) => {
                        {
                            let mut s = st_done.borrow_mut();
                            s.stop = StopState::Ready;
                            s.recording = false;
                            s.lost = false;
                            s.paused = false;
                            s.elapsed_ms = 0;
                        }
                        user_shown_done.set(false);
                        if let Some(saved) = parked_done.borrow_mut().take() {
                            unpark(&win_done, &pos_done, saved);
                        }
                        restore_pins(pins_done.take());
                        ref_done();
                        sfx::play(Sound::RecordStop);
                        notify_captures_changed();
                        open_studio_project(project.as_deref());
                    }
                    Err(e) => {
                        eprintln!("reaper-overlay: stop failed: {e}");
                        show_recording_problem(&app, "stop recording", &e);
                        let still_recording = {
                            let mut s = st_done.borrow_mut();
                            s.stop = if s.recording {
                                StopState::Failed
                            } else {
                                StopState::Ready
                            };
                            s.recording
                        };
                        if !still_recording {
                            user_shown_done.set(false);
                            if let Some(saved) = parked_done.borrow_mut().take() {
                                unpark(&win_done, &pos_done, saved);
                            }
                            restore_pins(pins_done.take());
                        }
                        if !parked_done
                            .borrow()
                            .as_ref()
                            .is_some_and(|saved| saved.hidden)
                        {
                            win_done.set_visible(true);
                        }
                        ref_done();
                    }
                }
                glib::ControlFlow::Break
            });
        })
    };
    {
        let stop = Rc::clone(&stop_record);
        stop_btn.connect_clicked(move |_| stop());
    }

    if let Some(display) = gdk::Display::default() {
        let win = window.downgrade();
        let pos = Rc::clone(&pos);
        let stop = Rc::clone(&stop_record);
        let client = Rc::clone(&client);
        let state = Rc::clone(&state);
        let parked = Rc::clone(&parked);
        let path = pos_path.clone();
        display
            .monitors()
            .connect_items_changed(move |_, _, removed, _| {
                if removed == 0 {
                    return;
                }
                if let Ok(marker) = fs::read_to_string(runtime_dir().join("recording.active")) {
                    if let Some(win) = win.upgrade().filter(WidgetExt::is_visible) {
                        let bound =
                            LayerShell::monitor(&win).and_then(|monitor| monitor.connector());
                        let bound_was_removed =
                            bound.is_none_or(|connector| monitor_named(&connector).is_none());
                        if bound_was_removed {
                            let mut parked = parked.borrow_mut();
                            if parked.is_none() {
                                *parked = apply_parking(&win, &pos, &park::Park::Hide);
                            }
                            if let Some(saved) = parked.as_mut() {
                                saved.hidden = true;
                            }
                            win.set_visible(false);
                        }
                    }
                    if let Some(connector) =
                        marker.split('\t').nth(6).filter(|name| !name.is_empty())
                    {
                        if monitor_named(connector).is_none() {
                            if state.borrow().recording {
                                stop();
                            } else {
                                let mut bridge = client.borrow().clone();
                                thread::spawn(move || {
                                    bridge.refresh_token();
                                    let _ = bridge.stop_recording();
                                });
                            }
                        }
                    }
                    return;
                }
                if let Some(win) = win.upgrade() {
                    if let Some(current) = LayerShell::monitor(&win).filter(gdk::Monitor::is_valid)
                    {
                        if gdk_monitors().contains(&current) {
                            return;
                        }
                    }
                    if let Some(monitor) =
                        pointer_gdk_monitor().or_else(|| gdk_monitors().into_iter().next())
                    {
                        pos.set(load_pill_pos(&path, Some(&monitor)));
                        move_pill_to_monitor(&win, &pos, &monitor);
                    }
                }
            });
    }

    let key_ctrl = EventControllerKey::new();
    {
        let win_c = window.clone();
        let st_c = Rc::clone(&state);
        key_ctrl.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape && !st_c.borrow().recording {
                win_c.set_visible(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }
    window.add_controller(key_ctrl);

    let bridge_hidden_pins: Rc<RefCell<Vec<glib::WeakRef<gtk4::Window>>>> =
        Rc::new(RefCell::new(Vec::new()));
    let bridge_hidden_pill: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let poll_wake: WakeSlot = Rc::new(RefCell::new(None));
    let wake_poll = {
        let slot = Rc::clone(&poll_wake);
        move || {
            let wake = slot.borrow().clone();
            if let Some(wake) = wake {
                wake();
            }
        }
    };
    let run_command: Rc<dyn Fn(IpcCommand) -> Duration> = {
        let wake_poll = wake_poll.clone();
        let win = window.clone();
        let pos = Rc::clone(&pos);
        let state = Rc::clone(&state);
        let client = Rc::clone(&client);
        let refresh = Rc::clone(&refresh_ui);
        let app = app.clone();
        let tray = Rc::clone(&tray);
        let start_shot = Rc::clone(&start_shot);
        let countdown = Rc::clone(&countdown);
        let cancel_countdown = Rc::clone(&cancel_countdown);
        let stop_record = Rc::clone(&stop_record);
        let start_record = Rc::clone(&start_record);
        let record_pending = Rc::clone(&record_pending);
        let hide_surfaces = Rc::clone(&hide_transient_surfaces);
        let bridge_pins = Rc::clone(&bridge_hidden_pins);
        let bridge_pill = Rc::clone(&bridge_hidden_pill);
        let user_shown = Rc::clone(&user_shown_while_recording);
        let prepare = Rc::clone(&prepare_executable);
        let path = pos_path.clone();
        let prefs = Rc::clone(&prefs);
        Rc::new(move |command: IpcCommand| {
            wake_poll();
            state.borrow_mut().last_visible_at = Instant::now();
            let capture_hides_pill = bridge_pill.get() || record_pending.get();
            if capture_hides_pill && matches!(command, IpcCommand::Show | IpcCommand::Toggle) {
                return Duration::ZERO;
            }
            match command {
                IpcCommand::HideForCapture => {
                    let hidden = hide_surfaces(true, PinCover::All);
                    if hidden.pill {
                        bridge_pill.set(true);
                    }
                    bridge_pins.borrow_mut().extend(hidden.pins);
                    return capture_settle(hidden.any);
                }
                IpcCommand::RestoreAfterCapture => {
                    restore_pins(bridge_pins.take());
                    if bridge_pill.replace(false) {
                        win.set_visible(true);
                    }
                }
                IpcCommand::Shot(shot, 0, options) => {
                    if !cancel_countdown() {
                        freeze_shot::set_next_options(options);
                        start_shot(shot);
                    }
                }
                IpcCommand::Shot(shot, secs, options) => {
                    if cancel_countdown()
                        || recording_overlay_monitor().is_none()
                        || (shot.interactive() && hypr::session_locked())
                    {
                        return Duration::ZERO;
                    }
                    let start = Rc::clone(&start_shot);
                    *countdown.borrow_mut() = toast::countdown(&app, secs, move |ready| {
                        if ready {
                            freeze_shot::set_next_options(options);
                            start(shot);
                        }
                    });
                }
                IpcCommand::Stop | IpcCommand::ToggleRecord => {
                    if record_pending.get()
                        && (cancel_countdown() || command == IpcCommand::ToggleRecord)
                    {
                        return Duration::ZERO;
                    }
                    if state.borrow().stop != StopState::Pending {
                        let mut cli = client.borrow_mut();
                        cli.refresh_token();
                        if let Ok(status) = cli.status() {
                            state.borrow_mut().sync_recording_status(status);
                        }
                    }
                    if command == IpcCommand::ToggleRecord && !state.borrow().recording {
                        start_record(true);
                    } else {
                        stop_record();
                    }
                }
                IpcCommand::Ping => {}
                IpcCommand::RecordRegion => {
                    if record_pending.get() || state.borrow().recording {
                        return Duration::ZERO;
                    }
                    if !prepare(Some(IpcCommand::RecordRegion)) {
                        return Duration::ZERO;
                    }
                    let chosen =
                        std::mem::replace(&mut state.borrow_mut().source, PillSource::Region);
                    start_record(true);
                    state.borrow_mut().source = chosen;
                    refresh();
                }
                IpcCommand::Pins => {
                    if recording_overlay_monitor().is_some() {
                        tray.toggle();
                    }
                }
                IpcCommand::LastShot => open_last_shot(&app),
                IpcCommand::AnnotateFile(path) => {
                    quick_annotate::open(
                        &app,
                        &client,
                        Source {
                            path,
                            ..Source::default()
                        },
                    );
                }
                IpcCommand::Show => {
                    if state.borrow().recording {
                        user_shown.set(true);
                        if !win.is_visible() {
                            if let Some(safe) = recording_overlay_monitor() {
                                move_pill_to_monitor(&win, &pos, &safe);
                            }
                        }
                    } else if let Some(target) = pointer_gdk_monitor() {
                        if LayerShell::monitor(&win).as_ref() != Some(&target) {
                            pos.set(load_pill_pos(&path, Some(&target)));
                            move_pill_to_monitor(&win, &pos, &target);
                            let mut prefs = prefs.borrow_mut();
                            prefs.pill_display = target.connector().map(String::from);
                            prefs.save();
                        }
                    }
                    win.set_visible(true);
                    refresh();
                    notify_captures_changed();
                }
                IpcCommand::Hide => {
                    user_shown.set(false);
                    win.set_visible(false);
                }
                IpcCommand::Toggle => {
                    let recording = state.borrow().recording;
                    let target = (!recording).then(pointer_gdk_monitor).flatten();
                    let on_other = target.as_ref().is_some_and(|t| {
                        LayerShell::monitor(&win)
                            .or_else(|| pill_monitor(&win))
                            .and_then(|m| m.connector())
                            != t.connector()
                    });
                    if !win.is_visible() || on_other {
                        if recording {
                            user_shown.set(true);
                            if !win.is_visible() {
                                if let Some(safe) = recording_overlay_monitor() {
                                    move_pill_to_monitor(&win, &pos, &safe);
                                }
                            }
                        } else if let Some(target) = target {
                            if on_other {
                                pos.set(load_pill_pos(&path, Some(&target)));
                                move_pill_to_monitor(&win, &pos, &target);
                                let mut prefs = prefs.borrow_mut();
                                prefs.pill_display = target.connector().map(String::from);
                                prefs.save();
                            }
                        }
                        if !win.is_visible() {
                            win.set_visible(true);
                        }
                    } else {
                        user_shown.set(false);
                        win.set_visible(false);
                    }
                    refresh();
                    notify_captures_changed();
                }
                IpcCommand::UpdateExecutable => {
                    prepare(None);
                }
                IpcCommand::Quit => {
                    if !busy()
                        && !record_pending.get()
                        && !runtime_dir().join("recording.active").is_file()
                        && !app.windows().iter().any(|window| {
                            window.has_css_class("reaper-freeze-window")
                                || window.has_css_class("reaper-scroll-window")
                        })
                    {
                        app.quit();
                    }
                }
            }
            Duration::ZERO
        })
    };

    let socket = gio::SocketService::new();
    let sock_path = overlay_socket_path();
    if let Some(dir) = sock_path.parent() {
        if let Err(error) = overlay_socket::harden_dir(dir) {
            eprintln!("reaper-overlay: {error}");
        }
    }
    let _ = fs::remove_file(&sock_path);
    match socket.add_address(
        &gio::UnixSocketAddress::new(&sock_path),
        gio::SocketType::Stream,
        gio::SocketProtocol::Default,
        gio::SocketListener::NONE,
    ) {
        Ok(_) => {
            let run = Rc::clone(&run_command);
            socket.connect_incoming(move |_, connection, _| {
                let connection = connection.clone();
                let run = Rc::clone(&run);
                glib::spawn_future_local(async move {
                    connection.socket().set_timeout(2);
                    let input = gio::DataInputStream::new(&connection.input_stream());
                    let Ok(Some(line)) = input.read_line_utf8_future(glib::Priority::DEFAULT).await
                    else {
                        return;
                    };
                    let command = IpcCommand::parse(line.trim());
                    let answer_after_run = command == Some(IpcCommand::HideForCapture);
                    if let Some(command) = command.as_ref().filter(|_| answer_after_run).cloned() {
                        let settle = run(command);
                        if !settle.is_zero() {
                            glib::timeout_future(settle).await;
                        }
                    }
                    let response = if command.is_some() {
                        b"ok\n".as_slice()
                    } else {
                        b"unknown command\n".as_slice()
                    };
                    let _ = connection
                        .output_stream()
                        .write_all_future(response, glib::Priority::DEFAULT)
                        .await;
                    if let Some(command) = command.filter(|_| !answer_after_run) {
                        run(command);
                    }
                });
                true
            });
            let _ = fs::set_permissions(
                &sock_path,
                std::os::unix::fs::PermissionsExt::from_mode(0o600),
            );
            app.connect_shutdown(move |_| {
                socket.stop();
                let _ = fs::remove_file(&sock_path);
                UI.with(|cell| cell.borrow_mut().take());
            });
        }
        Err(error) => eprintln!("reaper-overlay: socket error: {error}"),
    }

    {
        let st_c = Rc::clone(&state);
        let cli_c = Rc::clone(&client);
        let ref_c = Rc::clone(&refresh_ui);
        let app_c = app.clone();
        let prefs_c = Rc::clone(&prefs);
        let pending = Rc::clone(&shot_pending);
        let inflight = Rc::new(Cell::new(false));
        let win_c = window.clone();
        let pos_c = Rc::clone(&pos);
        let parked_c = Rc::clone(&parked);
        let pins_c = Rc::clone(&record_pins);
        let bridge_hidden = Rc::clone(&bridge_hidden_pill);
        let user_shown_c = Rc::clone(&user_shown_while_recording);
        let tick = Cell::new(0u32);
        let path = pos_path.clone();
        let dragged_content = glass_overlay.downgrade();
        let last_viewport = RefCell::new(None::<(glib::GString, PillViewport)>);
        let last_notice = Rc::new(RefCell::new(None));
        let prepare = Rc::clone(&prepare_executable);
        let source: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let source_c = Rc::clone(&source);
        let sleep_slot = Rc::clone(&poll_wake);
        let body: Rc<dyn Fn() -> glib::ControlFlow> = Rc::new(move || {
            let (is_rec, lost, stop, last_vis) = {
                let s = st_c.borrow();
                (
                    s.recording || s.saving || runtime_dir().join("recording.active").exists(),
                    s.lost,
                    s.stop,
                    s.last_visible_at,
                )
            };
            if stop == StopState::Pending {
                return glib::ControlFlow::Continue;
            }
            tick.set(tick.get().wrapping_add(1));
            if !is_rec && !lost && tick.get().is_multiple_of(4) {
                prepare(None);
            }
            if !is_rec
                && !st_c.borrow().starting
                && win_c.is_visible()
                && parked_c.borrow().is_none()
                && dragged_content
                    .upgrade()
                    .is_some_and(|content| content.opacity() == 1.0)
            {
                if let Some((monitor, connector, viewport)) = LayerShell::monitor(&win_c)
                    .or_else(|| pill_monitor(&win_c))
                    .and_then(|monitor| {
                        Some((
                            monitor.clone(),
                            monitor.connector()?,
                            pill_viewport(&monitor)?,
                        ))
                    })
                {
                    let previous = last_viewport.replace(Some((connector.clone(), viewport)));
                    if let Some((_, prior)) = previous.filter(|(name, _)| *name == connector) {
                        if prior != viewport {
                            let saved = if prior.rect != viewport.rect {
                                load_pill_pos(&path, Some(&monitor))
                            } else {
                                pos_c.get()
                            };
                            let clamped =
                                saved.map(|point| viewport.clamp(point, pill_extent(&win_c)));
                            pos_c.set(clamped);
                            place_pill(&win_c, clamped);
                        }
                    }
                }
            }
            let plan = poll_tick(is_rec, lost, tick.get());
            if plan == PollTick::Ask {
                if !inflight.replace(true) {
                    let bridge = {
                        let mut cli = cli_c.borrow_mut();
                        cli.refresh_token();
                        cli.clone()
                    };
                    let st = Rc::clone(&st_c);
                    let refresh = Rc::clone(&ref_c);
                    let inflight = Rc::clone(&inflight);
                    let win = win_c.clone();
                    let pos = Rc::clone(&pos_c);
                    let parked = Rc::clone(&parked_c);
                    let pins = Rc::clone(&pins_c);
                    let prefs = Rc::clone(&prefs_c);
                    let pending = Rc::clone(&pending);
                    let last_notice = Rc::clone(&last_notice);
                    let bridge_hidden = Rc::clone(&bridge_hidden);
                    let user_shown = Rc::clone(&user_shown_c);
                    let app = app_c.clone();
                    glib::spawn_future_local(async move {
                        let result = gio::spawn_blocking(move || bridge.status())
                            .await
                            .unwrap_or_else(|_| Err("status worker stopped".into()));
                        inflight.set(false);
                        let notice = result
                            .as_ref()
                            .ok()
                            .and_then(|status| {
                                let mut last = last_notice.borrow_mut();
                                let changed = *last != status.notice;
                                *last = status.notice.clone();
                                changed.then_some(status.notice.as_deref()).flatten()
                            })
                            .and_then(|notice| match notice {
                                "disk_space" => {
                                    Some("Recording stopped because disk space ran low.")
                                }
                                "sleep" => Some("Recording paused before sleep."),
                                "recorder_exited" => Some("The recording ended unexpectedly."),
                                "save_failed" => Some("Couldn’t save the recording."),
                                _ => None,
                            });
                        {
                            let mut s = st.borrow_mut();
                            s.poll_result(result);
                            s.last_visible_at = Instant::now();
                        }
                        if st.borrow().stop_confirmed() {
                            user_shown.set(false);
                            if let Some(saved) = parked.borrow_mut().take() {
                                unpark(&win, &pos, saved);
                            }
                            restore_pins(pins.take());
                        } else if st.borrow().recording
                            && !pending.get()
                            && !user_shown.get()
                            && !prefs.borrow().hide_during_recording
                        {
                            update_host_controls(&win, &pos, &parked, bridge_hidden.get());
                        }
                        if let Some(message) = notice {
                            show_shot_status(&app, message);
                        }
                        refresh();
                    });
                }
            } else if plan == PollTick::Idle
                && idle_exit_secs > 0
                && last_vis.elapsed() >= Duration::from_secs(idle_exit_secs)
                && !pending.get()
                && !busy()
                && app_c.windows().iter().all(|win| !win.is_visible())
            {
                source_c.borrow_mut().take();
                app_c.quit();
                return glib::ControlFlow::Break;
            } else if plan == PollTick::Idle
                && should_sleep(
                    win_c.is_visible(),
                    parked_c.borrow().is_some(),
                    st_c.borrow().starting,
                    last_vis.elapsed(),
                )
            {
                source_c.borrow_mut().take();
                if let Some(wait) = idle_recheck(idle_exit_secs, last_vis.elapsed()) {
                    let slot = Rc::clone(&sleep_slot);
                    glib::timeout_add_local_once(wait, move || {
                        let wake = slot.borrow().clone();
                        if let Some(wake) = wake {
                            wake();
                        }
                    });
                }
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
        let wake: Rc<dyn Fn()> = Rc::new(move || {
            if source.borrow().is_some() {
                return;
            }
            let body = Rc::clone(&body);
            *source.borrow_mut() = Some(glib::timeout_add_local(POLL_EVERY, move || body()));
        });
        *poll_wake.borrow_mut() = Some(Rc::clone(&wake));
        wake();
    }
    {
        let wake = wake_poll.clone();
        window.connect_visible_notify(move |win| {
            if win.is_visible() {
                wake();
            }
        });
        let runtime = gio::File::for_path(runtime_dir());
        if let Ok(monitor) =
            runtime.monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
        {
            let wake = wake_poll.clone();
            monitor.connect_changed(move |_, file, _, _| {
                if file
                    .basename()
                    .is_some_and(|name| name == Path::new("recording.active"))
                {
                    wake();
                }
            });
            app.connect_shutdown(move |_| {
                monitor.cancel();
            });
        }
    }

    refresh_ui();
    notify_captures_changed();
    let recording_file = || runtime_dir().join("recording.active").is_file();
    let ran_command = initial.is_some();
    if let Some(command) = initial {
        run_command(command);
    }
    if !ran_command && start_visible && !recording_file() {
        window.present();
    }
    let mut bridge = client.borrow().clone();
    let state = Rc::clone(&state);
    let window = window.clone();
    glib::spawn_future_local(async move {
        let status = gio::spawn_blocking(move || {
            bridge.refresh_token();
            bridge.status()
        })
        .await;
        let Ok(Ok(status)) = status else {
            return;
        };
        let recording = status.recording;
        state.borrow_mut().sync_recording_status(status);
        refresh_ui();
        if recording && !window.is_visible() && !recording_file() {
            window.present();
        }
    });
}

fn main() {
    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "--check") {
        let cli = BridgeClient::from_env();
        let caps = cli.capabilities();
        let info = serde_json::json!({
            "ok": true,
            "binary": "reaper-overlay",
            "version": env!("CARGO_PKG_VERSION"),
            "layer_shell_supported": true,
            "bridge_connected": caps.bridge_connected,
            "monitors": caps.monitors,
        });
        if let Ok(s) = serde_json::to_string_pretty(&info) {
            println!("{s}");
        }
        return;
    }

    if let Some(request) = ocr::file_request(&args) {
        std::process::exit(match request {
            Ok(request) => ocr::run_file(&request),
            Err(error) => {
                eprintln!("reaper-overlay: {error}");
                2
            }
        });
    }
    if args.iter().any(|a| a == "--ping") {
        std::process::exit(i32::from(send_ipc_command("ping").is_err()));
    }
    if args.iter().any(|a| a == "--hide") {
        let _ = send_ipc_command("hide");
        return;
    }
    if args.iter().any(|a| a == "--quit") {
        let _ = send_ipc_command("quit");
        return;
    }
    if args.iter().any(|a| a == "--toggle") && send_ipc_command("toggle").is_ok() {
        return;
    }
    if args.iter().any(|a| a == "--show") && send_ipc_command("show").is_ok() {
        return;
    }

    let resuming = args.iter().any(|arg| arg == "--resume-overlay");
    let warm = args.iter().any(|arg| arg == "--warm");
    let action = if resuming {
        args.iter()
            .find_map(|arg| IpcCommand::parse(arg.strip_prefix("--resume-action=")?))
    } else {
        let options = match shot_options_arg(&args) {
            Ok(options) => options,
            Err(error) => {
                eprintln!("reaper-overlay: {error}");
                std::process::exit(2);
            }
        };
        args_command(&args).map(|command| match command {
            IpcCommand::Shot(shot, secs, _) => IpcCommand::Shot(shot, secs, options),
            other => other,
        })
    };
    if warm && action.is_none() && send_ipc_command("ping").is_ok() {
        return;
    }
    if let Some(command) = action.as_ref().filter(|_| !resuming) {
        if send_ipc_command(&command.line()).is_ok() {
            return;
        }
        if matches!(command, IpcCommand::Stop) {
            let mut cli = BridgeClient::from_env();
            cli.refresh_token();
            match cli.stop_recording() {
                Ok(project) => {
                    sfx::play(Sound::RecordStop);
                    open_studio_project(project.as_deref());
                }
                Err(e) => eprintln!("reaper-overlay: stop failed: {e}"),
            }
            return;
        }
    }

    let _instance_lock = match acquire_overlay_lock() {
        Ok(file) => file,
        Err(error) => {
            let line = match &action {
                Some(command) if !resuming => Some(command.line()),
                None if warm => Some("ping".to_owned()),
                _ => None,
            };
            if let Some(line) = line {
                match overlay_socket::send_when_listening(
                    &overlay_socket::socket_path(),
                    &overlay_socket::lock_path(),
                    &line,
                    overlay_socket::STARTING_WAIT,
                ) {
                    Ok(()) => return,
                    Err(sent) => eprintln!("reaper-overlay: {sent}"),
                }
            }
            eprintln!("reaper-overlay: couldn't lock overlay instance: {error}");
            return;
        }
    };

    fonts::ensure_bundled_fonts();
    let idle_exit_secs = if warm && !has_idle_exit_arg(&args) {
        0
    } else {
        idle_exit_arg(&args)
    };
    let start_visible = !args.iter().any(|a| a == "--hidden" || a == "--warm");
    let initial = RefCell::new(action);

    let app = Application::builder()
        .application_id("io.github.kitsunekode.Reaper.Overlay")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_activate(move |app| {
        if app.windows().is_empty() {
            build_ui(
                app,
                start_visible,
                idle_exit_secs,
                initial.borrow_mut().take(),
            );
        }
    });
    let empty: [&str; 0] = [];
    app.run_with_args(&empty);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn ipc_parses_every_command_and_rejects_unknown() {
        for cmd in ["show", "hide", "toggle", "quit", "pins", "last-shot"] {
            assert!(IpcCommand::parse(cmd).is_some(), "{cmd}");
        }
        assert!(matches!(IpcCommand::parse("pins"), Some(IpcCommand::Pins)));
        assert!(matches!(
            IpcCommand::parse("last-shot"),
            Some(IpcCommand::LastShot)
        ));
        assert_eq!(
            IpcCommand::parse("annotate-file /tmp/my shot.png"),
            Some(IpcCommand::AnnotateFile(PathBuf::from("/tmp/my shot.png")))
        );
        assert_eq!(IpcCommand::parse("annotate-file "), None);
        assert_eq!(
            args_command(&[
                "reaper-overlay".into(),
                "--annotate-file".into(),
                "/tmp/a.png".into()
            ]),
            Some(IpcCommand::AnnotateFile(PathBuf::from("/tmp/a.png")))
        );
        assert!(matches!(
            IpcCommand::parse("annotate-shot"),
            Some(IpcCommand::Shot(
                ShotRequest::Freeze(freeze_shot::Mode::Annotate),
                0,
                _
            ))
        ));
        assert!(matches!(
            IpcCommand::parse("ocr-shot"),
            Some(IpcCommand::Shot(
                ShotRequest::Freeze(freeze_shot::Mode::Ocr),
                0,
                _
            ))
        ));
        assert!(matches!(
            IpcCommand::parse("window-shot"),
            Some(IpcCommand::Shot(ShotRequest::Direct("window"), 0, _))
        ));
        assert!(IpcCommand::parse("rm -rf").is_none());
        assert!(IpcCommand::parse("").is_none());
        assert!(IpcCommand::parse("Pins").is_none());
    }

    #[test]
    fn ipc_parses_the_bridge_capture_handshake() {
        assert_eq!(
            IpcCommand::parse("hide-for-capture"),
            Some(IpcCommand::HideForCapture)
        );
        assert_eq!(
            IpcCommand::parse("restore-after-capture"),
            Some(IpcCommand::RestoreAfterCapture)
        );
        for cmd in [IpcCommand::HideForCapture, IpcCommand::RestoreAfterCapture] {
            assert_eq!(IpcCommand::parse(&cmd.line()), Some(cmd));
        }
        for bad in [
            "hide-for-capture now",
            "Hide-For-Capture",
            "restore-after-capture 1",
            "hide-for",
        ] {
            assert_eq!(IpcCommand::parse(bad), None, "{bad}");
        }
        assert_eq!(capture_settle(true), CAPTURE_SETTLE);
        assert_eq!(capture_settle(false), Duration::ZERO, "nothing to wait for");
    }

    #[test]
    fn shot_options_ride_the_ipc_line_and_survive_a_resume() {
        let options = freeze_shot::ShotOptions {
            lang: Some("deu+eng".into()),
            ocr_json: true,
        };
        let ocr = IpcCommand::Shot(
            ShotRequest::Freeze(freeze_shot::Mode::Ocr),
            0,
            options.clone(),
        );
        assert_eq!(ocr.line(), "ocr-shot lang=deu+eng ocr-json");
        assert_eq!(IpcCommand::parse(&ocr.line()), Some(ocr));
        let delayed = IpcCommand::Shot(ShotRequest::Direct("screen"), 3, options);
        assert_eq!(delayed.line(), "delay 3 monitor-shot lang=deu+eng ocr-json");
        assert_eq!(IpcCommand::parse(&delayed.line()), Some(delayed));
        for bad in [
            "ocr-shot lang=eng;id",
            "ocr-shot lang=",
            "ocr-shot  ocr-json",
            "ocr-shot --psm",
            "ocr-shot lang=eng lang=deu",
            "delay 3 ocr-shot lang=../x",
            "pins ocr-json",
            "ping now",
        ] {
            assert_eq!(IpcCommand::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn ping_and_region_recording_are_commands_of_their_own() {
        assert_eq!(IpcCommand::parse("ping"), Some(IpcCommand::Ping));
        assert_eq!(
            IpcCommand::parse("record-region"),
            Some(IpcCommand::RecordRegion)
        );
        for command in [IpcCommand::Ping, IpcCommand::RecordRegion] {
            assert_eq!(IpcCommand::parse(&command.line()), Some(command));
        }
        assert_eq!(flag_command("--record-region"), Some("record-region"));
        assert_eq!(
            args_command(&args(&["x", "--record-region"])),
            Some(IpcCommand::RecordRegion)
        );
    }

    #[test]
    fn the_command_line_language_is_checked_before_anything_starts() {
        let options = shot_options_arg(&args(&["x", "--ocr-shot", "-l", "jpn", "--ocr-json"]));
        assert_eq!(
            options.ok(),
            Some(freeze_shot::ShotOptions {
                lang: Some("jpn".into()),
                ocr_json: true,
            })
        );
        assert_eq!(
            shot_options_arg(&args(&["x", "--freeze-shot"])).ok(),
            Some(freeze_shot::ShotOptions::default())
        );
        assert!(shot_options_arg(&args(&["x", "--ocr-shot", "-l", "eng;id"])).is_err());
    }

    #[test]
    fn a_warm_overlay_stays_unless_told_when_to_leave() {
        assert!(!has_idle_exit_arg(&args(&["x", "--warm"])));
        assert!(has_idle_exit_arg(&args(&[
            "x",
            "--warm",
            "--idle-exit",
            "600"
        ])));
        assert!(has_idle_exit_arg(&args(&["x", "--idle-exit-secs=60"])));
    }

    #[test]
    fn a_region_recording_hides_pins_on_every_monitor() {
        let left = park::Rect::new((0, 0, 2560, 1440));
        let right = park::Rect::new((2560, 0, 1920, 1080));
        let cover = record_pin_cover(PillSource::Region, Some(left));
        assert_eq!(cover, PinCover::All, "slurp may pick any monitor");
        assert!(cover.sees(Some(right)));
        assert_eq!(
            record_pin_cover(PillSource::Screen, Some(left)),
            PinCover::Area(left)
        );
        assert_eq!(
            record_pin_cover(PillSource::Window, Some(left)),
            PinCover::Area(left)
        );
        assert_eq!(record_pin_cover(PillSource::Screen, None), PinCover::All);
    }

    #[test]
    fn input_region_bands_stay_in_bounds_and_reject_unlaid_out_sizes() {
        assert_eq!(effective_input_bands(0.0, 0.0), None);
        assert_eq!(effective_input_bands(12.0, 12.0), None);
        let bands = effective_input_bands(463.0, 44.0).unwrap_or_default();
        assert!(!bands.is_empty());
        for (x, y, w, h) in &bands {
            assert!(*x >= 0 && *y >= 0 && *w > 0 && *h > 0);
            assert!(*x + *w <= 463 && *y + *h <= 44);
        }
        assert!(bands
            .iter()
            .any(|&(x, y, w, h)| x <= 230 && x + w >= 231 && y <= 22 && y + h >= 23));
    }

    #[test]
    fn an_idle_hidden_overlay_sleeps_until_its_exit_is_due() {
        let long = Duration::from_secs(10);
        assert!(should_sleep(false, false, false, long));
        assert!(
            !should_sleep(true, false, false, long),
            "a visible pill tracks its monitor"
        );
        assert!(
            !should_sleep(false, true, false, long),
            "a parked pill waits for the stop"
        );
        assert!(
            !should_sleep(false, false, true, long),
            "a recording is starting"
        );
        assert!(
            !should_sleep(false, false, false, Duration::from_secs(1)),
            "stays awake right after a command"
        );
        assert_eq!(
            idle_recheck(120, Duration::from_secs(3)),
            Some(Duration::from_secs(117)),
            "one wakeup at the exit deadline instead of 234 polls"
        );
        assert_eq!(
            idle_recheck(120, Duration::from_secs(300)),
            Some(IDLE_RECHECK)
        );
        assert_eq!(
            idle_recheck(0, Duration::from_secs(3)),
            None,
            "never exits: no timer at all"
        );
    }

    #[test]
    fn only_monitor_and_all_shots_run_while_locked() {
        use freeze_shot::Mode;
        for mode in [
            Mode::Screenshot,
            Mode::Ocr,
            Mode::Annotate,
            Mode::Quick,
            Mode::Scroll,
        ] {
            assert!(ShotRequest::Freeze(mode).interactive());
        }
        assert!(ShotRequest::Direct("window").interactive());
        assert!(!ShotRequest::Direct("screen").interactive());
        assert!(!ShotRequest::All.interactive());
    }

    #[test]
    fn kuwai_hosts_only_while_the_process_that_wrote_host_ui_lives() {
        let stat = "123 (quickshell) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 129215081 20";
        assert!(host_alive("started 129215081\ncontrols 0".lines(), stat));
        assert!(!host_alive("started 1".lines(), stat), "a reused pid");
        let zombie = "123 (quickshell) Z 1 2 3";
        assert!(!host_alive("".lines(), zombie));
    }

    #[test]
    fn cli_flags_map_to_ipc_commands() {
        assert_eq!(flag_command("--pins-tray"), Some("pins"));
        assert_eq!(flag_command("--last-shot"), Some("last-shot"));
        assert_eq!(flag_command("--annotate-shot"), Some("annotate-shot"));
        assert_eq!(flag_command("--freeze-shot"), Some("freeze-shot"));
        assert_eq!(flag_command("--toggle"), None);
        for flag in [
            "--pins-tray",
            "--last-shot",
            "--freeze-shot",
            "--ocr-shot",
            "--annotate-shot",
            "--window-shot",
            "--monitor-shot",
        ] {
            let cmd = flag_command(flag);
            assert!(cmd.and_then(IpcCommand::parse).is_some(), "{flag}");
        }
    }

    #[test]
    fn idle_exit_accepts_both_spellings() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(idle_exit_arg(&args(&["x"])), 120);
        assert_eq!(idle_exit_arg(&args(&["x", "--idle-exit", "30"])), 30);
        assert_eq!(idle_exit_arg(&args(&["x", "--idle-exit-secs", "45"])), 45);
        assert_eq!(idle_exit_arg(&args(&["x", "--idle-exit-secs=0"])), 0);
    }

    #[test]
    fn grip_ear_sits_inside_the_pill_input_region() {
        for (w, h) in [(420.0, 44.0), (150.0, 44.0), (96.0, 44.0)] {
            let bands = pill_input_bands(w, h);
            let inside = |x: f64, y: f64| {
                bands.iter().any(|&(bx, by, bw, bh)| {
                    x >= f64::from(bx)
                        && x < f64::from(bx + bw)
                        && y >= f64::from(by)
                        && y < f64::from(by + bh)
                })
            };
            let (cx, cy) = (EAR_WIDTH / 2.0, h / 2.0);
            assert!(
                inside(cx, cy),
                "grip centre ({cx:.1},{cy:.1}) clicks through at {w}x{h}"
            );
        }
    }

    #[test]
    fn pill_position_clamps_inside_the_monitor_and_round_trips() -> std::io::Result<()> {
        let size = (430, 44);
        let mon = PillViewport {
            rect: gdk::Rectangle::new(0, 0, 1920, 1080),
            reserved: [0; 4],
        };
        assert_eq!(
            mon.clamp(
                PillPos {
                    left: -40,
                    bottom: 5000
                },
                size
            ),
            PillPos {
                left: 0,
                bottom: 1036
            }
        );
        assert_eq!(
            mon.clamp(
                PillPos {
                    left: 1800,
                    bottom: -3
                },
                size
            ),
            PillPos {
                left: 1490,
                bottom: 0
            }
        );
        assert_eq!(
            PillViewport {
                rect: gdk::Rectangle::new(0, 0, 300, 30),
                reserved: [0; 4]
            }
            .clamp(
                PillPos {
                    left: 10,
                    bottom: 10
                },
                size
            ),
            PillPos { left: 0, bottom: 0 }
        );

        let dir = std::env::temp_dir().join(format!("reaper-pos-{}", std::process::id()));
        let path = dir.join("pill-pos.json");
        assert_eq!(load_pill_pos(&path, None), None);
        let p = PillPos {
            left: 120,
            bottom: 64,
        };
        save_pill_pos(&path, Some(p), None);
        assert_eq!(load_pill_pos(&path, None), Some(p));
        save_pill_pos(&path, None, None);
        assert_eq!(load_pill_pos(&path, None), None);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn sources_round_trip_through_prefs() {
        for s in PillSource::ALL {
            assert_eq!(PillSource::parse(s.as_str()), Some(s));
            assert_eq!(PillSource::ALL[s.index()], s);
        }
        assert_eq!(PillSource::parse("nope"), None);
    }

    #[test]
    fn slide_easing_starts_at_zero_and_settles_at_one() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert_eq!(ease_out(3.0), 1.0);
        assert!(ease_out(0.25) > 0.6, "ease-out front-loads the motion");
    }

    #[test]
    fn audio_mode_follows_toggles() {
        let mut s = PillState::default();
        assert_eq!(s.audio_mode(), "both");
        s.mic_enabled = false;
        assert_eq!(s.audio_mode(), "system");
        s.system_audio = false;
        assert_eq!(s.audio_mode(), "none");
    }

    #[test]
    fn missed_polls_keep_recording_until_the_bridge_is_silent_too_long() {
        let live = BridgeStatus {
            recording: true,
            elapsed_ms: 1200,
            ..BridgeStatus::default()
        };
        let mut s = PillState::default();
        s.poll_result(Ok(live.clone()));
        assert!(s.recording && s.elapsed_ms == 1200);
        for miss in 1..=bridge_client::MAX_STATUS_MISSES {
            s.poll_result(Err("timeout".into()));
            assert!(s.recording, "still recording after {miss} misses");
        }
        s.poll_result(Err("timeout".into()));
        assert!(!s.recording, "silent past the limit");

        let mut s = PillState::default();
        s.poll_result(Ok(live.clone()));
        for _ in 0..bridge_client::MAX_STATUS_MISSES {
            s.poll_result(Err("timeout".into()));
        }
        s.poll_result(Ok(live.clone()));
        assert_eq!(s.status_misses, 0, "an answer resets the count");
        s.poll_result(Err("timeout".into()));
        assert!(s.recording);

        s.stop = StopState::Pending;
        s.poll_result(Ok(BridgeStatus::default()));
        assert!(s.recording, "a pending stop owns the state");
    }

    #[test]
    fn a_capture_hides_only_the_pins_it_would_see() {
        let left = park::Rect::new((0, 0, 2560, 1440));
        let right = park::Rect::new((2560, 0, 1920, 1080));
        let window = park::Rect::new((400, 300, 1200, 800));
        assert!(
            PinCover::All.sees(Some(right)),
            "a follow-focus recording sees every pin"
        );
        assert!(PinCover::Area(left).sees(Some(left)));
        assert!(
            !PinCover::Area(left).sees(Some(right)),
            "the other monitor isn't recorded"
        );
        assert!(
            PinCover::Area(window).sees(Some(left)),
            "same monitor as the window"
        );
        assert!(!PinCover::Area(window).sees(Some(right)));
        assert!(
            PinCover::Area(left).sees(None),
            "an unplaced pin is hidden to be safe"
        );
    }

    #[test]
    fn a_silent_bridge_never_counts_as_a_confirmed_stop() {
        let live = BridgeStatus {
            recording: true,
            ..BridgeStatus::default()
        };
        let silence = |s: &mut PillState| {
            for _ in 0..=bridge_client::MAX_STATUS_MISSES {
                s.poll_result(Err("timeout".into()));
            }
        };
        let mut s = PillState::default();
        assert!(s.stop_confirmed() && !s.lost);
        s.poll_result(Ok(live.clone()));
        assert!(!s.stop_confirmed());
        silence(&mut s);
        assert!(!s.recording && s.lost, "the recording is lost, not stopped");
        assert!(!s.stop_confirmed(), "so a hidden pill stays hidden");
        s.poll_result(Err("timeout".into()));
        assert!(s.lost, "more silence keeps it lost");
        s.poll_result(Ok(live.clone()));
        assert!(s.recording && !s.lost, "the bridge came back mid-recording");
        silence(&mut s);
        s.poll_result(Ok(BridgeStatus::default()));
        assert!(s.stop_confirmed(), "the bridge says it ended");

        let mut idle = PillState::default();
        silence(&mut idle);
        assert!(!idle.lost, "silence with nothing recording loses nothing");

        assert_eq!(poll_tick(true, false, 1), PollTick::Ask);
        assert_eq!(poll_tick(false, false, LOST_POLL_EVERY), PollTick::Idle);
        let asks = (1..=LOST_POLL_EVERY * 3)
            .filter(|&t| poll_tick(false, true, t) == PollTick::Ask)
            .count();
        assert_eq!(asks, 3, "a lost recording is asked about more slowly");
        assert_eq!(poll_tick(false, true, 1), PollTick::Wait);
    }

    #[test]
    fn delays_parse_within_bounds_and_round_trip() {
        let freeze = ShotRequest::Freeze(freeze_shot::Mode::Screenshot);
        assert_eq!(
            IpcCommand::parse("delay 3 freeze-shot"),
            Some(IpcCommand::Shot(
                freeze,
                3,
                freeze_shot::ShotOptions::default()
            ))
        );
        assert_eq!(
            IpcCommand::parse("delay 10 all-shot"),
            Some(IpcCommand::Shot(
                ShotRequest::All,
                10,
                freeze_shot::ShotOptions::default()
            ))
        );
        for bad in [
            "delay 0 freeze-shot",
            "delay 11 freeze-shot",
            "delay -1 freeze-shot",
            "delay x freeze-shot",
            "delay 3",
            "delay 3 stop",
            "delay 3 freeze-shot extra",
            "freeze-shot extra",
        ] {
            assert_eq!(IpcCommand::parse(bad), None, "{bad}");
        }
        for cmd in [
            IpcCommand::Shot(freeze, 0, freeze_shot::ShotOptions::default()),
            IpcCommand::Shot(
                ShotRequest::Freeze(freeze_shot::Mode::Quick),
                5,
                freeze_shot::ShotOptions::default(),
            ),
            IpcCommand::Shot(
                ShotRequest::Direct("window"),
                2,
                freeze_shot::ShotOptions::default(),
            ),
            IpcCommand::Stop,
        ] {
            assert_eq!(
                IpcCommand::parse(&cmd.line()),
                Some(cmd.clone()),
                "{}",
                cmd.line()
            );
        }
    }

    #[test]
    fn shot_flags_and_the_delay_flag_combine() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let quick = ShotRequest::Freeze(freeze_shot::Mode::Quick);
        let freeze = ShotRequest::Freeze(freeze_shot::Mode::Screenshot);
        assert_eq!(
            args_command(&args(&["x", "--shot-quick"])),
            Some(IpcCommand::Shot(
                quick,
                0,
                freeze_shot::ShotOptions::default()
            ))
        );
        assert_eq!(
            args_command(&args(&["x", "--shot-all"])),
            Some(IpcCommand::Shot(
                ShotRequest::All,
                0,
                freeze_shot::ShotOptions::default()
            ))
        );
        assert_eq!(
            args_command(&args(&["x", "--shot-quick", "--shot-delay", "4"])),
            Some(IpcCommand::Shot(
                quick,
                4,
                freeze_shot::ShotOptions::default()
            ))
        );
        assert_eq!(
            args_command(&args(&["x", "--shot-delay=2"])),
            Some(IpcCommand::Shot(
                freeze,
                2,
                freeze_shot::ShotOptions::default()
            )),
            "a delay alone is a delayed freeze-shot"
        );
        assert_eq!(
            args_command(&args(&["x", "--shot-delay", "99", "--shot-all"])),
            Some(IpcCommand::Shot(
                ShotRequest::All,
                MAX_SHOT_DELAY,
                freeze_shot::ShotOptions::default()
            )),
            "clamped to the longest countdown"
        );
        assert_eq!(
            args_command(&args(&["x", "--shot-delay", "0"])),
            Some(IpcCommand::Shot(
                freeze,
                1,
                freeze_shot::ShotOptions::default()
            ))
        );
        assert_eq!(
            args_command(&args(&["x", "--stop", "--shot-delay", "3"])),
            Some(IpcCommand::Stop),
            "a delay never applies to a non-capture"
        );
        assert_eq!(args_command(&args(&["x", "--shot-delay", "soon"])), None);
        assert_eq!(
            args_command(&args(&["x", "--window-shot", "--shot-delay", "5"])),
            Some(IpcCommand::Shot(
                ShotRequest::Direct("window"),
                5,
                freeze_shot::ShotOptions::default()
            )),
            "reaper shot delay 5 window"
        );
        assert_eq!(
            args_command(&args(&["x", "--monitor-shot", "--shot-delay", "3"])),
            Some(IpcCommand::Shot(
                ShotRequest::Direct("screen"),
                3,
                freeze_shot::ShotOptions::default()
            ))
        );
        assert_eq!(
            IpcCommand::parse("delay 4 window-shot"),
            Some(IpcCommand::Shot(
                ShotRequest::Direct("window"),
                4,
                freeze_shot::ShotOptions::default()
            )),
            "the line a running overlay gets"
        );
        assert_eq!(args_command(&args(&["x"])), None);
    }
}

#[cfg(test)]
mod proof {
    use super::*;
    use glass::{
        draw_cta_capsule, draw_dashed_divider, draw_pill_backdrop, draw_source_highlight,
        CAPSULE_INSET,
    };
    use gtk4::gdk_pixbuf::{Pixbuf, PixbufLoader};
    use icons::draw_icon;
    use quick_annotate::{Area, Mark, Redact, Shape, Size, Snapshot, TextFont, Tool, SWATCHES};
    use std::f64::consts::TAU;

    type Res<T = ()> = Result<T, Box<dyn std::error::Error>>;

    const SCALE: f64 = 2.0;
    const H: f64 = glass::PILL_HEIGHT;
    const BTN: f64 = 34.0;
    const FOLD: f64 = 24.0;
    const GAP: f64 = 2.0;
    const DIV: f64 = 13.0;
    const RED: Rgba = Rgba::rgb8(0xff, 0x3b, 0x30, 1.0);
    const WHITE: Rgba = Rgba::new(1.0, 1.0, 1.0, 1.0);
    const COPY_ACCENT: Rgba = glass::DARK_ACCENT;

    /// A font family and whether it is set heavy (CSS 600 and up).
    #[derive(Clone, Copy)]
    struct Face(&'static str, bool);
    const TEXT: Face = Face(fonts::GEIST, false);
    const SEMI: Face = Face(fonts::GEIST, true);
    const GEIST_MONO: Face = Face(fonts::GEIST_MONO, true);
    const GEIST_MONO_REGULAR: Face = Face(fonts::GEIST_MONO, false);

    /// The colours theme.css gives each surface, per theme.
    struct Ink {
        icon: Rgba,
        muted: Rgba,
        disabled: Rgba,
        faint: Rgba,
        on: Rgba,
        accent: Rgba,
        grip: Rgba,
        divider: Rgba,
        text: Rgba,
        title: Rgba,
        status: Rgba,
        chip: Rgba,
        chip_text: Rgba,
        save: Rgba,
        round: (Rgba, Rgba),
        group: (Rgba, Rgba),
        group_text: Rgba,
        font_text: Rgba,
        hover: Rgba,
    }

    fn ink(theme: GlassTheme) -> Ink {
        let ink = |a: f64| Rgba::rgb8(10, 12, 16, a);
        let white = |a: f64| Rgba::new(1.0, 1.0, 1.0, a);
        let black = |a: f64| Rgba::new(0.0, 0.0, 0.0, a);
        match theme {
            GlassTheme::Light => Ink {
                icon: ink(0.88),
                muted: ink(0.44),
                disabled: ink(0.48),
                faint: ink(0.30),
                on: theme.accent(),
                accent: theme.accent(),
                grip: ink(0.42),
                divider: Rgba::rgb8(128, 134, 144, 0.35),
                text: Rgba::rgb8(5, 5, 5, 1.0),
                title: ink(0.92),
                status: ink(0.56),
                chip: black(0.05),
                chip_text: ink(0.86),
                save: black(0.06),
                round: (black(0.05), black(0.09)),
                group: (black(0.04), black(0.08)),
                group_text: ink(0.80),
                font_text: ink(0.72),
                hover: black(0.055),
            },
            GlassTheme::Dark => Ink {
                icon: white(0.92),
                muted: white(0.48),
                disabled: white(0.48),
                faint: white(0.32),
                on: GlassTheme::Dark.accent_hover(),
                accent: theme.accent(),
                grip: white(0.46),
                divider: Rgba::rgb8(160, 166, 176, 0.35),
                text: white(0.96),
                title: white(0.94),
                status: white(0.62),
                chip: white(0.09),
                chip_text: white(0.90),
                save: white(0.12),
                round: (white(0.08), white(0.12)),
                group: (white(0.06), white(0.10)),
                group_text: white(0.86),
                font_text: white(0.78),
                hover: white(0.10),
            },
        }
    }

    const CODE: [&str; 12] = [
        "pub fn draw_pill_backdrop(cr: &cairo::Context, width: f64) -> Result<()> {",
        "    let [(outer, outer_r), (main, main_r)] = pill_geometry(width, 44.0, 22.0);",
        "    asymmetric_rounded_rect(cr, x, y, w, h, EAR_LEFT_RADIUS, h * 0.5);",
        "    // Record capsule nests concentric in the 22px semicircle end",
        "    let theme = glass::detect_theme(prefs.borrow().theme, settings.as_ref());",
        "    if recording { tint.add_color_stop_rgba(0.0, 1.0, 0.23, 0.19, 0.10); }",
        "const API_TOKEN: &str = \"sk-live-9f3a77c2e1b04d58a6c1\";",
        "    for (spread, share) in [(3.5, 0.35), (2.0, 0.40), (1.0, 0.45)] {",
        "        cr.set_source_rgba(0.0, 0.0, 0.0, p.ear_shadow * share);",
        "    glib::timeout_add_local_once(DRAG_STEP, move || step());",
        "}  // 125 Hz wallclock drag, even when Hyprland VFR idles",
        "impl History { pub fn undo(&mut self) -> bool { /* … */ } }",
    ];

    fn code_lines(cr: &cairo::Context, x: f64, y0: f64, y1: f64, dark: bool, size: f64) -> Res {
        cr.select_font_face(
            GEIST_MONO_REGULAR.0,
            cairo::FontSlant::Normal,
            cairo::FontWeight::Normal,
        );
        cr.set_font_size(size);
        let palette: [(f64, f64, f64); 4] = if dark {
            [
                (0.86, 0.87, 0.90),
                (0.98, 0.45, 0.55),
                (0.55, 0.80, 0.98),
                (0.62, 0.86, 0.55),
            ]
        } else {
            [
                (0.13, 0.14, 0.17),
                (0.72, 0.12, 0.30),
                (0.05, 0.35, 0.75),
                (0.20, 0.50, 0.15),
            ]
        };
        let mut y = y0;
        let mut n = 0usize;
        while y < y1 {
            let (r, g, b) = palette[n % palette.len()];
            cr.set_source_rgb(r, g, b);
            cr.move_to(x, y);
            cr.show_text(CODE[n % CODE.len()])?;
            y += size * 1.45;
            n += 1;
        }
        Ok(())
    }

    fn backdrop(cr: &cairo::Context, w: f64, h: f64, theme: GlassTheme) -> Res {
        let g = cairo::LinearGradient::new(0.0, 0.0, w, h);
        if theme == GlassTheme::Light {
            g.add_color_stop_rgb(0.0, 0.89, 0.96, 0.93);
            g.add_color_stop_rgb(0.55, 0.80, 0.90, 1.0);
            g.add_color_stop_rgb(1.0, 1.0, 0.82, 0.70);
        } else {
            g.add_color_stop_rgb(0.0, 0.10, 0.06, 0.24);
            g.add_color_stop_rgb(0.5, 0.05, 0.30, 0.45);
            g.add_color_stop_rgb(1.0, 0.55, 0.15, 0.20);
        }
        cr.set_source(&g)?;
        cr.paint()?;
        let half = w * 0.5;
        glass::rounded_rect(cr, 16.0, 16.0, half - 20.0, h - 32.0, 12.0);
        cr.set_source_rgb(0.99, 0.99, 1.0);
        cr.fill()?;
        glass::rounded_rect(cr, half + 4.0, 16.0, half - 20.0, h - 32.0, 12.0);
        cr.set_source_rgb(0.08, 0.09, 0.11);
        cr.fill()?;
        cr.save()?;
        cr.rectangle(16.0, 16.0, half - 20.0, h - 32.0);
        cr.clip();
        code_lines(cr, 28.0, 36.0, h - 20.0, false, 12.0)?;
        cr.restore()?;
        cr.save()?;
        cr.rectangle(half + 4.0, 16.0, half - 20.0, h - 32.0);
        cr.clip();
        code_lines(cr, half + 16.0, 36.0, h - 20.0, true, 12.0)?;
        cr.restore()?;
        Ok(())
    }

    /// Stands in for Hyprland's Kawase blur: a downsampled backdrop, clipped to the shape.
    fn frosted(
        cr: &cairo::Context,
        src: &cairo::ImageSurface,
        (x, y, w, h): (f64, f64, f64, f64),
        (rl, rr): (f64, f64),
    ) -> Res {
        let k = 10.0;
        let small = cairo::ImageSurface::create(
            cairo::Format::ARgb32,
            (f64::from(src.width()) / k).ceil() as i32,
            (f64::from(src.height()) / k).ceil() as i32,
        )?;
        {
            let s = cairo::Context::new(&small)?;
            s.scale(1.0 / k, 1.0 / k);
            s.set_source_surface(src, 0.0, 0.0)?;
            s.paint()?;
        }
        cr.save()?;
        cr.identity_matrix();
        glass::asymmetric_rounded_rect(
            cr,
            x * SCALE,
            y * SCALE,
            w * SCALE,
            h * SCALE,
            rl * SCALE,
            rr * SCALE,
        );
        cr.clip();
        cr.scale(k, k);
        cr.set_source_surface(&small, 0.0, 0.0)?;
        cr.source().set_filter(cairo::Filter::Good);
        cr.paint()?;
        cr.restore()?;
        Ok(())
    }

    /// Renders one surface on its own transparent layer, as the compositor would stack it.
    fn layer(
        cr: &cairo::Context,
        base: &cairo::ImageSurface,
        rect: (f64, f64, f64, f64),
        radii: (f64, f64),
        paint: impl Fn(&cairo::Context) -> Res,
    ) -> Res {
        let (x, y, w, h) = rect;
        frosted(cr, base, rect, radii)?;
        let surf = cairo::ImageSurface::create(
            cairo::Format::ARgb32,
            (w * SCALE).ceil() as i32,
            (h * SCALE).ceil() as i32,
        )?;
        {
            let lc = cairo::Context::new(&surf)?;
            lc.scale(SCALE, SCALE);
            paint(&lc)?;
        }
        cr.save()?;
        cr.identity_matrix();
        cr.set_source_surface(&surf, x * SCALE, y * SCALE)?;
        cr.paint()?;
        cr.restore()?;
        Ok(())
    }

    fn pill_layer(
        cr: &cairo::Context,
        base: &cairo::ImageSurface,
        x: f64,
        y: f64,
        w: f64,
        paint: impl Fn(&cairo::Context) -> Res,
    ) -> Res {
        let [(_, (rl, rr)), _] = glass::pill_geometry(w, H, EAR_WIDTH);
        layer(cr, base, (x, y, w, H), (rl, rr), paint)
    }

    fn icon_at(
        cr: &cairo::Context,
        icon: Icon,
        x: f64,
        y: f64,
        c: Rgba,
        badge: Option<Rgba>,
    ) -> Res {
        cr.save()?;
        cr.translate(x, y);
        draw_icon(cr, icon, 18.0, c, badge)?;
        cr.restore()?;
        Ok(())
    }

    /// An 18px icon centred in a `w`-wide button that starts at `x`.
    fn button_icon(cr: &cairo::Context, icon: Icon, x: f64, w: f64, c: Rgba) -> Res {
        icon_at(
            cr,
            icon,
            x + ((w - 18.0) * 0.5).round(),
            (H - 18.0) * 0.5,
            c,
            None,
        )
    }

    fn font(cr: &cairo::Context, face: Face, size: f64) {
        cr.select_font_face(
            face.0,
            cairo::FontSlant::Normal,
            if face.1 {
                cairo::FontWeight::Bold
            } else {
                cairo::FontWeight::Normal
            },
        );
        cr.set_font_size(size);
    }

    fn text_width(s: &str, face: Face, size: f64) -> Res<f64> {
        let cr = cairo::Context::new(cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1)?)?;
        font(&cr, face, size);
        Ok(cr.text_extents(s)?.x_advance())
    }

    /// Sets `s` from `x` with its cap height centred on `mid`, as GTK centres a label.
    fn text_mid(
        cr: &cairo::Context,
        s: &str,
        x: f64,
        mid: f64,
        c: Rgba,
        face: Face,
        size: f64,
    ) -> Res<f64> {
        font(cr, face, size);
        let cap = cr.text_extents("H")?;
        let ext = cr.text_extents(s)?;
        c.set(cr);
        cr.move_to(x, (mid - cap.y_bearing() - cap.height() * 0.5).round());
        cr.show_text(s)?;
        Ok(ext.x_advance())
    }

    /// `s` centred in the `w`-wide slot starting at `x`.
    fn text_in(
        cr: &cairo::Context,
        s: &str,
        (x, w): (f64, f64),
        mid: f64,
        c: Rgba,
        face: Face,
        size: f64,
    ) -> Res {
        let tw = text_width(s, face, size)?;
        text_mid(cr, s, (x + (w - tw) * 0.5).round(), mid, c, face, size)?;
        Ok(())
    }

    fn cta_width(lead: f64, label: &str) -> Res<f64> {
        Ok((13.0 + lead + 7.0 + text_width(label, SEMI, 13.0)? + 15.0).round())
    }

    /// A filled capsule `(x, y, w, h)`, with an optional 1px inside border.
    fn capsule(
        cr: &cairo::Context,
        (x, y, w, h): (f64, f64, f64, f64),
        fill: Rgba,
        border: Option<Rgba>,
    ) -> Res {
        glass::rounded_rect(cr, x, y, w, h, h * 0.5);
        fill.set(cr);
        cr.fill()?;
        if let Some(b) = border {
            glass::rounded_rect(cr, x + 0.5, y + 0.5, w - 1.0, h - 1.0, h * 0.5 - 0.5);
            b.set(cr);
            cr.set_line_width(1.0);
            cr.stroke()?;
        }
        Ok(())
    }

    /// The `inset 0 1px 0` highlight GTK paints along the top of a filled button.
    fn top_lip(cr: &cairo::Context, (x, y, w, h): (f64, f64, f64, f64), r: f64, a: f64) -> Res {
        glass::rounded_rect(cr, x + 0.5, y + 0.5, w - 1.0, h - 1.0, r - 0.5);
        let lip = cairo::LinearGradient::new(0.0, y, 0.0, y + h);
        lip.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, a);
        lip.add_color_stop_rgba(0.22, 1.0, 1.0, 1.0, 0.0);
        cr.set_source(&lip)?;
        cr.set_line_width(1.0);
        cr.stroke()?;
        Ok(())
    }

    fn red_dot(cr: &cairo::Context, x: f64) -> Res {
        cr.new_sub_path();
        cr.arc(x + 4.0, H * 0.5, 4.0, 0.0, TAU);
        RED.set(cr);
        cr.fill()?;
        Ok(())
    }

    /// Left edges of `widths` packed with GTK's 2px box spacing from `x0`.
    fn pack(x0: f64, widths: &[f64]) -> Vec<f64> {
        let mut x = x0;
        widths
            .iter()
            .map(|w| {
                let at = x;
                x += w + GAP;
                at
            })
            .collect()
    }

    fn end_of(x0: f64, widths: &[f64]) -> f64 {
        x0 + widths.iter().sum::<f64>() + GAP * (widths.len().saturating_sub(1)) as f64
    }

    fn cta(cr: &cairo::Context, theme: GlassTheme, x: f64, w: f64, hover: bool) -> Res {
        cr.save()?;
        cr.translate(x, CAPSULE_INSET);
        draw_cta_capsule(cr, w, H - 2.0 * CAPSULE_INSET, theme, hover, false)?;
        cr.restore()?;
        Ok(())
    }

    fn body_x0() -> f64 {
        EAR_WIDTH + CAPSULE_INSET
    }

    fn idle_widths() -> Res<Vec<f64>> {
        let strip = 3.0 * BTN + 2.0 * GAP;
        Ok(vec![
            strip,
            DIV,
            BTN,
            BTN,
            BTN,
            BTN,
            BTN,
            FOLD,
            DIV,
            cta_width(8.0, "Record")?,
        ])
    }

    fn idle_width() -> Res<f64> {
        Ok(end_of(body_x0(), &idle_widths()?) + CAPSULE_INSET)
    }

    /// One settled idle-pill state: which source is active, what is hovered, the devices.
    #[derive(Clone, Copy)]
    struct Idle {
        source: usize,
        hover_cta: bool,
        hover_btn: Option<usize>,
        mic: bool,
        cam: bool,
        ear_close: bool,
    }

    const AT_REST: Idle = Idle {
        source: 0,
        hover_cta: false,
        hover_btn: None,
        mic: true,
        cam: false,
        ear_close: false,
    };

    /// The grip ear's hover-only dismiss: an 18px disc (16 + 1px border) at margin (2, 3).
    fn ear_close(cr: &cairo::Context, theme: GlassTheme) -> Res {
        let light = theme == GlassTheme::Light;
        let (cx, cy, r) = (2.0 + 9.0, 3.0 + 9.0, 9.0);
        cr.new_sub_path();
        cr.arc(cx, cy, r, 0.0, TAU);
        if light {
            cr.set_source_rgba(250.0 / 255.0, 251.0 / 255.0, 253.0 / 255.0, 0.96);
        } else {
            cr.set_source_rgba(28.0 / 255.0, 28.0 / 255.0, 34.0 / 255.0, 0.92);
        }
        cr.fill()?;
        cr.new_sub_path();
        cr.arc(cx, cy, r - 0.5, 0.0, TAU);
        if light {
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.14);
        } else {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
        }
        cr.set_line_width(1.0);
        cr.stroke()?;
        let c = if light {
            Rgba::rgb8(10, 12, 16, 0.86)
        } else {
            Rgba::new(1.0, 1.0, 1.0, 0.92)
        };
        cr.new_sub_path();
        cr.arc(cx, cy, 6.5, 0.0, TAU);
        cr.set_source_rgba(c.r, c.g, c.b, 0.20);
        cr.fill()?;
        c.set(cr);
        cr.set_line_width(1.4);
        cr.set_line_cap(cairo::LineCap::Round);
        cr.move_to(cx - 2.2, cy - 2.2);
        cr.line_to(cx + 2.2, cy + 2.2);
        cr.move_to(cx + 2.2, cy - 2.2);
        cr.line_to(cx - 2.2, cy + 2.2);
        cr.stroke()?;
        Ok(())
    }

    /// `pill-btn:hover`: a 10px-radius wash behind the button.
    fn hover_wash(cr: &cairo::Context, theme: GlassTheme, x: f64, w: f64) -> Res {
        glass::rounded_rect(cr, x, CAPSULE_INSET, w, BTN, glass::SOURCE_RADIUS);
        ink(theme).hover.set(cr);
        cr.fill()?;
        Ok(())
    }

    fn idle_pill(cr: &cairo::Context, theme: GlassTheme, st: Idle) -> Res {
        let i = ink(theme);
        let widths = idle_widths()?;
        let xs = pack(body_x0(), &widths);
        draw_pill_backdrop(cr, idle_width()?, H, theme, false, EAR_WIDTH)?;
        icon_at(cr, Icon::GripDots, 2.0, (H - 18.0) * 0.5, i.grip, None)?;
        let src_x = |n: usize| xs[0] + n as f64 * (BTN + GAP);
        draw_source_highlight(cr, src_x(st.source), CAPSULE_INSET, BTN, BTN, theme)?;
        for (n, icon) in [Icon::SourceArea, Icon::SourceWindow, Icon::SourceMonitor]
            .into_iter()
            .enumerate()
        {
            let c = if n == st.source { WHITE } else { i.icon };
            button_icon(cr, icon, src_x(n), BTN, c)?;
        }
        for k in [1, 8] {
            draw_dashed_divider(cr, xs[k] + 6.0, 11.5, H - 11.5, i.divider)?;
        }
        let toggles = [
            if st.mic {
                (Icon::Mic, i.icon, None)
            } else {
                (Icon::MicOff, i.disabled, None)
            },
            (Icon::CursorZoom, i.on, None),
            if st.cam {
                (Icon::Camera, i.on, None)
            } else {
                (Icon::CameraOff, i.disabled, None)
            },
            (Icon::PinsTray, i.icon, Some(theme.accent())),
            (Icon::Screenshot, i.icon, None),
        ];
        for (n, (icon, c, badge)) in toggles.into_iter().enumerate() {
            if st.hover_btn == Some(n) {
                hover_wash(cr, theme, xs[2 + n], BTN)?;
            }
            let x = xs[2 + n] + ((BTN - 18.0) * 0.5).round();
            icon_at(cr, icon, x, (H - 18.0) * 0.5, c, badge)?;
        }
        button_icon(cr, Icon::Collapse, xs[7], FOLD, i.muted)?;
        cta(cr, theme, xs[9], widths[9], st.hover_cta)?;
        red_dot(cr, xs[9] + 13.0)?;
        text_mid(cr, "Record", xs[9] + 28.0, H * 0.5, i.text, SEMI, 13.0)?;
        if st.ear_close {
            ear_close(cr, theme)?;
        }
        Ok(())
    }

    /// The left edge of idle-pill toggle `n` (0 = mic … 4 = screenshot).
    fn idle_toggle_x(n: usize) -> Res<f64> {
        Ok(pack(body_x0(), &idle_widths()?)[2 + n])
    }

    fn compact_widths() -> Res<Vec<f64>> {
        Ok(vec![cta_width(8.0, "Rec")?, BTN, FOLD])
    }

    fn compact_width() -> Res<f64> {
        Ok(end_of(body_x0(), &compact_widths()?) + CAPSULE_INSET)
    }

    fn compact_pill(cr: &cairo::Context, theme: GlassTheme) -> Res {
        let i = ink(theme);
        let widths = compact_widths()?;
        let xs = pack(body_x0(), &widths);
        draw_pill_backdrop(cr, compact_width()?, H, theme, false, EAR_WIDTH)?;
        icon_at(cr, Icon::GripDots, 2.0, (H - 18.0) * 0.5, i.grip, None)?;
        cta(cr, theme, xs[0], widths[0], false)?;
        red_dot(cr, xs[0] + 13.0)?;
        text_mid(cr, "Rec", xs[0] + 28.0, H * 0.5, i.text, SEMI, 13.0)?;
        button_icon(cr, Icon::Screenshot, xs[1], BTN, i.icon)?;
        button_icon(cr, Icon::Expand, xs[2], FOLD, i.muted)?;
        Ok(())
    }

    fn rec_widths() -> Res<Vec<f64>> {
        let live = 10.0 + 8.0 + 7.0 + text_width("00:14", GEIST_MONO, 13.0)? + 6.0;
        Ok(vec![live, DIV, BTN, DIV, cta_width(18.0, "Stop")?])
    }

    fn rec_width() -> Res<f64> {
        Ok(end_of(body_x0(), &rec_widths()?) + CAPSULE_INSET)
    }

    fn rec_pill(cr: &cairo::Context, theme: GlassTheme) -> Res {
        let i = ink(theme);
        let widths = rec_widths()?;
        let xs = pack(body_x0(), &widths);
        draw_pill_backdrop(cr, rec_width()?, H, theme, true, EAR_WIDTH)?;
        icon_at(cr, Icon::GripDots, 2.0, (H - 18.0) * 0.5, i.grip, None)?;
        red_dot(cr, xs[0] + 10.0)?;
        text_mid(cr, "00:14", xs[0] + 25.0, H * 0.5, i.text, GEIST_MONO, 13.0)?;
        for k in [1, 3] {
            draw_dashed_divider(cr, xs[k] + 6.0, 11.5, H - 11.5, i.divider)?;
        }
        button_icon(cr, Icon::Pause, xs[2], BTN, i.icon)?;
        cta(cr, theme, xs[4], widths[4], false)?;
        icon_at(cr, Icon::Stop, xs[4] + 13.0, (H - 18.0) * 0.5, RED, None)?;
        text_mid(cr, "Stop", xs[4] + 38.0, H * 0.5, i.text, SEMI, 13.0)?;
        Ok(())
    }

    /// A stand-in screenshot: an editor full of code with a live token on one line.
    fn screenshot(w: i32, h: i32) -> Res<quick_annotate::Image> {
        let s = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h)?;
        {
            let cr = cairo::Context::new(&s)?;
            cr.set_source_rgb(0.07, 0.08, 0.10);
            cr.paint()?;
            cr.rectangle(0.0, 0.0, f64::from(w), 56.0);
            cr.set_source_rgb(0.11, 0.12, 0.15);
            cr.fill()?;
            for (n, (r, g, b)) in [(1.0, 0.37, 0.34), (1.0, 0.74, 0.18), (0.16, 0.79, 0.25)]
                .into_iter()
                .enumerate()
            {
                cr.new_sub_path();
                cr.arc(30.0 + n as f64 * 26.0, 28.0, 8.0, 0.0, TAU);
                cr.set_source_rgb(r, g, b);
                cr.fill()?;
            }
            code_lines(&cr, 40.0, 110.0, f64::from(h) - 20.0, true, 24.0)?;
        }
        Ok(quick_annotate::Image::from_surface(&s)?)
    }

    fn annotations() -> Snapshot {
        let mark = |shape, color: usize, size| Mark {
            shape,
            color: SWATCHES[color].1,
            size,
        };
        let line = |n: f64| 110.0 + n * 24.0 * 1.45;
        let step = |n: u32, at: (f64, f64)| mark(Shape::Step { at, n }, 2, Size::Large);
        Snapshot {
            marks: vec![
                mark(
                    Shape::Highlight(Area {
                        x: 36.0,
                        y: line(1.0) - 26.0,
                        w: 1060.0,
                        h: 34.0,
                    }),
                    1,
                    Size::Medium,
                ),
                mark(
                    Shape::Redact {
                        area: Area {
                            x: 372.0,
                            y: line(6.0) - 30.0,
                            w: 532.0,
                            h: 40.0,
                        },
                        style: Redact::Pixelate,
                    },
                    0,
                    Size::Medium,
                ),
                mark(
                    Shape::Ellipse(Area {
                        x: 8.0,
                        y: 6.0,
                        w: 96.0,
                        h: 44.0,
                    }),
                    3,
                    Size::Small,
                ),
                mark(
                    Shape::Rect(Area {
                        x: 30.0,
                        y: line(9.0) - 32.0,
                        w: 860.0,
                        h: 46.0,
                    }),
                    0,
                    Size::Medium,
                ),
                mark(
                    Shape::Arrow {
                        from: (1250.0, 575.0),
                        to: (760.0, line(6.0) + 14.0),
                    },
                    0,
                    Size::Large,
                ),
                mark(
                    Shape::Text {
                        at: (1060.0, 600.0),
                        text: "Never ship this key".into(),
                        font: TextFont::Sans,
                        pill: true,
                    },
                    4,
                    Size::Medium,
                ),
                step(1, (1140.0, line(1.0) - 9.0)),
                step(2, (945.0, line(6.0) - 10.0)),
                step(3, (935.0, line(9.0) - 9.0)),
            ],
            crop: None,
        }
    }

    const QA_W: f64 = 1080.0;
    const CANVAS: (f64, f64) = (1056.0, 594.0);
    /// `.qa-body` padding.
    const QA_PAD: f64 = 12.0;
    /// `.qa-topbar`: a 34px row plus 4px bottom padding.
    const QA_TOP: f64 = 38.0;
    /// The body box spacing between the top bar, the canvas and the toolbar.
    const QA_GAP: f64 = 8.0;
    const QA_ROUND: f64 = 30.0;

    fn qa_height() -> f64 {
        QA_PAD + QA_TOP + QA_GAP + CANVAS.1 + QA_GAP + 2.0 + BTN + QA_PAD
    }

    /// `qa-cancel` / `qa-expand`: a 28px disc with a 1px border, an icon in the middle.
    fn round_button(cr: &cairo::Context, i: &Ink, x: f64, mid: f64, icon: Icon) -> Res {
        let rect = (x, mid - QA_ROUND * 0.5, QA_ROUND, QA_ROUND);
        capsule(cr, rect, i.round.0, Some(i.round.1))?;
        icon_at(cr, icon, x + 6.0, mid - 9.0, i.icon, None)
    }

    /// `qa-save` / `qa-copy`: an icon chip, `lead` and `trail` its CSS side padding.
    fn icon_chip_width(label: &str, (lead, trail): (f64, f64)) -> Res<f64> {
        Ok((lead + 18.0 + 6.0 + text_width(label, SEMI, 13.0)? + trail).round())
    }

    fn icon_chip(
        cr: &cairo::Context,
        (x, mid): (f64, f64),
        (icon, label): (Icon, &str),
        (lead, trail): (f64, f64),
        (fill, fg, lip): (Rgba, Rgba, f64),
    ) -> Res<f64> {
        let w = icon_chip_width(label, (lead, trail))?;
        let rect = (x, mid - BTN * 0.5, w, BTN);
        capsule(cr, rect, fill, None)?;
        top_lip(cr, rect, BTN * 0.5, lip)?;
        icon_at(cr, icon, x + lead, mid - 9.0, fg, None)?;
        text_mid(cr, label, x + lead + 24.0, mid, fg, SEMI, 13.0)?;
        Ok(w)
    }

    /// The zoom group's four buttons: `−`, the zoom readout, `+`, `Fit`.
    fn zoom_slots(readout: &str) -> Res<Vec<(String, Face, f64)>> {
        let slot = |s: &str, face: Face, pad: f64| -> Res<(String, Face, f64)> {
            let w = (text_width(s, face, 11.0)? + pad).max(24.0) + 12.0;
            Ok((s.to_owned(), face, w.round()))
        };
        Ok(vec![
            slot("−", SEMI, 0.0)?,
            slot(readout, GEIST_MONO, 12.0)?,
            slot("+", SEMI, 0.0)?,
            slot("Fit", SEMI, 0.0)?,
        ])
    }

    fn top_bar(cr: &cairo::Context, theme: GlassTheme, shot: &cairo::ImageSurface) -> Res {
        let i = ink(theme);
        let mid = QA_PAD + 17.0;
        let mut x = QA_PAD + 2.0;
        round_button(cr, &i, x, mid, Icon::Close)?;
        x += QA_ROUND + 4.0;
        x += text_mid(cr, "Quick Annotate", x, mid, i.title, SEMI, 13.0)? + 8.0;
        let dims = format!("{} × {}", shot.width(), shot.height());
        text_mid(cr, &dims, x, mid, i.muted, GEIST_MONO_REGULAR, 11.0)?;

        let mut right = QA_W - QA_PAD - 2.0;
        right -= icon_chip_width("Copy", (13.0, 16.0))?;
        icon_chip(
            cr,
            (right, mid),
            (Icon::Copy, "Copy"),
            (13.0, 16.0),
            (COPY_ACCENT, WHITE, 0.30),
        )?;
        right -= 4.0 + icon_chip_width("Save", (12.0, 14.0))?;
        let save_lip = if theme == GlassTheme::Light {
            0.0
        } else {
            0.12
        };
        icon_chip(
            cr,
            (right, mid),
            (Icon::Save, "Save"),
            (12.0, 14.0),
            (i.save, i.title, save_lip),
        )?;
        for label in ["Studio", "Pin", "Copy text"] {
            let w = (text_width(label, TEXT, 12.0)? + 22.0).round();
            right -= 4.0 + w;
            capsule(cr, (right, mid - 13.0, w, 26.0), i.chip, None)?;
            if theme == GlassTheme::Dark {
                top_lip(cr, (right, mid - 13.0, w, 26.0), 13.0, 0.10)?;
            }
            text_mid(cr, label, right + 11.0, mid, i.chip_text, TEXT, 12.0)?;
        }
        right -= 4.0 + QA_ROUND;
        round_button(cr, &i, right, mid, Icon::Maximize)?;
        right -= 4.0 + DIV;
        draw_dashed_divider(cr, right + 6.0, mid - 10.5, mid + 10.5, i.divider)?;

        let fit = (CANVAS.0 / f64::from(shot.width())).min(CANVAS.1 / f64::from(shot.height()));
        let readout = format!("Fit · {:.0}%", fit * 100.0);
        let slots = zoom_slots(&readout)?;
        let gw = slots.iter().map(|s| s.2).sum::<f64>() + 2.0 * 4.0 + 2.0;
        right -= 4.0 + gw;
        capsule(
            cr,
            (right, mid - 14.0, gw, 28.0),
            i.group.0,
            Some(i.group.1),
        )?;
        let mut sx = right + 5.0;
        for (label, face, w) in &slots {
            text_in(cr, label, (sx, *w), mid, i.group_text, *face, 11.0)?;
            sx += w;
        }
        Ok(())
    }

    /// The preview well: the flattened 1:1 export fitted in, a hairline around it.
    fn well(cr: &cairo::Context, theme: GlassTheme, shot: &cairo::ImageSurface, y: f64) -> Res {
        let light = theme == GlassTheme::Light;
        let (wx, wy) = (QA_PAD, y);
        let (cw, ch) = CANVAS;
        cr.save()?;
        glass::rounded_rect(cr, wx, wy, cw, ch, 10.0);
        quick_annotate::well_fill(theme).set(cr);
        cr.fill_preserve()?;
        cr.clip();
        let s = (cw / f64::from(shot.width())).min(ch / f64::from(shot.height()));
        let ox = wx + (cw - f64::from(shot.width()) * s) * 0.5;
        let oy = wy + (ch - f64::from(shot.height()) * s) * 0.5;
        cr.translate(ox, oy);
        cr.scale(s, s);
        cr.set_source_surface(shot, 0.0, 0.0)?;
        cr.source().set_filter(cairo::Filter::Best);
        cr.paint()?;
        cr.restore()?;
        glass::rounded_rect(cr, wx + 0.5, wy + 0.5, cw - 1.0, ch - 1.0, 10.0);
        if light {
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.08);
        } else {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.08);
        }
        cr.set_line_width(1.0);
        cr.stroke()?;
        Ok(())
    }

    /// `s` cut to fit `room` with a trailing ellipsis, as GTK's `EllipsizeMode::End` does.
    fn ellipsized(s: &str, face: Face, size: f64, room: f64) -> Res<Option<String>> {
        if text_width(s, face, size)? <= room {
            return Ok(Some(s.to_owned()));
        }
        let chars: Vec<char> = s.chars().collect();
        for n in (1..chars.len()).rev() {
            let cut = format!("{}…", chars[..n].iter().collect::<String>().trim_end());
            if text_width(&cut, face, size)? <= room {
                return Ok(Some(cut));
            }
        }
        Ok(None)
    }

    /// The bottom toolbar with the Text tool active: every tool, the swatches, the size,
    /// the revealed font picker, undo / redo and the tool hint.
    fn toolbar(cr: &cairo::Context, theme: GlassTheme, y: f64, color: usize) -> Res {
        let i = ink(theme);
        let mid = H * 0.5;
        cr.save()?;
        cr.translate(0.0, y - CAPSULE_INSET);
        let mut x = QA_PAD + 2.0;
        for tool in Tool::ALL {
            let active = tool == Tool::Text;
            if active {
                let rect = (x, CAPSULE_INSET, BTN, BTN);
                glass::rounded_rect(cr, x, CAPSULE_INSET, BTN, BTN, glass::SOURCE_RADIUS);
                i.accent.set(cr);
                cr.fill()?;
                top_lip(cr, rect, glass::SOURCE_RADIUS, 0.28)?;
            }
            button_icon(cr, tool.icon(), x, BTN, if active { WHITE } else { i.icon })?;
            x += BTN + GAP;
        }
        draw_dashed_divider(cr, x + 6.0, mid - 10.5, mid + 10.5, i.divider)?;
        x += DIV + GAP;
        for (n, (_, c)) in SWATCHES.into_iter().enumerate() {
            let cx = x + 12.0;
            cr.new_sub_path();
            cr.arc(cx, mid, 7.0, 0.0, TAU);
            c.set(cr);
            cr.fill_preserve()?;
            cr.set_source_rgba(i.icon.r, i.icon.g, i.icon.b, 0.22);
            cr.set_line_width(1.0);
            cr.stroke()?;
            if n == color {
                cr.new_sub_path();
                cr.arc(cx, mid, 10.0, 0.0, TAU);
                cr.set_source_rgba(i.icon.r, i.icon.g, i.icon.b, 0.92);
                cr.set_line_width(2.0);
                cr.stroke()?;
            }
            x += 24.0 + GAP;
        }
        text_in(cr, "M", (x, 30.0), mid, i.icon, GEIST_MONO, 12.0)?;
        x += 30.0 + GAP;

        let faces: Vec<(TextFont, Face, f64)> = TextFont::ALL
            .into_iter()
            .map(|f| {
                let face = Face(f.primary(), true);
                Ok((f, face, (text_width(f.label(), face, 11.0)? + 18.0).round()))
            })
            .collect::<Res<_>>()?;
        let fw = faces.iter().map(|f| f.2).sum::<f64>() + 3.0 * 3.0 + 2.0 * 2.0 + 2.0;
        capsule(cr, (x, mid - 15.0, fw, 30.0), i.group.0, Some(i.group.1))?;
        let mut fx = x + 3.0;
        for (f, face, w) in &faces {
            let active = *f == TextFont::default();
            if active {
                capsule(cr, (fx, mid - 12.0, *w, 24.0), i.accent, None)?;
            }
            let c = if active { WHITE } else { i.font_text };
            text_in(cr, f.label(), (fx, *w), mid, c, *face, 11.0)?;
            fx += w + 3.0;
        }
        x += fw + GAP;
        let rect = (x, CAPSULE_INSET, BTN, BTN);
        glass::rounded_rect(cr, x, CAPSULE_INSET, BTN, BTN, glass::SOURCE_RADIUS);
        i.accent.set(cr);
        cr.fill()?;
        top_lip(cr, rect, glass::SOURCE_RADIUS, 0.28)?;
        button_icon(cr, Icon::TextPill, x, BTN, WHITE)?;
        x += BTN + GAP;
        draw_dashed_divider(cr, x + 6.0, mid - 10.5, mid + 10.5, i.divider)?;
        x += DIV + GAP;
        button_icon(cr, Icon::Undo, x, BTN, i.icon)?;
        x += BTN + GAP;
        button_icon(cr, Icon::Redo, x, BTN, i.faint)?;
        x += BTN + GAP;
        let right = QA_W - QA_PAD - 2.0 - 8.0;
        let hint = Tool::Text.hint();
        if let Some(s) = ellipsized(hint, TEXT, 11.0, right - x - 8.0)? {
            let sw = text_width(&s, TEXT, 11.0)?;
            text_mid(cr, &s, right - sw, mid, i.status, TEXT, 11.0)?;
        }
        cr.restore()?;
        Ok(())
    }

    /// The Quick-Annotate window as `quick_annotate::open` builds it: the opaque studio
    /// surface (`.qa-surface`), the top bar, the preview well and the bottom toolbar.
    fn quick_annotate_frame(
        cr: &cairo::Context,
        theme: GlassTheme,
        shot: &cairo::ImageSurface,
    ) -> Res {
        let (fill, line) = match theme {
            GlassTheme::Light => (
                Rgba::rgb8(0xf4, 0xf4, 0xf6, 1.0),
                Rgba::new(0.0, 0.0, 0.0, 0.08),
            ),
            GlassTheme::Dark => (
                Rgba::rgb8(0x11, 0x12, 0x16, 1.0),
                Rgba::new(1.0, 1.0, 1.0, 0.08),
            ),
        };
        glass::rounded_rect(cr, 0.5, 0.5, QA_W - 1.0, qa_height() - 1.0, 12.0);
        fill.set(cr);
        cr.fill_preserve()?;
        line.set(cr);
        cr.set_line_width(1.0);
        cr.stroke()?;
        top_bar(cr, theme, shot)?;
        let well_y = QA_PAD + QA_TOP + QA_GAP;
        well(cr, theme, shot, well_y)?;
        toolbar(cr, theme, well_y + CANVAS.1 + QA_GAP + 2.0, 4)?;
        Ok(())
    }

    /// `.reaper-tip`: 7/11 padding, a 12px semibold title over an 11px description.
    fn tip_size(title: &str, desc: &str) -> Res<(f64, f64)> {
        let tw = text_width(title, SEMI, 12.0)?.max(text_width(desc, TEXT, 11.0)?);
        Ok((
            (tw + 2.0 * 11.0 + 2.0).ceil(),
            2.0 * 7.0 + 2.0 + 15.0 + 2.0 + 14.0,
        ))
    }

    fn tooltip(cr: &cairo::Context, theme: GlassTheme, title: &str, desc: &str) -> Res {
        let (w, h) = tip_size(title, desc)?;
        let light = theme == GlassTheme::Light;
        glass::rounded_rect(cr, 0.0, 0.0, w, h, 10.0);
        if light {
            cr.set_source_rgba(252.0 / 255.0, 252.0 / 255.0, 254.0 / 255.0, 0.98);
            cr.fill()?;
        } else {
            cr.set_source_rgba(18.0 / 255.0, 18.0 / 255.0, 22.0 / 255.0, 0.95);
            cr.fill_preserve()?;
            let g = cairo::LinearGradient::new(0.0, 0.0, 0.0, h);
            g.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.11);
            g.add_color_stop_rgba(0.5, 1.0, 1.0, 1.0, 0.0);
            cr.set_source(&g)?;
            cr.fill()?;
        }
        top_lip(
            cr,
            (0.5, 0.5, w - 1.0, h - 1.0),
            9.5,
            if light { 1.0 } else { 0.20 },
        )?;
        glass::rounded_rect(cr, 0.5, 0.5, w - 1.0, h - 1.0, 9.5);
        if light {
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.12);
        } else {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.14);
        }
        cr.set_line_width(1.0);
        cr.stroke()?;
        let (tc, dc) = if light {
            (Rgba::rgb8(5, 5, 5, 1.0), Rgba::rgb8(10, 12, 16, 0.68))
        } else {
            (
                Rgba::new(1.0, 1.0, 1.0, 0.96),
                Rgba::new(1.0, 1.0, 1.0, 0.72),
            )
        };
        text_mid(cr, title, 12.0, 8.0 + 7.5, tc, SEMI, 12.0)?;
        text_mid(cr, desc, 12.0, 8.0 + 15.0 + 2.0 + 7.0, dc, TEXT, 11.0)?;
        Ok(())
    }

    fn pixbuf_of(surface: &cairo::ImageSurface) -> Res<Pixbuf> {
        let png = quick_annotate::encode_png(surface)?;
        let loader = PixbufLoader::new();
        loader.write(&png)?;
        loader.close()?;
        Ok(loader.pixbuf().ok_or("the proof shot didn't decode")?)
    }

    /// `ct-corner`: a 24px light disc (22 + 1px border) inset 7px from its corner.
    const CT_CORNER: f64 = 24.0;
    const CT_INSET: f64 = 7.0;

    fn ct_pill_width(label: &str) -> Res<f64> {
        Ok((text_width(label, SEMI, 12.0)?.max(52.0) + 2.0 * 14.0 + 2.0).round())
    }

    /// The CleanShot-style corner thumbnail as `toast::show_thumbnail` lays it out: the
    /// squircle capture, and on hover the four corner discs and the Copy / Save pills.
    fn thumbnail(cr: &cairo::Context, theme: GlassTheme, pb: &Pixbuf, hovered: bool) -> Res {
        let (tw, th) = toast::thumb_size(pb.width(), pb.height());
        let (w, h) = (f64::from(tw), f64::from(th));
        toast::draw_thumbnail(cr, w, h, Some(pb), theme, hovered)?;
        if !hovered {
            return Ok(());
        }
        let disc = Rgba::rgb8(248, 249, 252, 0.94);
        let rim = Rgba::new(0.0, 0.0, 0.0, 0.12);
        let glyph = Rgba::rgb8(0x11, 0x12, 0x16, 1.0);
        let far = (w - CT_INSET - CT_CORNER, h - CT_INSET - CT_CORNER);
        for (icon, x, y) in [
            (Icon::Close, CT_INSET, CT_INSET),
            (Icon::Pin, far.0, CT_INSET),
            (Icon::Annotate, CT_INSET, far.1),
            (Icon::Text, far.0, far.1),
        ] {
            capsule(cr, (x, y, CT_CORNER, CT_CORNER), disc, Some(rim))?;
            let k = (CT_CORNER - 18.0) * 0.5;
            icon_at(cr, icon, x + k, y + k, glyph, None)?;
        }
        let labels = ["Copy", "Save"];
        let widths = labels
            .iter()
            .map(|l| ct_pill_width(l))
            .collect::<Res<Vec<f64>>>()?;
        let row = widths.iter().sum::<f64>() + 6.0;
        let mut x = ((w - row) * 0.5).round();
        let pill_h = 30.0;
        let y = ((h - pill_h) * 0.5).round();
        for (label, pw) in labels.iter().zip(&widths) {
            capsule(
                cr,
                (x, y, *pw, pill_h),
                disc,
                Some(Rgba::new(0.0, 0.0, 0.0, 0.10)),
            )?;
            text_in(cr, label, (x, *pw), y + pill_h * 0.5, glyph, SEMI, 12.0)?;
            x += pw + 6.0;
        }
        Ok(())
    }

    fn render(theme: GlassTheme, path: &Path) -> Res<(i32, i32)> {
        let shot_img = screenshot((CANVAS.0 * SCALE) as i32, (CANVAS.1 * SCALE) as i32)?;
        let shot = quick_annotate::flatten(&shot_img, &annotations())?;
        let thumb = pixbuf_of(&shot)?;
        let (tw, th) = toast::thumb_size(thumb.width(), thumb.height());
        let (tw, th) = (f64::from(tw), f64::from(th));

        let w = 1120.0;
        let row1 = 40.0;
        let (tip_title, tip_desc) = ("Camera bubble", "Click to toggle · right-click for devices");
        let (tip_w, tip_h) = tip_size(tip_title, tip_desc)?;
        let tip_y = row1 + H + 8.0;
        let row2 = tip_y + tip_h + 16.0;
        let row3 = row2 + H + 20.0;
        let qa_y = row3 + H + 32.0;
        let thumb_y = qa_y + qa_height() + 32.0;
        let per_row = 14usize;
        let icon_rows = Icon::ALL.len().div_ceil(per_row) as f64;
        let icons_y = thumb_y + th + 32.0;
        let h = (icons_y + icon_rows * 58.0 + 20.0).ceil();

        let (pw, ph) = ((w * SCALE) as i32, (h * SCALE) as i32);
        let base = cairo::ImageSurface::create(cairo::Format::ARgb32, pw, ph)?;
        {
            let cr = cairo::Context::new(&base)?;
            cr.scale(SCALE, SCALE);
            backdrop(&cr, w, h, theme)?;
        }
        let out = cairo::ImageSurface::create(cairo::Format::ARgb32, pw, ph)?;
        {
            let cr = cairo::Context::new(&out)?;
            cr.set_source_surface(&base, 0.0, 0.0)?;
            cr.paint()?;
            cr.scale(SCALE, SCALE);

            let iw = idle_width()?;
            let ix = ((w - iw) * 0.5).round();
            let resting = Idle {
                hover_btn: Some(2),
                ear_close: true,
                ..AT_REST
            };
            pill_layer(&cr, &base, ix, row1, iw, |c| idle_pill(c, theme, resting))?;
            let cam_mid = ix + idle_toggle_x(2)? + BTN * 0.5;
            let tip_x = (cam_mid - tip_w * 0.5).round();
            layer(
                &cr,
                &base,
                (tip_x, tip_y, tip_w, tip_h),
                (10.0, 10.0),
                |c| tooltip(c, theme, tip_title, tip_desc),
            )?;
            let monitor = Idle {
                source: 2,
                hover_cta: true,
                mic: false,
                cam: true,
                ..AT_REST
            };
            pill_layer(&cr, &base, ix, row2, iw, |c| idle_pill(c, theme, monitor))?;
            let cw = compact_width()?;
            let rw = rec_width()?;
            let row = cw + 40.0 + rw;
            let cx = ((w - row) * 0.5).round();
            pill_layer(&cr, &base, cx, row3, cw, |c| compact_pill(c, theme))?;
            pill_layer(&cr, &base, cx + cw + 40.0, row3, rw, |c| rec_pill(c, theme))?;

            let qx = ((w - QA_W) * 0.5).round();
            layer(
                &cr,
                &base,
                (qx, qa_y, QA_W, qa_height()),
                (22.0, 22.0),
                |c| quick_annotate_frame(c, theme, &shot),
            )?;

            let gap = 40.0;
            let tx = ((w - (2.0 * tw + gap)) * 0.5).round();
            for (n, hovered) in [false, true].into_iter().enumerate() {
                let x = tx + n as f64 * (tw + gap);
                layer(
                    &cr,
                    &base,
                    (x, thumb_y, tw, th),
                    (toast::THUMB_RADIUS, toast::THUMB_RADIUS),
                    |c| thumbnail(c, theme, &thumb, hovered),
                )?;
            }

            let sw = per_row as f64 * 32.0 + 16.0;
            let sx = ((w - sw) * 0.5).round();
            for (r, icons) in Icon::ALL.chunks(per_row).enumerate() {
                let y = icons_y + r as f64 * 58.0;
                layer(&cr, &base, (sx, y, sw, 46.0), (14.0, 14.0), |c| {
                    glass::draw_glass_panel(c, sw, 46.0, 14.0, theme)?;
                    for (n, icon) in icons.iter().enumerate() {
                        icon_at(
                            c,
                            *icon,
                            8.0 + n as f64 * 32.0 + 7.0,
                            14.0,
                            ink(theme).icon,
                            None,
                        )?;
                    }
                    Ok(())
                })?;
            }
        }
        out.flush();
        let mut file = fs::File::create(path)?;
        out.write_to_png(&mut file)?;
        Ok((pw, ph))
    }

    fn proof_dir() -> PathBuf {
        std::env::var_os("REAPER_PROOF_DIR").map_or_else(std::env::temp_dir, PathBuf::from)
    }

    #[test]
    fn renders_light_and_dark_visual_proofs() -> Res {
        for (theme, name) in [(GlassTheme::Light, "light"), (GlassTheme::Dark, "dark")] {
            let path = proof_dir().join(format!("reaper-pill-v3-{name}.png"));
            let size = render(theme, &path)?;
            let mut file = fs::File::open(&path)?;
            let img = cairo::ImageSurface::create_from_png(&mut file)?;
            assert_eq!((img.width(), img.height()), size);
        }
        Ok(())
    }

    #[test]
    fn compact_pill_is_a_tucked_micro_capsule() -> Res {
        let compact = compact_width()?;
        assert!(
            (140.0..=175.0).contains(&compact),
            "compact pill is {compact}px"
        );
        assert!(compact < idle_width()? * 0.4);
        Ok(())
    }

    #[test]
    fn pill_layers_are_clear_outside_their_silhouettes() -> Res {
        type Painter = fn(&cairo::Context, GlassTheme) -> Res;
        let painters: [(Painter, f64); 3] = [
            (|c, t| idle_pill(c, t, AT_REST), idle_width()?),
            (compact_pill, compact_width()?),
            (rec_pill, rec_width()?),
        ];
        for theme in [GlassTheme::Light, GlassTheme::Dark] {
            for (paint, w) in painters {
                let mut s =
                    cairo::ImageSurface::create(cairo::Format::ARgb32, w.ceil() as i32, H as i32)?;
                {
                    let cr = cairo::Context::new(&s)?;
                    paint(&cr, theme)?;
                }
                s.flush();
                let stride = s.stride() as usize;
                let last = w.ceil() as usize - 1;
                let data = s.data()?;
                for (x, y) in [
                    (0, 0),
                    (last, 0),
                    (0, 43),
                    (last, 43),
                    (1, 2),
                    (last - 3, 3),
                ] {
                    assert_eq!(data[y * stride + x * 4 + 3], 0, "{theme:?} {w} ({x},{y})");
                }
            }
        }
        Ok(())
    }
}
