use crate::hypr::{
    active_window, cursor_position, find_window_by_address, focused_monitor, list_monitors,
    list_visible_windows, HyprClient, HyprMonitor, Rect,
};
use crate::keystroke_privacy::{keep_keystroke, FocusedWindow};
use crate::project::{
    exports_dir, media_dir, new_id, now_iso, projects_dir, save_project, save_project_cas,
    write_file_durable, BackdropConfig, CaptionStyle, FrameStyle, MonitorSwitch, MonitorTrack,
    ReaperProject, ScreenshotProject, VideoProject, VideoTrimRange, WebcamConfig,
};
use crate::telemetry::{
    generate_auto_zooms, CursorSample, KeystrokeEvent, PauseAcknowledgement, SurfaceTracker,
    TelemetrySidecar,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CaptureMode {
    Screenshot,
    Video,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CaptureSource {
    Region,
    Window,
    Screen,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureCapabilities {
    pub has_grim: bool,
    pub has_slurp: bool,
    pub has_gsr: bool,
    pub has_ffmpeg: bool,
    pub has_wl_copy: bool,
    pub has_nvenc: bool,
    pub has_av1: bool,
    pub monitors: Vec<String>,
    pub bridge_connected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub label: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AudioInventory {
    pub outputs: Vec<AudioDeviceInfo>,
    pub inputs: Vec<AudioDeviceInfo>,
    pub apps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenshotOptions {
    pub source: CaptureSource,
    #[serde(default)]
    pub display: Option<String>,
    #[serde(default)]
    pub window_address: Option<String>,
    #[serde(default)]
    pub copy_raw: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordStartOptions {
    pub source: CaptureSource,
    #[serde(default = "default_fps")]
    pub fps: u32,
    #[serde(default = "default_audio")]
    pub audio: String,
    #[serde(default = "default_preset")]
    pub preset: String,
    #[serde(default)]
    pub display: Option<String>,
    #[serde(default)]
    pub window_address: Option<String>,
    #[serde(default)]
    pub region: Option<Rect>,
    #[serde(default = "default_true")]
    pub track_cursor: bool,
    #[serde(default = "default_true")]
    pub auto_zoom: bool,
    #[serde(default)]
    pub webcam_enabled: bool,
    #[serde(default)]
    pub system_audio_device: Option<String>,
    #[serde(default)]
    pub mic_audio_device: Option<String>,
    #[serde(default)]
    pub app_audio: Option<String>,
    #[serde(default)]
    pub camera_device: Option<String>,
    #[serde(default)]
    pub follow_monitor: bool,
    #[serde(default)]
    pub use_portal: bool,
    /// Set by `reaper-overlay` when it has already hidden pins / parked the pill and settled.
    #[serde(default)]
    pub overlay_managed: bool,
}

fn default_fps() -> u32 {
    60
}

/// The frame rate a take records at and its project says it has: 24 to 240, 60 when
/// unset. Every recorder argument and the saved project read it from here.
pub fn normalize_fps(fps: u32) -> u32 {
    if fps == 0 {
        default_fps()
    } else {
        fps.clamp(24, 240)
    }
}
fn default_audio() -> String {
    "system".into()
}
fn default_preset() -> String {
    "share".into()
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayOptions {
    #[serde(default = "default_replay_secs")]
    pub seconds: u32,
    #[serde(default = "default_fps")]
    pub fps: u32,
    #[serde(default = "default_audio")]
    pub audio: String,
    #[serde(default = "default_preset")]
    pub preset: String,
    #[serde(default)]
    pub display: Option<String>,
}

fn default_replay_secs() -> u32 {
    60
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RecordingStatus {
    pub recording: bool,
    pub paused: bool,
    pub replay_active: bool,
    #[serde(default)]
    pub phase: String,
    pub elapsed_ms: u64,
    pub active_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_connector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<RecordingNotice>,
    pub source: Option<CaptureSource>,
    pub fps: u32,
    pub preset: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingNotice {
    DiskSpace,
    RecorderExited,
    Sleep,
    SaveFailed,
}

/// The take journal: written before any recorder starts and rewritten whenever a track
/// or camera segment appears, so recovery can salvage every track of a crashed take.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ActiveRecordingSidecar {
    project_id: String,
    video_path: PathBuf,
    telemetry_path: PathBuf,
    ipc_socket: PathBuf,
    pid: u32,
    fps: u32,
    width: u32,
    height: u32,
    cursor_baked_in: bool,
    audio_tracks: Vec<String>,
    created_at: String,
    #[serde(default)]
    started_realtime_us: u64,
    #[serde(default)]
    identity: Option<ProcessIdentity>,
    #[serde(default)]
    bridge: Option<ProcessIdentity>,
    #[serde(default)]
    primary_track: Option<MonitorTrack>,
    #[serde(default)]
    extra_monitors: Vec<JournalMonitor>,
    #[serde(default)]
    camera: Option<crate::camera_rec::CameraJournal>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JournalMonitor {
    track: MonitorTrack,
    identity: Option<ProcessIdentity>,
}

/// A process as it was when the journal was written: PID reuse, a reboot or another
/// program never match it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct ProcessIdentity {
    pid: u32,
    start_ticks: u64,
    boot_id: u128,
}

impl ProcessIdentity {
    fn of(pid: u32) -> Option<Self> {
        Some(Self {
            pid,
            start_ticks: process_start_ticks(pid)?,
            boot_id: boot_id()?,
        })
    }

    fn alive(&self) -> bool {
        Self::of(self.pid).as_ref() == Some(self)
    }
}

fn process_start_ticks(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(") ")?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

fn boot_id() -> Option<u128> {
    let raw = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    u128::from_str_radix(&raw.trim().replace('-', ""), 16).ok()
}

/// Whether the recorder a journal names still runs: by identity when the journal has
/// one, else (journals written before identities) by a gpu-screen-recorder command line.
fn journal_recorder_alive(pid: u32, identity: Option<&ProcessIdentity>) -> bool {
    match identity {
        Some(id) => id.alive(),
        None => pid != 0 && is_gsr_pid_alive(pid),
    }
}

#[derive(Debug, Clone)]
struct TimedCursorSample {
    realtime_us: u64,
    mono_us: u64,
    paused_offset_ms: u64,
    x: f64,
    y: f64,
    clicked: bool,
    button: Option<String>,
    monitor: Option<String>,
    shape: Option<String>,
}

pub fn normalize_cursor_shape(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "default" | "arrow" | "left_ptr" => Some("default"),
        "pointer" | "hand" | "hand2" | "grab" | "grabbing" => Some("pointer"),
        "ibeam" | "text" | "xterm" => Some("ibeam"),
        "dot" | "ring" | "spotlight" => Some("dot"),
        _ => None,
    }
}

pub fn infer_cursor_shape(window_class: &str, clicked: bool) -> &'static str {
    const TEXT_APPS: &[&str] = &[
        "kitty",
        "alacritty",
        "ghostty",
        "foot",
        "footclient",
        "wezterm",
        "konsole",
        "terminal",
        "xterm",
        "code",
        "codium",
        "vscodium",
        "cursor",
        "zed",
        "neovide",
        "obsidian",
        "kate",
        "sublime",
    ];
    let cls = window_class.trim().to_ascii_lowercase();
    let is_text_app = cls
        .split(['.', '-', '_', ' '])
        .any(|token| TEXT_APPS.contains(&token));
    if is_text_app {
        "ibeam"
    } else if clicked {
        "pointer"
    } else {
        "default"
    }
}

#[derive(Debug, Clone)]
struct TimedKeystroke {
    realtime_us: u64,
    mono_us: u64,
    paused_offset_ms: u64,
    label: String,
}

#[derive(Debug, Clone)]
struct TimedMonitorSwitch {
    realtime_us: u64,
    mono_us: u64,
    paused_offset_ms: u64,
    from_monitor: String,
    to_monitor: String,
}

struct ExtraMonitorRecorder {
    name: String,
    rect: Rect,
    width: u32,
    height: u32,
    video_path: PathBuf,
    ipc_socket: PathBuf,
    log_path: PathBuf,
    child: Child,
    /// When its recorder died, on the take's clock ([`ActiveRecording::supervise`]).
    lost_at_ms: Option<u64>,
}

struct ActiveRecording {
    project_id: String,
    created_at: String,
    video_path: PathBuf,
    telemetry_path: PathBuf,
    log_path: PathBuf,
    marker: Arc<Mutex<RecordingMarker>>,
    sidecar_path: PathBuf,
    ipc_socket: PathBuf,
    child: Child,
    extra_monitors: Vec<ExtraMonitorRecorder>,
    primary_monitor_name: Option<String>,
    primary_monitor_rect: Rect,
    camera: Option<crate::camera_rec::CameraRecorder>,
    started_at: Instant,
    started_realtime_us: u64,
    paused_at: Option<Instant>,
    paused_total_ms: Arc<AtomicU64>,
    paused_flag: Arc<AtomicBool>,
    source: CaptureSource,
    fps: u32,
    preset: String,
    width: u32,
    height: u32,
    logical_bounds: Rect,
    auto_zoom: bool,
    webcam_enabled: bool,
    cursor_baked_in: bool,
    audio_tracks: Vec<String>,
    stop_telemetry: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<TimedCursorSample>>>,
    keystrokes: Arc<Mutex<Vec<TimedKeystroke>>>,
    monitor_switches: Arc<Mutex<Vec<TimedMonitorSwitch>>>,
    ipc_seq: AtomicU64,
    pause_acknowledgements: Vec<PauseAcknowledgement>,
    surface_tracker: SurfaceTracker,
    /// Set once every source has shown a frame ([`ActiveRecording::sources_live`]).
    live: AtomicBool,
    /// The microphone this take records by node name; `None` for the default input.
    mic_device: Option<String>,
}

fn marker_project_id(contents: &str) -> &str {
    contents
        .lines()
        .next()
        .unwrap_or("")
        .split('\t')
        .next()
        .unwrap_or("")
        .trim()
}

/// Launches an internal child process under Linux `PR_SET_PDEATHSIG=SIGTERM` via `setpriv`
/// (zero `unsafe`), so even a `SIGKILL` of the parent never strands background encoders or
/// recorders as orphans.
pub fn pdeathsig_command(program: &str) -> Command {
    if Path::new("/usr/bin/setpriv").is_file() {
        let mut cmd = Command::new("/usr/bin/setpriv");
        cmd.args(["--pdeathsig=TERM", "--", program]);
        cmd
    } else {
        Command::new(program)
    }
}

/// [`pdeathsig_command`] for a program that writes its files straight into the person's
/// folders (the replay buffer's clips): it runs under `umask` (the session's, from
/// [`crate::user_file::session_umask`]) rather than the bridge's private one.
pub fn pdeathsig_command_with_umask(program: &str, umask: u32) -> Command {
    let mut cmd = pdeathsig_command("sh");
    cmd.args([
        "-c",
        r#"umask "$1" && shift && exec "$@""#,
        "sh",
        &format!("{:04o}", umask & 0o777),
        program,
    ]);
    cmd
}

impl Drop for ActiveRecording {
    fn drop(&mut self) {
        let any_alive = child_running(&mut self.child)
            || self.camera.as_mut().is_some_and(|c| c.is_running())
            || self
                .extra_monitors
                .iter_mut()
                .any(|monitor| child_running(&mut monitor.child));
        if any_alive {
            self.stop_children(false);
        } else {
            self.stop_telemetry.store(true, Ordering::Relaxed);
        }
        let mut marker = lock_unpoison(&self.marker);
        marker.closed = true;
        clear_marker_if_matches(&marker.path, &self.project_id);
    }
}

fn reaper_runtime_dir() -> PathBuf {
    let base = std::env::var("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| crate::project::data_dir());
    let dir = base.join("reaper");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn recording_marker_path() -> PathBuf {
    reaper_runtime_dir().join("recording.active")
}

pub fn recording_saved_marker_path() -> PathBuf {
    reaper_runtime_dir().join("recording.saved")
}

pub fn state_json_path() -> PathBuf {
    reaper_runtime_dir().join("state.json")
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContractRecordingV1 {
    pub id: String,
    pub pid: u32,
    pub start_ticks: u64,
    pub boot_id: String,
    pub started_at: f64,
    pub paused_total_ms: u64,
    pub paused_at: Option<f64>,
    pub mode: String,
    pub target: String,
    pub screens: Vec<String>,
    pub phase: String,
    pub keystrokes: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContractLastSavedV1 {
    pub id: String,
    pub path: String,
    pub title: String,
    pub duration_ms: u64,
    pub at: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContractStateV1 {
    pub v: u32,
    pub recording: Option<ContractRecordingV1>,
    pub last_saved: Option<ContractLastSavedV1>,
}

impl ContractStateV1 {
    pub fn parse_v1(raw: &str) -> Result<Self, String> {
        let parsed: Self = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        if parsed.v != 1 {
            return Err(format!("unsupported reaper contract version {}", parsed.v));
        }
        Ok(parsed)
    }

    pub fn is_recording_live(&self) -> bool {
        let Some(rec) = self.recording.as_ref() else {
            return false;
        };
        if !rec.boot_id.is_empty() && kernel_boot_id().as_deref() != Some(rec.boot_id.as_str()) {
            return false;
        }
        match proc_start_ticks(rec.pid) {
            Some(ticks) if rec.start_ticks > 0 => ticks == rec.start_ticks,
            Some(_) => true,
            None => false,
        }
    }
}

fn state_path_for_marker(marker_path: &Path) -> PathBuf {
    marker_path
        .parent()
        .map_or_else(state_json_path, |p| p.join("state.json"))
}

fn proc_start_ticks(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, rest) = stat.rsplit_once(") ")?;
    let mut fields = rest.split_whitespace();
    let state = fields.next()?;
    if matches!(state, "Z" | "X") {
        return None;
    }
    fields.nth(18)?.parse::<u64>().ok()
}

fn kernel_boot_id() -> Option<String> {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn read_existing_last_saved(path: &Path) -> Option<ContractLastSavedV1> {
    let raw = fs::read_to_string(path).ok()?;
    ContractStateV1::parse_v1(&raw).ok()?.last_saved
}

fn write_contract_state(path: &Path, state: &ContractStateV1) {
    if let Ok(bytes) = serde_json::to_vec_pretty(state) {
        let _ = write_file_durable(path, &bytes);
    }
}

struct RecordingMarker {
    path: PathBuf,
    id: String,
    since: u64,
    target: String,
    pid: u32,
    paused_total_ms: u64,
    connector: String,
    mode: &'static str,
    paused_since: Option<u64>,
    stopping: bool,
    closed: bool,
}

impl RecordingMarker {
    fn publish(&self) {
        if self.closed {
            return;
        }
        let sanitize = |value: &str| {
            value
                .chars()
                .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
                .collect::<String>()
        };
        let epoch = |time: u64| format!("{}.{:06}", time / 1_000_000, time % 1_000_000);
        let phase = if self.stopping {
            "stopping"
        } else if self.paused_since.is_some() {
            "paused"
        } else {
            "recording"
        };
        let line = format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            self.id,
            epoch(self.since),
            sanitize(&self.target),
            self.pid,
            u8::from(self.paused_since.is_some()),
            self.paused_total_ms,
            sanitize(&self.connector),
            self.mode,
            self.paused_since.map_or_else(|| "0".to_owned(), epoch),
            phase,
        );
        if let Err(error) = write_file_durable(&self.path, line.as_bytes()) {
            eprintln!("reaper: cannot publish recording state: {error}");
        }
        let state_path = state_path_for_marker(&self.path);
        let screens: Vec<String> = self
            .connector
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let state = ContractStateV1 {
            v: 1,
            recording: Some(ContractRecordingV1 {
                id: self.id.clone(),
                pid: self.pid,
                start_ticks: proc_start_ticks(self.pid).unwrap_or(0),
                boot_id: kernel_boot_id().unwrap_or_default(),
                started_at: self.since as f64 / 1_000_000.0,
                paused_total_ms: self.paused_total_ms,
                paused_at: self.paused_since.map(|t| t as f64 / 1_000_000.0),
                mode: self.mode.to_owned(),
                target: sanitize(&self.target),
                screens,
                phase: phase.to_owned(),
                keystrokes: true,
            }),
            last_saved: read_existing_last_saved(&state_path),
        };
        write_contract_state(&state_path, &state);
    }
    fn switch(&mut self, name: &str, switches: &Mutex<Vec<TimedMonitorSwitch>>) {
        if self.mode != "follow"
            || self.closed
            || self.stopping
            || self.paused_since.is_some()
            || self.connector == name
        {
            return;
        }
        let previous = std::mem::replace(&mut self.connector, name.to_owned());
        lock_unpoison(switches).push(TimedMonitorSwitch {
            realtime_us: now_realtime_us(),
            mono_us: now_mono_us(),
            paused_offset_ms: self.paused_total_ms,
            from_monitor: previous,
            to_monitor: name.to_owned(),
        });
        self.publish();
    }
}

/// `CLOCK_MONOTONIC`, the clock of gpu-screen-recorder's first-frame stamp: unlike the
/// wall clock it never steps, so events keep their place in the video across NTP or a
/// clock change.
fn now_mono_us() -> u64 {
    let ts = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(ts.tv_sec).unwrap_or(0) * 1_000_000
        + u64::try_from(ts.tv_nsec).unwrap_or(0) / 1000
}

/// Where a take's clock starts: the primary's first frame on the monotonic clock when
/// gsr stamped it, else the wall-clock start.
#[derive(Clone, Copy)]
struct TakeAnchor {
    realtime_us: u64,
    mono_us: Option<u64>,
}

impl TakeAnchor {
    fn since_ms(self, realtime_us: u64, mono_us: u64) -> u64 {
        match self.mono_us {
            Some(first) if mono_us > 0 => mono_us.saturating_sub(first) / 1000,
            _ => realtime_us.saturating_sub(self.realtime_us) / 1000,
        }
    }
}

/// A take's id and its journal, created exclusively before anything else is written, so
/// two starts (or two bridges on one data folder) never share a take's files. Until
/// [`TakeClaim::keep`] the empty journal is removed when the start gives up.
struct TakeClaim {
    id: String,
    journal: PathBuf,
    kept: bool,
}

impl TakeClaim {
    fn new(mdir: &Path) -> Result<Self, String> {
        use std::os::unix::fs::OpenOptionsExt;
        for _ in 0..8 {
            let id = new_id("vid");
            if fs::symlink_metadata(mdir.join(format!("{id}.mp4"))).is_ok() {
                continue;
            }
            let journal = mdir.join(format!("{id}.active.json"));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&journal)
            {
                Ok(_) => {
                    return Ok(Self {
                        id,
                        journal,
                        kept: false,
                    })
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("cannot start the take: {e}")),
            }
        }
        Err("cannot start the take: no free take name".into())
    }

    fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for TakeClaim {
    fn drop(&mut self) {
        if !self.kept && fs::metadata(&self.journal).is_ok_and(|m| m.len() == 0) {
            let _ = fs::remove_file(&self.journal);
        }
    }
}

/// The file-name stem of an extra monitor's track: its name with anything but ASCII
/// letters, digits, `-` and `_` replaced, numbered when two names come out the same.
fn monitor_file_stem(name: &str, used: &mut HashSet<String>) -> String {
    let base: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut stem = base.clone();
    let mut n = 2;
    while !used.insert(stem.clone()) {
        stem = format!("{base}-{n}");
        n += 1;
    }
    stem
}

/// A step after which what is on disk must recover whole. Under test, `REAPER_KILL_AT`
/// naming it ends the process there with SIGKILL, as a crash or power cut would.
#[inline]
fn commit_point(_step: &str) {
    #[cfg(test)]
    if std::env::var("REAPER_KILL_AT").is_ok_and(|at| at == _step) {
        let _ =
            rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::KILL);
    }
}

fn now_realtime_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

impl ActiveRecording {
    /// Rewrites the take journal from the recording's current tracks and segments.
    fn write_journal(&self) {
        let track = |name: &str, rect: Rect, w: u32, h: u32, path: &Path| MonitorTrack {
            name: name.to_string(),
            x: rect.x,
            y: rect.y,
            width: w,
            height: h,
            logical_width: Some(rect.width.max(2) as u32),
            logical_height: Some(rect.height.max(2) as u32),
            video_path: path.to_string_lossy().into_owned(),
            proxy_path: None,
            first_frame_offset_ms: None,
            lost_at_ms: None,
        };
        let journal = ActiveRecordingSidecar {
            project_id: self.project_id.clone(),
            video_path: self.video_path.clone(),
            telemetry_path: self.telemetry_path.clone(),
            ipc_socket: self.ipc_socket.clone(),
            pid: self.child.id(),
            fps: self.fps,
            width: self.width,
            height: self.height,
            cursor_baked_in: self.cursor_baked_in,
            audio_tracks: self.audio_tracks.clone(),
            created_at: self.created_at.clone(),
            started_realtime_us: self.started_realtime_us,
            identity: ProcessIdentity::of(self.child.id()),
            bridge: ProcessIdentity::of(std::process::id()),
            primary_track: self.primary_monitor_name.as_ref().map(|name| {
                track(
                    name,
                    self.primary_monitor_rect,
                    self.width,
                    self.height,
                    &self.video_path,
                )
            }),
            extra_monitors: self
                .extra_monitors
                .iter()
                .map(|em| JournalMonitor {
                    track: MonitorTrack {
                        lost_at_ms: em.lost_at_ms,
                        ..track(&em.name, em.rect, em.width, em.height, &em.video_path)
                    },
                    identity: ProcessIdentity::of(em.child.id()),
                })
                .collect(),
            camera: self
                .camera
                .as_ref()
                .map(crate::camera_rec::CameraRecorder::journal),
        };
        if let Ok(json) = serde_json::to_string_pretty(&journal) {
            if let Err(e) = write_file_durable(&self.sidecar_path, json.as_bytes()) {
                eprintln!("reaper: could not journal the take: {e}");
            }
        }
    }

    fn stop_children(&mut self, primary_exited: bool) {
        self.stop_telemetry.store(true, Ordering::Relaxed);
        {
            let mut marker = lock_unpoison(&self.marker);
            marker.stopping = true;
            marker.publish();
        }

        if !primary_exited {
            let id = self.next_ipc_id();
            request_gsr_stop(&mut self.child, &self.ipc_socket, Some(id));
        }
        if let Some(camera) = &mut self.camera {
            camera.stop();
        }
        for monitor in &mut self.extra_monitors {
            let ipc_id = if primary_exited {
                None
            } else {
                Some(self.ipc_seq.fetch_add(1, Ordering::Relaxed) + 1)
            };
            request_gsr_stop(&mut monitor.child, &monitor.ipc_socket, ipc_id);
        }

        for monitor in &mut self.extra_monitors {
            reap_child_while_writing(
                &mut monitor.child,
                &[&monitor.video_path],
                STOP_QUIET,
                STOP_CAP,
            );
            let _ = fs::remove_file(&monitor.ipc_socket);
            let _ = fs::remove_file(&monitor.log_path);
        }
        reap_child_while_writing(&mut self.child, &[&self.video_path], STOP_QUIET, STOP_CAP);
        let _ = fs::remove_file(&self.ipc_socket);
    }

    fn current_elapsed_ms(&self) -> u64 {
        let wall = self.started_at.elapsed().as_millis() as u64;
        let paused_done = self.paused_total_ms.load(Ordering::Relaxed);
        let paused_live = self
            .paused_at
            .map(|p| p.elapsed().as_millis() as u64)
            .unwrap_or(0);
        wall.saturating_sub(paused_done + paused_live)
    }

    /// Marks an extra monitor whose recorder died with the moment it did, and restarts a
    /// camera that stopped on its own; the take goes on, and the journal records what is
    /// missing.
    /// Returns true when the disk is down to [`DISK_FLOOR`] and the take must stop.
    fn supervise(&mut self) -> bool {
        if let Some(free) = self
            .video_path
            .parent()
            .and_then(free_bytes)
            .filter(|&f| f <= DISK_FLOOR)
        {
            eprintln!("reaper: {free} bytes free; stopping the take before the disk fills");
            return true;
        }
        let now = self.current_elapsed_ms();
        let mut changed = false;
        for em in &mut self.extra_monitors {
            if em.lost_at_ms.is_none() && em.child.try_wait().is_ok_and(|s| s.is_some()) {
                em.lost_at_ms = Some(now);
                let reason = fs::read_to_string(&em.log_path)
                    .ok()
                    .and_then(|log| {
                        log.lines()
                            .rev()
                            .find(|l| !l.trim().is_empty())
                            .map(str::to_string)
                    })
                    .unwrap_or_default();
                eprintln!(
                    "reaper: {} stopped recording at {now} ms: {reason}",
                    em.name
                );
                changed = true;
            }
        }
        if self.paused_at.is_none() {
            let paused_total = self.paused_total_ms.load(Ordering::Relaxed);
            if let Some(camera) = &mut self.camera {
                if camera.restart_if_dead(paused_total) {
                    eprintln!("reaper: the camera stopped at {now} ms and was restarted");
                    changed = true;
                }
            }
        }
        if changed {
            self.write_journal();
        }
        false
    }

    /// True once the screen has delivered its first frame and each extra monitor and the
    /// camera have too, or have had [`SECONDARY_FIRST_FRAME`] to. Until then the take is
    /// published as "starting".
    fn sources_live(&self) -> bool {
        if self.live.load(Ordering::Relaxed) {
            return true;
        }
        let shown = |video: &Path| parse_first_frame_ts(&first_frame_path(video)).is_some();
        let mut secondaries: Vec<bool> = self
            .extra_monitors
            .iter()
            .map(|em| shown(&em.video_path))
            .collect();
        secondaries.extend(self.camera.as_ref().map(|c| c.has_first_frame()));
        let live = first_frames_in(
            shown(&self.video_path),
            &secondaries,
            self.started_at.elapsed(),
        );
        if live {
            self.live.store(true, Ordering::Relaxed);
        }
        live
    }

    fn next_ipc_id(&self) -> u64 {
        self.ipc_seq.fetch_add(1, Ordering::Relaxed) + 1
    }
}

/// How long a camera or extra monitor may take to show its first frame before the take
/// is published as recording without waiting for it.
const SECONDARY_FIRST_FRAME: Duration = Duration::from_secs(5);

/// Whether a take is recording: the screen has shown a frame, and every secondary source
/// has too unless it has had `SECONDARY_FIRST_FRAME` since the start.
fn first_frames_in(screen: bool, secondaries: &[bool], since_start: Duration) -> bool {
    screen && (since_start >= SECONDARY_FIRST_FRAME || secondaries.iter().all(|&s| s))
}

fn child_running(child: &mut Child) -> bool {
    !child.try_wait().is_ok_and(|status| status.is_some())
}

fn send_signal(pid: u32, signal: rustix::process::Signal) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    let Some(pid) = rustix::process::Pid::from_raw(raw) else {
        return false;
    };
    rustix::process::kill_process(pid, signal).is_ok()
}

fn signal_child(child: &Child, signal: rustix::process::Signal) -> bool {
    send_signal(child.id(), signal)
}

fn request_gsr_stop(child: &mut Child, socket: &Path, ipc_id: Option<u64>) {
    if child_running(child)
        && !ipc_id.is_some_and(|id| {
            socket.exists()
                && send_gsr_ipc(socket, id, "stop", None, Duration::from_secs(5)).is_ok()
        })
    {
        signal_child(child, rustix::process::Signal::INT);
    }
}

#[cfg(test)]
pub(crate) fn stop_child_for_test(child: &Child) {
    signal_child(child, rustix::process::Signal::STOP);
}

pub(crate) fn interrupt_child(child: &Child) {
    signal_child(child, rustix::process::Signal::CONT);
    signal_child(child, rustix::process::Signal::INT);
}

pub(crate) fn reap_child(child: &mut Child, deadline: Instant) {
    while child_running(child) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        thread::sleep(remaining.min(Duration::from_millis(25)));
    }
}

/// How long a stopping recorder may go without writing before it is killed.
const STOP_QUIET: Duration = Duration::from_secs(5);
/// The longest a stopping recorder is waited for while it is still writing.
const STOP_CAP: Duration = Duration::from_secs(120);

/// Waits for a stopping `child` to exit. It is killed only once none of `files` has
/// changed (size or modification time) for `quiet`, or at `cap`, so a muxer still
/// finalizing a long take is never cut off.
pub(crate) fn reap_child_while_writing(
    child: &mut Child,
    files: &[&Path],
    quiet: Duration,
    cap: Duration,
) {
    let stamp = || -> Vec<Option<(u64, std::time::SystemTime)>> {
        files
            .iter()
            .map(|f| {
                fs::metadata(f)
                    .ok()
                    .and_then(|m| Some((m.len(), m.modified().ok()?)))
            })
            .collect()
    };
    let start = Instant::now();
    let (mut last, mut changed_at) = (stamp(), start);
    while child_running(child) {
        let now = Instant::now();
        let seen = stamp();
        if seen != last {
            (last, changed_at) = (seen, now);
        }
        if now.duration_since(start) >= cap || now.duration_since(changed_at) >= quiet {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

/// A take does not start with less free space than this.
const DISK_TO_START: u64 = 2 << 30;
/// A take stops itself, finalized, when free space falls to this.
const DISK_FLOOR: u64 = 512 << 20;

/// Free bytes this user can write on the filesystem holding `dir`; `None` when unknown.
fn free_bytes(dir: &Path) -> Option<u64> {
    let st = rustix::fs::statvfs(dir).ok()?;
    Some(st.f_bavail.saturating_mul(st.f_frsize))
}

struct ResetFlag<'a>(&'a AtomicBool);

impl Drop for ResetFlag<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

struct ActiveReplay {
    child: Child,
    ipc_socket: PathBuf,
    output_dir: PathBuf,
    ipc_seq: AtomicU64,
}

impl ActiveReplay {
    fn stop_and_reap(&mut self) {
        if child_running(&mut self.child) {
            let seq = self.ipc_seq.fetch_add(1, Ordering::Relaxed) + 1;
            let ipc_ok = self.ipc_socket.exists()
                && send_gsr_ipc(&self.ipc_socket, seq, "stop", None, Duration::from_secs(3))
                    .is_ok();
            if !ipc_ok {
                signal_child(&self.child, rustix::process::Signal::INT);
            }
            reap_child(
                &mut self.child,
                Instant::now() + Duration::from_millis(1500),
            );
        }
        let _ = fs::remove_file(&self.ipc_socket);
    }
}

impl Drop for ActiveReplay {
    fn drop(&mut self) {
        self.stop_and_reap();
    }
}

type CatalogCallback = Arc<dyn Fn() + Send + Sync>;

pub struct RecorderController {
    starting: AtomicBool,
    stopping: AtomicBool,
    active: Mutex<Option<ActiveRecording>>,
    notice: Mutex<Option<RecordingNotice>>,
    replay: Mutex<Option<ActiveReplay>>,
    on_catalog_change: Mutex<Option<CatalogCallback>>,
}

impl Default for RecorderController {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn lock_unpoison<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Debug, Clone, Deserialize)]
struct GsrIpcReply {
    result: String,
    #[serde(default)]
    data: Option<serde_json::Value>,
}

fn send_gsr_ipc(
    sock_path: &Path,
    id: u64,
    name: &str,
    data: Option<serde_json::Value>,
    timeout: Duration,
) -> Result<GsrIpcReply, String> {
    let mut stream =
        UnixStream::connect(sock_path).map_err(|e| format!("gsr ipc connect failed: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let payload = match data {
        Some(d) => serde_json::json!({ "id": id, "name": name, "data": d }),
        None => serde_json::json!({ "id": id, "name": name }),
    };
    let line = format!("{payload}\n");
    stream
        .write_all(line.as_bytes())
        .map_err(|e| format!("gsr ipc write failed: {e}"))?;
    let mut reader = BufReader::new(stream);
    let mut resp = String::new();
    reader
        .read_line(&mut resp)
        .map_err(|e| format!("gsr ipc read failed: {e}"))?;
    let parsed: GsrIpcReply =
        serde_json::from_str(resp.trim()).map_err(|e| format!("gsr ipc bad json: {e}"))?;
    if parsed.result != "ok" {
        let msg = parsed
            .data
            .as_ref()
            .and_then(|v| v.as_str())
            .unwrap_or("gsr ipc error");
        return Err(msg.to_string());
    }
    Ok(parsed)
}

fn confirm_recording_pause(
    socket: &Path,
    id: u64,
    connector: &str,
    paused: bool,
    timeout: Duration,
) -> Result<PauseAcknowledgement, String> {
    let requested_realtime_us = now_realtime_us();
    let request = || {
        send_gsr_ipc(
            socket,
            id,
            "set-paused",
            Some(serde_json::json!(paused)),
            timeout,
        )
    };
    let reply = request().or_else(|_| request())?;
    Ok(PauseAcknowledgement {
        connector: connector.to_owned(),
        paused,
        requested_realtime_us,
        acknowledged_realtime_us: now_realtime_us(),
        effective_realtime_us: reply
            .data
            .and_then(|details| details.get("effective_realtime_us")?.as_u64()),
    })
}

fn pause_transition_time(
    primary: Option<&PauseAcknowledgement>,
    now: Instant,
    realtime_us: u64,
) -> (Instant, u64) {
    let effective = primary.and_then(|ack| {
        let stamp = ack.effective_realtime_us?;
        (ack.requested_realtime_us..=ack.acknowledged_realtime_us)
            .contains(&stamp)
            .then_some(stamp)
    });
    effective
        .and_then(|stamp| {
            let lag = Duration::from_micros(realtime_us.checked_sub(stamp)?);
            Some((now.checked_sub(lag)?, stamp))
        })
        .unwrap_or((now, realtime_us))
}

fn first_frame_path(video_path: &Path) -> PathBuf {
    let mut path = OsString::from(video_path.as_os_str());
    path.push(".ts");
    path.into()
}

fn first_frame_offset_ms(
    primary: Option<(u64, u64)>,
    secondary: Option<(u64, u64)>,
) -> Option<i64> {
    let delta_us = i128::from(secondary?.0) - i128::from(primary?.0);
    i64::try_from(delta_us / 1000).ok()
}

pub fn parse_first_frame_ts(path: &Path) -> Option<(u64, u64)> {
    let raw = fs::read_to_string(path).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("monotonic") {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let mono = parts.next()?.parse::<u64>().ok()?;
        let real = parts.next()?.parse::<u64>().ok()?;
        return Some((mono, real));
    }
    None
}

pub fn is_software_cursor_active() -> bool {
    crate::hypr::get_option_json("cursor:no_hardware_cursors")
        .and_then(|v| v.get("int").and_then(|n| n.as_i64()))
        .is_some_and(|n| n == 1)
}

/// Finds a non-NVIDIA VA-API render node (`/dev/dri/renderD*`) and the matching
/// child-scoped `LIBVA_DRIVER_NAME` override so Intel/AMD VA-API works even on
/// hybrid laptops whose desktop session exports `LIBVA_DRIVER_NAME=nvidia`.
pub fn find_vaapi_render_node() -> Option<(PathBuf, Option<&'static str>)> {
    let mut nodes: Vec<PathBuf> = fs::read_dir("/dev/dri")
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("renderD"))
        })
        .collect();
    nodes.sort();
    for node in nodes {
        let Some(name) = node.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let vendor =
            fs::read_to_string(format!("/sys/class/drm/{name}/device/vendor")).unwrap_or_default();
        match vendor.trim().to_ascii_lowercase().as_str() {
            "0x8086" => return Some((node, Some("iHD"))),
            "0x1002" => return Some((node, Some("radeonsi"))),
            "0x10de" => continue,
            _ => return Some((node, None)),
        }
    }
    None
}

fn pactl_device_roles() -> (HashSet<String>, HashSet<String>) {
    let mut outputs = HashSet::new();
    let mut inputs = HashSet::new();
    if let Ok(out) = Command::new("pactl")
        .args(["list", "sinks", "short"])
        .output()
    {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some(name) = line.split_whitespace().nth(1) {
                    outputs.insert(name.to_string());
                    outputs.insert(format!("{name}.monitor"));
                }
            }
        }
    }
    if let Ok(out) = Command::new("pactl")
        .args(["list", "sources", "short"])
        .output()
    {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some(name) = line.split_whitespace().nth(1) {
                    if name.ends_with(".monitor") {
                        outputs.insert(name.to_string());
                    } else {
                        inputs.insert(name.to_string());
                    }
                }
            }
        }
    }
    (outputs, inputs)
}

pub fn classify_audio_device_is_output(
    id: &str,
    known_outputs: &HashSet<String>,
    known_inputs: &HashSet<String>,
) -> bool {
    if id == "default_output" || id.ends_with(".monitor") {
        return true;
    }
    if id == "default_input" {
        return false;
    }
    if known_outputs.contains(id) {
        return true;
    }
    if known_inputs.contains(id) {
        return false;
    }
    id.starts_with("alsa_output.")
        || id.starts_with("bluez_output.")
        || id.starts_with("easyeffects_sink")
}

pub fn list_audio_inventory() -> AudioInventory {
    let mut inv = AudioInventory::default();
    let (known_outputs, known_inputs) = pactl_device_roles();
    if let Ok(out) = Command::new("gpu-screen-recorder")
        .arg("--list-audio-devices")
        .output()
    {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let Some((id, label)) = line.trim().split_once('|') else {
                    continue;
                };
                if id.is_empty() {
                    continue;
                }
                let is_output = classify_audio_device_is_output(id, &known_outputs, &known_inputs);
                let info = AudioDeviceInfo {
                    id: id.to_string(),
                    label: label.to_string(),
                    kind: if is_output { "output" } else { "input" }.into(),
                };
                if is_output {
                    inv.outputs.push(info);
                } else {
                    inv.inputs.push(info);
                }
            }
        }
    }
    if let Ok(out) = Command::new("gpu-screen-recorder")
        .arg("--list-application-audio")
        .output()
    {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let app = line.trim();
                if !app.is_empty() {
                    inv.apps.push(app.to_string());
                }
            }
        }
    }
    inv
}

fn validate_and_select_audio(
    opts: &mut RecordStartOptions,
    inv: &AudioInventory,
) -> Result<(), String> {
    let needs_sys = matches!(opts.audio.as_str(), "system" | "both");
    let needs_mic = matches!(opts.audio.as_str(), "mic" | "both");

    if needs_sys && opts.app_audio.as_deref().unwrap_or("").is_empty() {
        if let Some(sys_id) = opts
            .system_audio_device
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            if sys_id != "default_output"
                && !inv.outputs.is_empty()
                && !inv.outputs.iter().any(|d| d.id == sys_id)
            {
                return Err(format!(
                    "selected system audio device '{sys_id}' is no longer available"
                ));
            }
        }
    }

    if needs_mic {
        if let Some(mic_id) = opts.mic_audio_device.as_deref().filter(|s| !s.is_empty()) {
            if mic_id != "default_input"
                && !inv.inputs.is_empty()
                && !inv.inputs.iter().any(|d| d.id == mic_id)
            {
                return Err(format!(
                    "selected microphone '{mic_id}' is no longer available"
                ));
            }
        } else {
            let default_is_bt = Command::new("pactl")
                .args(["get-default-source"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .is_some_and(|s| s.starts_with("bluez_input."));
            if default_is_bt {
                if let Some(local_mic) = inv.inputs.iter().find(|d| {
                    d.id != "default_input"
                        && !d.id.starts_with("bluez_input.")
                        && !d.id.ends_with(".monitor")
                }) {
                    opts.mic_audio_device = Some(local_mic.id.clone());
                }
            }
        }
    }
    Ok(())
}

fn probe_systemd_user_running() -> bool {
    let Ok(out) = Command::new("systemctl")
        .args(["--user", "is-system-running"])
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    let state = String::from_utf8_lossy(&out.stdout);
    matches!(state.trim(), "running" | "degraded")
}

/// Whether the user's service manager runs, so helpers can go in their own scope. A yes is
/// kept for the boot (see [`crate::probe_cache`]) while the manager's socket is still there;
/// a no is asked again, since the manager may still be starting.
pub fn is_systemd_user_active() -> bool {
    let manager_socket = std::env::var_os("XDG_RUNTIME_DIR")
        .map(|dir| Path::new(&dir).join("systemd").join("private"));
    let cache = crate::probe_cache::ProbeCache::open();
    if !manager_socket.is_some_and(|socket| socket.exists()) {
        cache.invalidate("systemd-user");
        return probe_systemd_user_running();
    }
    cache
        .get_or_probe_tool("systemd-user", "systemctl", || {
            probe_systemd_user_running().then_some(true)
        })
        .unwrap_or(false)
}

fn spawn_gsr_process(unit_name: &str, args: &[String], stderr_file: File) -> Result<Child, String> {
    if is_systemd_user_active() {
        let mut scoped = Command::new("systemd-run");
        scoped.args([
            "--user",
            "--scope",
            "--collect",
            "--quiet",
            &format!("--unit={unit_name}"),
            "--description=Reaper Screen Recording",
            "--",
        ]);
        if Path::new("/usr/bin/setpriv").is_file() {
            scoped.args(["/usr/bin/setpriv", "--pdeathsig=TERM", "--"]);
        }
        if let Ok(mut child) = scoped
            .arg("gpu-screen-recorder")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(
                stderr_file
                    .try_clone()
                    .map_err(|e| format!("clone stderr failed: {e}"))?,
            ))
            .spawn()
        {
            thread::sleep(Duration::from_millis(60));
            match child.try_wait() {
                Ok(None) => return Ok(child),
                Ok(Some(st)) if st.success() => return Ok(child),
                _ => {}
            }
        }
    }
    pdeathsig_command("gpu-screen-recorder")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_file))
        .spawn()
        .map_err(|e| format!("failed to start gpu-screen-recorder: {e}"))
}

fn hypr_socket2_path() -> Option<PathBuf> {
    let runtime = std::env::var("XDG_RUNTIME_DIR").ok()?;
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let path = PathBuf::from(runtime)
        .join("hypr")
        .join(sig)
        .join(".socket2.sock");
    path.exists().then_some(path)
}

fn monitor_for_point(monitors: &[(String, Rect)], px: f64, py: f64) -> Option<&(String, Rect)> {
    monitors
        .iter()
        .find(|(_, r)| {
            let bx = r.x as f64;
            let by = r.y as f64;
            let bw = r.width.max(1) as f64;
            let bh = r.height.max(1) as f64;
            px >= bx && px < bx + bw && py >= by && py < by + bh
        })
        .or_else(|| {
            monitors.iter().find(|(_, r)| {
                let bx = r.x as f64;
                let by = r.y as f64;
                let bw = r.width.max(1) as f64;
                let bh = r.height.max(1) as f64;
                px >= bx && px <= bx + bw && py >= by && py <= by + bh
            })
        })
}

#[allow(clippy::too_many_arguments)]
fn spawn_hypr_event_listener(
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    paused_total_ms: Arc<AtomicU64>,
    bounds: Rect,
    tracked_monitors: Vec<(String, Rect)>,
    marker: Arc<Mutex<RecordingMarker>>,
    track_cursor: bool,
    samples: Arc<Mutex<Vec<TimedCursorSample>>>,
    keystrokes: Arc<Mutex<Vec<TimedKeystroke>>>,
    monitor_switches: Arc<Mutex<Vec<TimedMonitorSwitch>>>,
    cursor_shape_state: Arc<Mutex<Option<String>>>,
) {
    let Some(sock_path) = hypr_socket2_path() else {
        return;
    };
    thread::spawn(move || {
        let mut focus = FocusedWindow::Unknown;
        while !stop.load(Ordering::Relaxed) {
            let Ok(stream) = UnixStream::connect(&sock_path) else {
                thread::sleep(Duration::from_millis(200));
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
            let mut reader = BufReader::new(stream);
            // A read that times out mid-line keeps what it read, and the next read finishes
            // the line, so the buffer is only emptied once a whole line has been taken.
            let mut line = String::new();
            while !stop.load(Ordering::Relaxed) {
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        let event = std::mem::take(&mut line);
                        if paused.load(Ordering::Relaxed) {
                            continue;
                        }
                        let trimmed = event.trim();
                        if let Some(rest) = trimmed.strip_prefix("focusedmon>>") {
                            if let Some(mon_name) = rest.split(',').next().map(str::trim) {
                                if !mon_name.is_empty()
                                    && tracked_monitors.iter().any(|(n, _)| n == mon_name)
                                {
                                    lock_unpoison(&marker).switch(mon_name, &monitor_switches);
                                }
                            }
                            continue;
                        }
                        if !track_cursor {
                            continue;
                        }
                        if let Some(win_info) = trimmed.strip_prefix("activewindow>>") {
                            focus = FocusedWindow::from_event(win_info);
                            let win_class = win_info.split(',').next().unwrap_or("");
                            let inferred = infer_cursor_shape(win_class, false);
                            if let Ok(mut cur) = cursor_shape_state.lock() {
                                *cur = Some(inferred.to_string());
                            }
                            continue;
                        }
                        let cursor_payload = trimmed
                            .strip_prefix("custom>>reapercursor:")
                            .or_else(|| trimmed.strip_prefix("reapercursor>>"));
                        if let Some(raw_shape) = cursor_payload {
                            if let Some(norm) = normalize_cursor_shape(raw_shape) {
                                if let Ok(mut cur) = cursor_shape_state.lock() {
                                    *cur = Some(norm.to_string());
                                }
                            }
                            continue;
                        }
                        let click_payload = trimmed
                            .strip_prefix("custom>>reaperclick:")
                            .or_else(|| trimmed.strip_prefix("reaperclick>>"));
                        let key_payload = trimmed
                            .strip_prefix("custom>>reaperkey:")
                            .or_else(|| trimmed.strip_prefix("reaperkey>>"));
                        if let Some(rest) = click_payload {
                            let parts: Vec<&str> = rest.split(',').collect();
                            let button = parts.first().copied().unwrap_or("left").to_string();
                            let pos = if parts.len() >= 3 {
                                parts[1]
                                    .parse::<f64>()
                                    .ok()
                                    .zip(parts[2].parse::<f64>().ok())
                            } else {
                                cursor_position()
                            };
                            if let Some((px, py)) = pos {
                                let (active_bounds, active_mon) = if tracked_monitors.len() > 1 {
                                    match monitor_for_point(&tracked_monitors, px, py) {
                                        Some((name, r)) => (*r, Some(name.clone())),
                                        None => continue,
                                    }
                                } else {
                                    (
                                        bounds,
                                        tracked_monitors.first().map(|(name, _)| name.clone()),
                                    )
                                };
                                let bx = active_bounds.x as f64;
                                let by = active_bounds.y as f64;
                                let bw = active_bounds.width.max(1) as f64;
                                let bh = active_bounds.height.max(1) as f64;
                                if px < bx || px > bx + bw || py < by || py > by + bh {
                                    continue;
                                }
                                let nx = ((px - bx) / bw).clamp(0.0, 1.0);
                                let ny = ((py - by) / bh).clamp(0.0, 1.0);
                                let shape = cursor_shape_state
                                    .lock()
                                    .ok()
                                    .and_then(|g| g.clone())
                                    .map(|s| {
                                        if s == "ibeam" {
                                            s
                                        } else {
                                            "pointer".to_string()
                                        }
                                    })
                                    .or_else(|| Some("pointer".to_string()));
                                if let Ok(mut list) = samples.lock() {
                                    list.push(TimedCursorSample {
                                        realtime_us: now_realtime_us(),
                                        mono_us: now_mono_us(),
                                        paused_offset_ms: paused_total_ms.load(Ordering::Relaxed),
                                        x: nx,
                                        y: ny,
                                        clicked: true,
                                        button: Some(button),
                                        monitor: active_mon,
                                        shape,
                                    });
                                }
                            }
                        } else if let Some(label) = key_payload {
                            let clean = label.trim();
                            if keep_keystroke(clean, &focus, || {
                                active_window().map(|w| (w.class, w.title))
                            }) {
                                if let Ok(mut list) = keystrokes.lock() {
                                    list.push(TimedKeystroke {
                                        realtime_us: now_realtime_us(),
                                        mono_us: now_mono_us(),
                                        paused_offset_ms: paused_total_ms.load(Ordering::Relaxed),
                                        label: clean.to_string(),
                                    });
                                }
                            }
                        }
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        continue;
                    }
                    Err(_) => break,
                }
            }
            if !stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(200));
            }
        }
    });
}

static BACKGROUND_JOBS: AtomicUsize = AtomicUsize::new(0);

struct BackgroundJob;

impl BackgroundJob {
    fn start() -> Self {
        BACKGROUND_JOBS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for BackgroundJob {
    fn drop(&mut self) {
        BACKGROUND_JOBS.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn background_jobs_running() -> usize {
    BACKGROUND_JOBS.load(Ordering::SeqCst)
}

/// The first executable called `name` on `PATH`.
fn find_on_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

/// The hardware encoders an ffmpeg build offers, with the binary they were read from.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct EncoderList {
    binary: String,
    size: u64,
    modified_ns: i128,
    nvenc: bool,
    av1: bool,
}

/// ffmpeg's encoders, read from `cache` while `bin` is the binary they came from, and
/// otherwise from `probe` (then saved to `cache`).
fn ffmpeg_encoders(
    cache: &Path,
    bin: &Path,
    probe: impl FnOnce(&Path) -> Option<String>,
) -> EncoderList {
    use std::os::unix::fs::MetadataExt;
    let Some(real) = fs::canonicalize(bin).ok() else {
        return EncoderList::default();
    };
    let Ok(meta) = fs::metadata(&real) else {
        return EncoderList::default();
    };
    let identity = EncoderList {
        binary: real.to_string_lossy().into_owned(),
        size: meta.len(),
        modified_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
        ..EncoderList::default()
    };
    let same_binary = |c: &EncoderList| {
        c.binary == identity.binary
            && c.size == identity.size
            && c.modified_ns == identity.modified_ns
    };
    if let Some(cached) = fs::read(cache)
        .ok()
        .and_then(|raw| serde_json::from_slice::<EncoderList>(&raw).ok())
        .filter(same_binary)
    {
        return cached;
    }
    let Some(list) = probe(&real) else {
        return EncoderList::default();
    };
    let found = EncoderList {
        nvenc: list.contains("hevc_nvenc") || list.contains("h264_nvenc"),
        av1: list.contains("av1_nvenc"),
        ..identity
    };
    if let Some(dir) = cache.parent() {
        if fs::create_dir_all(dir).is_ok() {
            if let Ok(json) = serde_json::to_vec(&found) {
                let _ = write_file_durable(cache, &json);
            }
        }
    }
    found
}

fn stop_orphaned_recorder(pid: u32, identity: Option<&ProcessIdentity>) {
    let signal = |sig: &str| {
        let _ = Command::new("kill")
            .args([sig, &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    };
    signal("-INT");
    let deadline = Instant::now() + Duration::from_secs(10);
    while journal_recorder_alive(pid, identity) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    if journal_recorder_alive(pid, identity) {
        signal("-KILL");
        let deadline = Instant::now() + Duration::from_secs(2);
        while journal_recorder_alive(pid, identity) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
    }
}

fn is_gsr_pid_alive(pid: u32) -> bool {
    let cmdline_path = PathBuf::from(format!("/proc/{pid}/cmdline"));
    let Ok(bytes) = fs::read(&cmdline_path) else {
        return false;
    };
    let text = String::from_utf8_lossy(&bytes);
    text.contains("gpu-screen-recorder")
}

fn clear_marker_if_matches(marker_path: &Path, project_id: &str) {
    if let Ok(contents) = fs::read_to_string(marker_path) {
        if marker_project_id(&contents) == project_id {
            let _ = fs::remove_file(marker_path);
        }
    }
    let state_path = state_path_for_marker(marker_path);
    if let Ok(raw) = fs::read_to_string(&state_path) {
        if let Ok(mut state) = ContractStateV1::parse_v1(&raw) {
            if state
                .recording
                .as_ref()
                .is_some_and(|rec| rec.id == project_id)
            {
                state.recording = None;
                write_contract_state(&state_path, &state);
            }
        }
    }
}

fn recover_orphaned_recordings_in(
    mdir: &Path,
    pdir: &Path,
    marker_path: &Path,
    spawn_jobs: bool,
    reclaim_live: bool,
) -> Vec<String> {
    let mut recovered = Vec::new();
    let Some(_root_lock) = try_lock_data_root(mdir) else {
        return recovered;
    };
    let Ok(entries) = fs::read_dir(mdir) else {
        return recovered;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_sidecar = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".active.json"));
        if !is_sidecar {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<ActiveRecordingSidecar>(&raw) else {
            quarantine_file(&path);
            continue;
        };
        if !stop_journal_recorders(&meta, reclaim_live) {
            continue;
        }
        if let Some(id) = recover_take(&meta, &path, pdir, marker_path, spawn_jobs) {
            recovered.push(id);
        }
    }
    if let Ok(contents) = fs::read_to_string(marker_path) {
        let fields: Vec<&str> = contents.lines().next().unwrap_or("").split('\t').collect();
        let pid_alive = fields
            .get(3)
            .and_then(|s| s.trim().parse::<u32>().ok())
            .is_some_and(is_gsr_pid_alive);
        if !pid_alive {
            let _ = fs::remove_file(marker_path);
        }
    }
    recovered
}

/// Holds the data root's recovery lock, so two bridges never salvage one take.
fn try_lock_data_root(mdir: &Path) -> Option<File> {
    let _ = fs::create_dir_all(mdir);
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(mdir.join(".recovery.lock"))
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

fn quarantine_file(path: &Path) {
    crate::camera_rec::quarantine(path);
}

/// Stops the journal's recorders if they still run and the bridge that started them is
/// gone; false when the take is still someone's live recording.
fn stop_journal_recorders(meta: &ActiveRecordingSidecar, reclaim_live: bool) -> bool {
    let mut live: Vec<(u32, Option<ProcessIdentity>)> = Vec::new();
    if journal_recorder_alive(meta.pid, meta.identity.as_ref()) {
        live.push((meta.pid, meta.identity));
    }
    for m in &meta.extra_monitors {
        if let Some(id) = m.identity.filter(ProcessIdentity::alive) {
            live.push((id.pid, Some(id)));
        }
    }
    if live.is_empty() {
        return true;
    }
    let owner_alive = meta
        .bridge
        .is_some_and(|b| b.pid != std::process::id() && b.alive());
    if !reclaim_live || owner_alive {
        return false;
    }
    for (pid, identity) in &live {
        if journal_recorder_alive(*pid, identity.as_ref()) {
            stop_orphaned_recorder(*pid, identity.as_ref());
        }
    }
    live.iter()
        .all(|(pid, identity)| !journal_recorder_alive(*pid, identity.as_ref()))
}

/// Salvages one crashed take into a new project. A project that already exists (the take
/// was committed before the crash) is never touched; only the journal is retired.
fn recover_take(
    meta: &ActiveRecordingSidecar,
    sidecar: &Path,
    pdir: &Path,
    marker_path: &Path,
    spawn_jobs: bool,
) -> Option<String> {
    let _ = fs::remove_file(&meta.ipc_socket);
    let ts_path = first_frame_path(&meta.video_path);
    let retire = || {
        let _ = fs::remove_file(sidecar);
        let _ = fs::remove_file(&ts_path);
        clear_marker_if_matches(marker_path, &meta.project_id);
    };
    if let Ok(ReaperProject::Video(existing)) = crate::project::load_project(pdir, &meta.project_id)
    {
        remove_uncommitted_camera_files(meta, &existing);
        retire();
        return None;
    }
    if crate::project::project_file(pdir, &meta.project_id).is_ok_and(|p| p.exists()) {
        retire();
        return None;
    }
    let has_video = fs::metadata(&meta.video_path).is_ok_and(|m| m.len() > 0);
    let salvaged = has_video
        .then(|| crate::camera_rec::salvage(&meta.video_path))
        .flatten()
        .and_then(|_| probe_video_metadata(&meta.video_path));
    let Some((w, h, dur_ms)) = salvaged else {
        if has_video {
            quarantine_file(&meta.video_path);
        }
        for m in &meta.extra_monitors {
            if Path::new(&m.track.video_path).is_file() {
                quarantine_file(Path::new(&m.track.video_path));
            }
        }
        if let Some(cam) = &meta.camera {
            for part in &cam.parts {
                if fs::metadata(&part.path).is_ok_and(|m| m.len() > 0) {
                    quarantine_file(&part.path);
                }
                let _ = fs::remove_file(&part.log);
            }
        }
        retire();
        return None;
    };
    commit_point("recovery-primary-salvaged");
    let first_frame = parse_first_frame_ts(&ts_path);
    let anchor = first_frame
        .map(|(_, real)| real)
        .unwrap_or(meta.started_realtime_us);
    let camera = meta
        .camera
        .clone()
        .filter(|_| anchor > 0)
        .and_then(|journal| crate::camera_rec::assemble_camera(journal, anchor, true));
    commit_point("recovery-camera-assembled");
    let mut monitor_tracks = Vec::new();
    for m in &meta.extra_monitors {
        let p = Path::new(&m.track.video_path);
        if !fs::metadata(p).is_ok_and(|md| md.len() > 0) {
            continue;
        }
        match crate::camera_rec::salvage(p).and_then(|_| probe_video_metadata(p)) {
            Some((mw, mh, _)) => monitor_tracks.push(MonitorTrack {
                width: mw,
                height: mh,
                ..m.track.clone()
            }),
            None => quarantine_file(p),
        }
    }
    commit_point("recovery-monitors-salvaged");
    if !monitor_tracks.is_empty() {
        if let Some(primary) = &meta.primary_track {
            monitor_tracks.insert(
                0,
                MonitorTrack {
                    width: w,
                    height: h,
                    ..primary.clone()
                },
            );
        }
    }
    let proj = VideoProject {
        id: meta.project_id.clone(),
        revision: 1,
        title: format!("Recovered Take {}", chrono::Local::now().format("%H:%M")),
        created_at: meta.created_at.clone(),
        video_path: meta.video_path.to_string_lossy().into_owned(),
        proxy_path: None,
        peaks_path: None,
        poster_path: None,
        webcam_path: camera
            .as_ref()
            .map(|c| c.path.to_string_lossy().into_owned()),
        camera_sync: camera.as_ref().map(|c| c.sync.clone()),
        telemetry_path: meta
            .telemetry_path
            .is_file()
            .then(|| meta.telemetry_path.to_string_lossy().into_owned()),
        webcam_offset_ms: None,
        preview_video: None,
        camera_parts: camera
            .as_ref()
            .map(|c| {
                c.pending_parts
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default(),
        cursor_baked_in: meta.cursor_baked_in,
        audio_tracks: meta.audio_tracks.clone(),
        first_frame_mono_us: first_frame.map(|(mono, _)| mono),
        width: w,
        height: h,
        fps: normalize_fps(meta.fps),
        duration_ms: dur_ms.max(500),
        backdrop: BackdropConfig::default(),
        frame: FrameStyle::default(),
        trim: VideoTrimRange {
            start_ms: 0,
            end_ms: dur_ms.max(500),
            cuts: Vec::new(),
            speed: 1.0,
            speed_ramps: Vec::new(),
        },
        zooms: Vec::new(),
        chapters: Vec::new(),
        transition: "cut".into(),
        smooth_cursor: true,
        click_ripples: true,
        show_keystrokes: false,
        cursor_scale: 1.15,
        cursor_style: "default".into(),
        captions: Vec::new(),
        show_captions: false,
        caption_style: CaptionStyle::default(),
        webcam: WebcamConfig {
            enabled: camera.is_some(),
            ..WebcamConfig::default()
        },
        audio_mix: reaper_audio::AudioMixConfig::default(),
        preview_audio_path: None,
        monitor_tracks,
        monitor_switches: Vec::new(),
        monitor_transition_ms: 320,
        telemetry: None,
        format: None,
        watermark: None,
        min_reader: 0,
        annotations: Vec::new(),
        extra: serde_json::Map::new(),
    };
    match crate::project::create_project(pdir, &ReaperProject::Video(proj.clone())) {
        Ok(true) => {
            commit_point("recovery-project-created");
            for leftover in camera.iter().flat_map(|c| &c.leftovers) {
                let _ = fs::remove_file(leftover);
            }
            commit_point("recovery-leftovers-removed");
            retire();
            if spawn_jobs {
                spawn_post_capture_jobs(proj.id.clone(), meta.video_path.clone(), None);
            }
            Some(proj.id)
        }
        Ok(false) => {
            retire();
            None
        }
        Err(e) => {
            eprintln!("reaper: could not save the recovered take: {e}");
            None
        }
    }
}

/// After a crash between the commit and the cleanup: removes the journal's camera parts
/// and logs the committed project doesn't use.
fn remove_uncommitted_camera_files(meta: &ActiveRecordingSidecar, committed: &VideoProject) {
    let Some(cam) = &meta.camera else {
        return;
    };
    let used: Vec<&str> = committed
        .webcam_path
        .iter()
        .chain(&committed.camera_parts)
        .map(String::as_str)
        .collect();
    for part in &cam.parts {
        let _ = fs::remove_file(&part.log);
        if !used.contains(&part.path.to_string_lossy().as_ref()) {
            let _ = fs::remove_file(&part.path);
        }
    }
}

fn cursor_is_baked_in(
    window_arg: &str,
    hw_cursor: Option<bool>,
    sw_fallback: impl FnOnce() -> bool,
) -> bool {
    if window_arg == "portal" {
        return false;
    }
    hw_cursor.map(|hw| !hw).unwrap_or_else(sw_fallback)
}

fn recording_portal_target(use_portal: bool, force_portal: bool) -> Option<&'static str> {
    (use_portal || force_portal).then_some("portal")
}

fn cursor_moved(last: Option<(f64, f64)>, x: f64, y: f64) -> bool {
    last.is_none_or(|(lx, ly)| (lx - x).hypot(ly - y) >= 0.0005)
}

impl RecorderController {
    pub fn new() -> Self {
        Self {
            starting: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            active: Mutex::new(None),
            notice: Mutex::new(None),
            replay: Mutex::new(None),
            on_catalog_change: Mutex::new(None),
        }
    }

    pub fn set_on_catalog_change(&self, cb: CatalogCallback) {
        *lock_unpoison(&self.on_catalog_change) = Some(cb);
    }

    fn catalog_callback(&self) -> Option<CatalogCallback> {
        lock_unpoison(&self.on_catalog_change).clone()
    }

    /// Starts building the packed camera preview of a take recorded before it existed.
    pub fn ensure_preview_video(&self, project_id: &str) -> bool {
        spawn_preview_video_job(project_id, self.catalog_callback())
    }

    pub fn recover_orphaned_recordings(&self) -> Vec<String> {
        recover_orphaned_recordings_in(
            &media_dir(),
            &projects_dir(),
            &recording_marker_path(),
            true,
            false,
        )
    }

    pub fn reclaim_orphaned_recordings(&self) -> Vec<String> {
        if lock_unpoison(&self.active).is_some() {
            return self.recover_orphaned_recordings();
        }
        recover_orphaned_recordings_in(
            &media_dir(),
            &projects_dir(),
            &recording_marker_path(),
            true,
            true,
        )
    }

    /// What this machine can do. Tools are looked up on `PATH` without starting anything,
    /// and ffmpeg's encoder list is remembered for as long as the ffmpeg binary is the same
    /// one, so opening the Studio starts no ffmpeg.
    pub fn capabilities(&self) -> CaptureCapabilities {
        let ffmpeg = find_on_path("ffmpeg");
        let cache = crate::project::data_dir()
            .join("cache")
            .join("ffmpeg-encoders.json");
        let encoders = ffmpeg
            .as_deref()
            .map(|bin| {
                ffmpeg_encoders(&cache, bin, |bin| {
                    Command::new(bin)
                        .args(["-hide_banner", "-encoders"])
                        .stdin(Stdio::null())
                        .stderr(Stdio::null())
                        .output()
                        .ok()
                        .filter(|o| o.status.success())
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                })
            })
            .unwrap_or_default();
        CaptureCapabilities {
            has_grim: find_on_path("grim").is_some(),
            has_slurp: find_on_path("slurp").is_some(),
            has_gsr: find_on_path("gpu-screen-recorder").is_some(),
            has_ffmpeg: ffmpeg.is_some(),
            has_wl_copy: find_on_path("wl-copy").is_some(),
            has_nvenc: encoders.nvenc,
            has_av1: encoders.av1,
            monitors: list_monitors().into_iter().map(|m| m.name).collect(),
            bridge_connected: true,
        }
    }

    pub fn windows(&self) -> Vec<HyprClient> {
        list_visible_windows()
    }

    pub fn audio_inventory(&self) -> AudioInventory {
        list_audio_inventory()
    }

    pub fn status(&self) -> RecordingStatus {
        let crashed = {
            let mut active = lock_unpoison(&self.active);
            let exited = active
                .as_mut()
                .is_some_and(|rec| rec.child.try_wait().is_ok_and(|status| status.is_some()));
            let disk_full = !exited
                && !self.stopping.load(Ordering::SeqCst)
                && active.as_mut().is_some_and(ActiveRecording::supervise);
            if (exited || disk_full) && !self.stopping.swap(true, Ordering::SeqCst) {
                *lock_unpoison(&self.notice) = Some(if disk_full {
                    RecordingNotice::DiskSpace
                } else {
                    RecordingNotice::RecorderExited
                });
                active.take().map(|rec| (rec, exited))
            } else {
                None
            }
        };
        if let Some((rec, interrupted)) = crashed {
            let _stop_guard = ResetFlag(&self.stopping);
            if let Err(error) = self.finish_recording(rec, interrupted) {
                eprintln!("reaper: automatic recording stop failed: {error}");
                *lock_unpoison(&self.notice) = Some(RecordingNotice::SaveFailed);
            }
        }

        let guard = lock_unpoison(&self.active);
        let mut rguard = lock_unpoison(&self.replay);
        if let Some(rp) = rguard.as_mut() {
            if let Ok(Some(_)) = rp.child.try_wait() {
                *rguard = None;
            }
        }
        let replay_active = rguard.is_some();
        let starting_now = self.starting.load(Ordering::SeqCst);
        let stopping_now = self.stopping.load(Ordering::SeqCst);
        let notice = *lock_unpoison(&self.notice);
        match guard.as_ref() {
            Some(rec) => {
                let live = rec.sources_live();
                RecordingStatus {
                    recording: true,
                    paused: rec.paused_at.is_some(),
                    replay_active,
                    phase: if stopping_now {
                        "stopping".into()
                    } else if !live {
                        "starting".into()
                    } else if rec.paused_at.is_some() {
                        "paused".into()
                    } else {
                        "recording".into()
                    },
                    elapsed_ms: if live { rec.current_elapsed_ms() } else { 0 },
                    active_project_id: Some(rec.project_id.clone()),
                    recorded_connector: {
                        let marker = lock_unpoison(&rec.marker);
                        (!marker.connector.is_empty()).then(|| marker.connector.clone())
                    },
                    notice,
                    source: Some(rec.source),
                    fps: rec.fps,
                    preset: rec.preset.clone(),
                }
            }
            None => RecordingStatus {
                recording: false,
                paused: false,
                replay_active,
                phase: if stopping_now {
                    "stopping".into()
                } else if starting_now {
                    "starting".into()
                } else {
                    "idle".into()
                },
                elapsed_ms: 0,
                active_project_id: None,
                recorded_connector: None,
                notice,
                source: None,
                fps: 60,
                preset: "share".into(),
            },
        }
    }

    /// Before the machine sleeps: pauses the take if it is running, journals it and
    /// flushes every track file to disk, so a take that never wakes is recovered whole. It
    /// stays paused after waking. False when nothing is recording.
    pub fn checkpoint_for_sleep(&self) -> bool {
        let running = match lock_unpoison(&self.active).as_ref() {
            None => return false,
            Some(rec) => rec.paused_at.is_none(),
        };
        if running {
            if let Err(e) = self.set_paused(Some(true)) {
                eprintln!("reaper: could not pause the take before sleep: {e}");
            }
        }
        let guard = lock_unpoison(&self.active);
        let Some(rec) = guard.as_ref() else {
            return false;
        };
        if running && rec.paused_at.is_some() {
            *lock_unpoison(&self.notice) = Some(RecordingNotice::Sleep);
        }
        rec.write_journal();
        let mut files = vec![rec.video_path.clone()];
        files.extend(rec.extra_monitors.iter().map(|em| em.video_path.clone()));
        if let Some(camera) = &rec.camera {
            files.extend(camera.journal().parts.into_iter().map(|part| part.path));
        }
        for path in files {
            if let Ok(file) = File::open(&path) {
                let _ = file.sync_all();
            }
        }
        true
    }

    /// The microphone the active take records, by node name; `None` when it records the
    /// default input, no microphone, or nothing is recording.
    pub fn recording_mic(&self) -> Option<String> {
        lock_unpoison(&self.active)
            .as_ref()
            .and_then(|rec| rec.mic_device.clone())
    }

    pub fn take_screenshot(&self, opts: ScreenshotOptions) -> Result<ScreenshotProject, String> {
        let mdir = media_dir();
        let id = new_id("shot");
        let img_path = mdir.join(format!("{id}.png"));

        let mut cmd = Command::new("grim");
        let mut rect = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        match opts.source {
            CaptureSource::Region => {
                let out = Command::new("slurp")
                    .output()
                    .map_err(|e| format!("slurp failed: {e}"))?;
                if !out.status.success() {
                    return Err("selection cancelled".into());
                }
                let geom = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let parsed = parse_slurp_rect(&geom)
                    .ok_or_else(|| "invalid selection geometry".to_string())?;
                rect = parsed;
                cmd.args(["-g", &geom]);
            }
            CaptureSource::Window => {
                let win =
                    if let Some(addr) = opts.window_address.as_deref().filter(|s| !s.is_empty()) {
                        find_window_by_address(addr)
                            .ok_or_else(|| "selected window is no longer available".to_string())?
                    } else {
                        active_window().ok_or_else(|| "no target window found".to_string())?
                    };
                rect = win.rect();
                cmd.args(["-g", &rect.to_slurp_geometry()]);
            }
            CaptureSource::Screen => {
                let mons = list_monitors();
                let target_mon = opts
                    .display
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .and_then(|name| mons.iter().find(|m| m.name == name).cloned())
                    .or_else(focused_monitor);
                if let Some(mon) = target_mon {
                    rect = mon.logical_rect();
                    cmd.args(["-o", &mon.name]);
                }
            }
        }
        cmd.arg(&img_path);
        let output = cmd.output().map_err(|e| format!("grim failed: {e}"))?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(if err.is_empty() {
                "grim capture failed".into()
            } else {
                format!("grim capture failed: {err}")
            });
        }

        if opts.copy_raw {
            let _ = copy_png_to_clipboard(&img_path);
        }

        let (w, h) = read_png_dimensions(&img_path)
            .unwrap_or((rect.width.max(1) as u32, rect.height.max(1) as u32));
        let proj = ScreenshotProject {
            id: id.clone(),
            revision: 1,
            title: format!("Capture {}", chrono::Local::now().format("%H:%M")),
            created_at: now_iso(),
            image_path: img_path.to_string_lossy().into_owned(),
            picture_path: None,
            ocr_text: None,
            width: w,
            height: h,
            backdrop: BackdropConfig::default(),
            frame: FrameStyle::default(),
            annotations: Vec::new(),
            crop: None,
            baked_redactions: false,
        };
        save_project(&projects_dir(), &ReaperProject::Screenshot(proj.clone()))
            .map_err(|e| e.to_string())?;
        Ok(proj)
    }

    pub fn start_recording(&self, mut opts: RecordStartOptions) -> Result<RecordingStatus, String> {
        {
            let active = lock_unpoison(&self.active);
            if active.is_some() {
                return Err("recording already active".into());
            }
            if self.stopping.load(Ordering::SeqCst) {
                return Err("recording is already stopping".into());
            }
            if self.starting.swap(true, Ordering::SeqCst) {
                return Err("recording start already in progress".into());
            }
        }
        let reset = ResetFlag(&self.starting);
        *lock_unpoison(&self.notice) = None;

        opts.fps = normalize_fps(opts.fps);
        let inv = list_audio_inventory();
        validate_and_select_audio(&mut opts, &inv)?;

        let mdir = media_dir();
        if let Some(free) = free_bytes(&mdir).filter(|&f| f < DISK_TO_START) {
            return Err(format!(
                "Not enough disk space to record: {:.1} GB free, 2 GB needed",
                free as f64 / f64::from(1u32 << 30)
            ));
        }
        let claim = TakeClaim::new(&mdir)?;
        let id = claim.id.clone();
        let video_path = mdir.join(format!("{id}.mp4"));
        let telemetry_path = mdir.join(format!("{id}.kcap.json"));
        let log_path = mdir.join(format!("{id}.gsr.log"));
        let sidecar_path = mdir.join(format!("{id}.active.json"));
        let ipc_socket = reaper_runtime_dir().join(format!("gsr-{id}.sock"));
        let _ = fs::remove_file(&ipc_socket);

        let force_portal =
            std::env::var_os("REAPER_PORTAL_ONLY").as_deref() == Some(OsStr::new("1"));
        let portal_target = recording_portal_target(opts.use_portal, force_portal);
        let mons = if force_portal {
            Vec::new()
        } else {
            list_monitors()
        };
        let selected_mon: Option<HyprMonitor> = if force_portal {
            None
        } else if let Some(name) = opts.display.as_deref().filter(|s| !s.is_empty()) {
            let found = mons.iter().find(|m| m.name == name).cloned();
            if found.is_none() && portal_target.is_none() {
                return Err(format!("selected display '{name}' is no longer connected"));
            }
            found
        } else {
            focused_monitor()
        };

        let mut logical_bounds = selected_mon
            .as_ref()
            .map(|m| m.logical_rect())
            .unwrap_or(Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            });
        let mut capture_dims = selected_mon
            .as_ref()
            .map(|m| (m.width.max(2) as u32, m.height.max(2) as u32))
            .unwrap_or((1920, 1080));

        let mut region_rect = logical_bounds;
        let window_arg = if let Some(target) = portal_target {
            target.to_string()
        } else {
            match opts.source {
                CaptureSource::Screen => selected_mon
                    .as_ref()
                    .map(|m| m.name.clone())
                    .unwrap_or_else(|| "portal".to_string()),
                CaptureSource::Window => {
                    let win = if let Some(addr) =
                        opts.window_address.as_deref().filter(|s| !s.is_empty())
                    {
                        find_window_by_address(addr)
                            .ok_or_else(|| "selected window is no longer available".to_string())?
                    } else {
                        active_window()
                            .ok_or_else(|| "no target window found for capture".to_string())?
                    };
                    logical_bounds = win.rect();
                    // gpu-screen-recorder 6+ scales Wayland logical region coordinates internally.
                    region_rect = logical_bounds;
                    let phys = scale_logical_rect_for_monitor(&logical_bounds, &mons);
                    capture_dims = (phys.width.max(2) as u32, phys.height.max(2) as u32);
                    "region".into()
                }
                CaptureSource::Region => {
                    let r = if let Some(preselected) = opts.region {
                        preselected
                    } else {
                        let out = Command::new("slurp")
                            .output()
                            .map_err(|e| format!("slurp failed: {e}"))?;
                        if !out.status.success() {
                            return Err("selection cancelled".into());
                        }
                        let geom = String::from_utf8_lossy(&out.stdout).trim().to_string();
                        parse_slurp_rect(&geom)
                            .ok_or_else(|| "invalid selection geometry".to_string())?
                    };
                    logical_bounds = r;
                    region_rect = logical_bounds;
                    let phys = scale_logical_rect_for_monitor(&logical_bounds, &mons);
                    capture_dims = (phys.width.max(2) as u32, phys.height.max(2) as u32);
                    "region".into()
                }
            }
        };

        let cursor_baked_in = cursor_is_baked_in(
            &window_arg,
            selected_mon
                .as_ref()
                .and_then(|m| m.hardware_cursors_in_use),
            is_software_cursor_active,
        );
        let (args, audio_tracks) = build_gsr_args_with_ipc(
            &window_arg,
            &opts,
            &video_path,
            region_rect,
            Some(&ipc_socket),
        );

        let created_at = now_iso();
        let early_journal = |pid: u32| {
            let journal = ActiveRecordingSidecar {
                project_id: id.clone(),
                video_path: video_path.clone(),
                telemetry_path: telemetry_path.clone(),
                ipc_socket: ipc_socket.clone(),
                pid,
                fps: opts.fps,
                width: capture_dims.0,
                height: capture_dims.1,
                cursor_baked_in,
                audio_tracks: audio_tracks.clone(),
                created_at: created_at.clone(),
                started_realtime_us: now_realtime_us(),
                identity: ProcessIdentity::of(pid),
                bridge: ProcessIdentity::of(std::process::id()),
                ..ActiveRecordingSidecar::default()
            };
            serde_json::to_string_pretty(&journal)
                .map_err(|e| e.to_string())
                .and_then(|json| {
                    write_file_durable(&sidecar_path, json.as_bytes()).map_err(|e| e.to_string())
                })
        };
        early_journal(0).map_err(|e| format!("cannot journal the take: {e}"))?;
        claim.keep();
        let stderr_file = match File::create(&log_path) {
            Ok(f) => f,
            Err(e) => {
                let _ = fs::remove_file(&sidecar_path);
                return Err(format!("cannot open recorder log: {e}"));
            }
        };
        let unit_name = format!("reaper-rec-{id}");
        let mut child = match spawn_gsr_process(&unit_name, &args, stderr_file) {
            Ok(child) => child,
            Err(e) => {
                let _ = fs::remove_file(&sidecar_path);
                return Err(e);
            }
        };
        let _ = early_journal(child.id());

        let ready_deadline = Instant::now() + Duration::from_millis(2500);
        while !ipc_socket.exists() && Instant::now() < ready_deadline {
            if let Ok(Some(exit_st)) = child.try_wait() {
                let log_msg = fs::read_to_string(&log_path)
                    .unwrap_or_default()
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("exited immediately")
                    .to_string();
                let _ = fs::remove_file(&log_path);
                let _ = fs::remove_file(&sidecar_path);
                return Err(format!("gpu-screen-recorder failed ({exit_st}): {log_msg}"));
            }
            thread::sleep(Duration::from_millis(20));
        }
        if let Ok(Some(exit_st)) = child.try_wait() {
            let log_msg = fs::read_to_string(&log_path)
                .unwrap_or_default()
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("exited immediately")
                .to_string();
            let _ = fs::remove_file(&log_path);
            let _ = fs::remove_file(&sidecar_path);
            return Err(format!("gpu-screen-recorder failed ({exit_st}): {log_msg}"));
        }

        let camera = if opts.webcam_enabled {
            let cam_dev = opts.camera_device.as_deref().unwrap_or("/dev/video0");
            crate::camera_rec::CameraRecorder::start(
                crate::camera_rec::CameraInput::Device(cam_dev.to_string()),
                mdir.join(format!("{id}.cam.mp4")),
            )
        } else {
            None
        };

        let primary_monitor_name = selected_mon.as_ref().map(|m| m.name.clone());
        let primary_monitor_rect = logical_bounds;
        let mut extra_monitors = Vec::<ExtraMonitorRecorder>::new();
        if opts.source == CaptureSource::Screen
            && opts.follow_monitor
            && window_arg != "portal"
            && mons.len() > 1
        {
            let mut silent_opts = opts.clone();
            silent_opts.audio = "none".into();
            let mut used_stems = HashSet::new();
            for mon in &mons {
                if primary_monitor_name.as_deref() == Some(mon.name.as_str()) {
                    continue;
                }
                let safe_mon = monitor_file_stem(&mon.name, &mut used_stems);
                let extra_video = mdir.join(format!("{id}.mon-{safe_mon}.mp4"));
                let extra_log = mdir.join(format!("{id}.mon-{safe_mon}.gsr.log"));
                let extra_sock = reaper_runtime_dir().join(format!("gsr-{id}-mon-{safe_mon}.sock"));
                let _ = fs::remove_file(&extra_sock);
                let (extra_args, _) = build_gsr_args_with_ipc(
                    &mon.name,
                    &silent_opts,
                    &extra_video,
                    mon.logical_rect(),
                    Some(&extra_sock),
                );
                if let Ok(sf) = File::create(&extra_log) {
                    let unit = format!("reaper-rec-{id}-mon-{safe_mon}");
                    if let Ok(extra_child) = spawn_gsr_process(&unit, &extra_args, sf) {
                        extra_monitors.push(ExtraMonitorRecorder {
                            name: mon.name.clone(),
                            rect: mon.logical_rect(),
                            width: mon.width.max(2) as u32,
                            height: mon.height.max(2) as u32,
                            video_path: extra_video,
                            ipc_socket: extra_sock,
                            log_path: extra_log,
                            child: extra_child,
                            lost_at_ms: None,
                        });
                    }
                }
            }
        }

        let stop_flag = Arc::new(AtomicBool::new(false));
        let paused_flag = Arc::new(AtomicBool::new(false));
        let paused_total_ms = Arc::new(AtomicU64::new(0));
        let samples = Arc::new(Mutex::new(Vec::<TimedCursorSample>::new()));
        let keystrokes = Arc::new(Mutex::new(Vec::<TimedKeystroke>::new()));
        let monitor_switches = Arc::new(Mutex::new(Vec::<TimedMonitorSwitch>::new()));
        let started_at = Instant::now();
        let started_realtime_us = now_realtime_us();

        let mut tracked_monitors: Vec<(String, Rect)> = Vec::new();
        if let Some(ref pname) = primary_monitor_name {
            tracked_monitors.push((pname.clone(), primary_monitor_rect));
        }
        for em in &extra_monitors {
            tracked_monitors.push((em.name.clone(), em.rect));
        }

        let exposure_outputs = if opts.source == CaptureSource::Screen {
            tracked_monitors.clone()
        } else {
            mons.iter()
                .filter_map(|monitor| {
                    let rect = monitor.logical_rect();
                    let left = rect.x.max(logical_bounds.x);
                    let top = rect.y.max(logical_bounds.y);
                    let right = (rect.x + rect.width).min(logical_bounds.x + logical_bounds.width);
                    let bottom =
                        (rect.y + rect.height).min(logical_bounds.y + logical_bounds.height);
                    (right > left && bottom > top).then(|| {
                        (
                            monitor.name.clone(),
                            Rect {
                                x: left,
                                y: top,
                                width: right - left,
                                height: bottom - top,
                            },
                        )
                    })
                })
                .collect()
        };
        let cursor_shape_state = Arc::new(Mutex::new(None));
        if opts.track_cursor {
            let initial_shape =
                active_window().map(|w| infer_cursor_shape(&w.class, false).to_string());
            *lock_unpoison(&cursor_shape_state) = initial_shape;
            let stop_c = Arc::clone(&stop_flag);
            let paused_c = Arc::clone(&paused_flag);
            let paused_tot_c = Arc::clone(&paused_total_ms);
            let samples_c = Arc::clone(&samples);
            let shape_c = Arc::clone(&cursor_shape_state);
            let bounds = logical_bounds;
            let tracked_c = tracked_monitors.clone();
            let primary_c = primary_monitor_name.clone();
            thread::spawn(move || {
                let mut last_emitted_pos: Option<(f64, f64)> = None;
                let mut last_emitted_monitor: Option<String> = None;
                let mut last_emitted_at: Option<Instant> = None;
                let mut dwell_ticks: u32 = 0;
                let poll_period = Duration::from_secs_f64(1.0 / 60.0);
                while !stop_c.load(Ordering::Relaxed) {
                    let poll_start = Instant::now();
                    if !paused_c.load(Ordering::Relaxed) {
                        if let Some((px, py)) = cursor_position() {
                            let (active_bounds, active_mon) = if tracked_c.len() > 1 {
                                match monitor_for_point(&tracked_c, px, py) {
                                    Some((name, r)) => (*r, Some(name.clone())),
                                    None => (bounds, primary_c.clone()),
                                }
                            } else {
                                (bounds, primary_c.clone())
                            };
                            let nx = ((px - active_bounds.x as f64)
                                / active_bounds.width.max(1) as f64)
                                .clamp(0.0, 1.0);
                            let ny = ((py - active_bounds.y as f64)
                                / active_bounds.height.max(1) as f64)
                                .clamp(0.0, 1.0);
                            let moved = cursor_moved(last_emitted_pos, nx, ny);
                            if moved {
                                dwell_ticks = 0;
                            } else {
                                dwell_ticks = dwell_ticks.saturating_add(1);
                            }
                            let dwell_focus = dwell_ticks == 42;
                            let monitor_changed = active_mon != last_emitted_monitor;
                            let heartbeat_due = last_emitted_at
                                .map(|t| t.elapsed() >= Duration::from_millis(250))
                                .unwrap_or(true);
                            if moved || dwell_focus || monitor_changed || heartbeat_due {
                                last_emitted_pos = Some((nx, ny));
                                last_emitted_monitor = active_mon.clone();
                                last_emitted_at = Some(Instant::now());
                                let shape = shape_c.lock().ok().and_then(|g| g.clone());
                                if let Ok(mut list) = samples_c.lock() {
                                    list.push(TimedCursorSample {
                                        realtime_us: now_realtime_us(),
                                        mono_us: now_mono_us(),
                                        paused_offset_ms: paused_tot_c.load(Ordering::Relaxed),
                                        x: nx,
                                        y: ny,
                                        clicked: dwell_focus,
                                        button: if dwell_focus {
                                            Some("dwell".into())
                                        } else {
                                            None
                                        },
                                        monitor: active_mon,
                                        shape,
                                    });
                                }
                            }
                        }
                    }
                    thread::sleep(poll_period.saturating_sub(poll_start.elapsed()));
                }
            });
        }

        let mut guard = lock_unpoison(&self.active);
        if guard.is_some() {
            stop_flag.store(true, Ordering::Relaxed);
            let _ = child.kill();
            let _ = child.wait();
            for mut em in extra_monitors {
                let _ = em.child.kill();
                let _ = em.child.wait();
            }
            return Err("recording already active".into());
        }

        let target_label = match opts.source {
            CaptureSource::Region => "an area",
            CaptureSource::Window => "a window",
            CaptureSource::Screen => {
                if opts.follow_monitor && !extra_monitors.is_empty() {
                    "the active screen"
                } else if let Some(ref mon) = primary_monitor_name {
                    if mon.is_empty() {
                        "the screen"
                    } else {
                        mon.as_str()
                    }
                } else {
                    "the screen"
                }
            }
        };
        let mode = match opts.source {
            CaptureSource::Screen if opts.follow_monitor => "follow",
            CaptureSource::Screen => "display",
            CaptureSource::Region => "region",
            CaptureSource::Window => "window",
        };
        let connector = match opts.source {
            CaptureSource::Screen => primary_monitor_name.clone(),
            _ => {
                let (x, y) = (
                    f64::from(logical_bounds.x) + f64::from(logical_bounds.width) / 2.0,
                    f64::from(logical_bounds.y) + f64::from(logical_bounds.height) / 2.0,
                );
                mons.iter()
                    .find(|monitor| {
                        let rect = monitor.logical_rect();
                        x >= f64::from(rect.x)
                            && x < f64::from(rect.x) + f64::from(rect.width)
                            && y >= f64::from(rect.y)
                            && y < f64::from(rect.y) + f64::from(rect.height)
                    })
                    .map(|monitor| monitor.name.clone())
            }
        };
        let marker = Arc::new(Mutex::new(RecordingMarker {
            path: recording_marker_path(),
            id: id.clone(),
            since: started_realtime_us,
            target: target_label.to_owned(),
            pid: child.id(),
            paused_total_ms: 0,
            connector: connector.unwrap_or_default(),
            mode,
            paused_since: None,
            stopping: false,
            closed: false,
        }));
        lock_unpoison(&marker).publish();
        if opts.track_cursor || mode == "follow" {
            spawn_hypr_event_listener(
                Arc::clone(&stop_flag),
                Arc::clone(&paused_flag),
                Arc::clone(&paused_total_ms),
                logical_bounds,
                tracked_monitors,
                Arc::clone(&marker),
                opts.track_cursor,
                Arc::clone(&samples),
                Arc::clone(&keystrokes),
                Arc::clone(&monitor_switches),
                cursor_shape_state,
            );
        }
        *guard = Some(ActiveRecording {
            project_id: id,
            created_at,
            video_path,
            telemetry_path,
            log_path,
            marker,
            sidecar_path,
            ipc_socket,
            child,
            extra_monitors,
            primary_monitor_name,
            primary_monitor_rect,
            camera,
            started_at,
            started_realtime_us,
            paused_at: None,
            paused_total_ms: Arc::clone(&paused_total_ms),
            paused_flag: Arc::clone(&paused_flag),
            source: opts.source,
            fps: opts.fps,
            preset: opts.preset,
            width: capture_dims.0,
            height: capture_dims.1,
            logical_bounds,
            auto_zoom: opts.auto_zoom,
            webcam_enabled: opts.webcam_enabled,
            cursor_baked_in,
            audio_tracks,
            surface_tracker: SurfaceTracker::start(
                exposure_outputs,
                started_at,
                Arc::clone(&stop_flag),
                Arc::clone(&paused_flag),
                Arc::clone(&paused_total_ms),
            ),
            stop_telemetry: stop_flag,
            samples,
            keystrokes,
            monitor_switches,
            ipc_seq: AtomicU64::new(0),
            pause_acknowledgements: Vec::new(),
            live: AtomicBool::new(false),
            mic_device: matches!(opts.audio.as_str(), "mic" | "both")
                .then(|| opts.mic_audio_device.clone())
                .flatten()
                .filter(|d| !d.is_empty() && d != "default_input"),
        });
        if let Some(rec) = guard.as_ref() {
            rec.write_journal();
        }
        drop(guard);
        drop(reset);
        Ok(self.status())
    }

    pub fn record_click(&self, button: Option<String>) -> Result<(), String> {
        let guard = lock_unpoison(&self.active);
        let rec = guard
            .as_ref()
            .ok_or_else(|| "no active recording".to_string())?;
        if rec.paused_at.is_some() {
            return Ok(());
        }
        let (px, py) =
            cursor_position().ok_or_else(|| "cannot read cursor position".to_string())?;
        let mut tracked = Vec::new();
        if let Some(ref pname) = rec.primary_monitor_name {
            tracked.push((pname.clone(), rec.primary_monitor_rect));
        }
        for em in &rec.extra_monitors {
            tracked.push((em.name.clone(), em.rect));
        }
        let (bounds, mon_name) = if tracked.len() > 1 {
            match monitor_for_point(&tracked, px, py) {
                Some((name, rect)) => (*rect, Some(name.clone())),
                None => (rec.logical_bounds, rec.primary_monitor_name.clone()),
            }
        } else {
            (rec.logical_bounds, rec.primary_monitor_name.clone())
        };
        let nx = ((px - bounds.x as f64) / bounds.width.max(1) as f64).clamp(0.0, 1.0);
        let ny = ((py - bounds.y as f64) / bounds.height.max(1) as f64).clamp(0.0, 1.0);
        let click_shape = active_window()
            .map(|w| infer_cursor_shape(&w.class, true).to_string())
            .or_else(|| Some("pointer".into()));
        if let Ok(mut list) = rec.samples.lock() {
            list.push(TimedCursorSample {
                realtime_us: now_realtime_us(),
                mono_us: now_mono_us(),
                paused_offset_ms: rec.paused_total_ms.load(Ordering::Relaxed),
                x: nx,
                y: ny,
                clicked: true,
                button: Some(button.unwrap_or_else(|| "left".into())),
                monitor: mon_name,
                shape: click_shape,
            });
        }
        Ok(())
    }

    pub fn stop_recording(&self) -> Result<VideoProject, String> {
        if self.stopping.swap(true, Ordering::SeqCst) {
            return Err("recording is already stopping".into());
        }
        let _stop_guard = ResetFlag(&self.stopping);
        let rec = lock_unpoison(&self.active)
            .take()
            .ok_or_else(|| "no active recording".to_string())?;
        self.finish_recording(rec, false)
    }

    fn finish_recording(
        &self,
        mut rec: ActiveRecording,
        interrupted: bool,
    ) -> Result<VideoProject, String> {
        let elapsed_ms = rec.current_elapsed_ms();
        rec.stop_children(interrupted);
        commit_point("recorders-stopped");
        let first_frame_ts = parse_first_frame_ts(&first_frame_path(&rec.video_path));
        let mut saved_extra_tracks = Vec::new();
        for em in std::mem::take(&mut rec.extra_monitors) {
            let ts_path = first_frame_path(&em.video_path);
            let first_frame_offset_ms =
                first_frame_offset_ms(first_frame_ts, parse_first_frame_ts(&ts_path));
            let _ = fs::remove_file(ts_path);
            let has_data = fs::metadata(&em.video_path).is_ok_and(|m| m.len() > 0);
            let readable = has_data
                && (probe_video_metadata(&em.video_path).is_some()
                    || crate::camera_rec::salvage(&em.video_path).is_some());
            if has_data && !readable {
                quarantine_file(&em.video_path);
            } else if readable {
                saved_extra_tracks.push(MonitorTrack {
                    name: em.name,
                    x: em.rect.x,
                    y: em.rect.y,
                    width: em.width,
                    height: em.height,
                    logical_width: Some(em.rect.width.max(2) as u32),
                    logical_height: Some(em.rect.height.max(2) as u32),
                    video_path: em.video_path.to_string_lossy().into_owned(),
                    proxy_path: None,
                    first_frame_offset_ms,
                    lost_at_ms: em.lost_at_ms,
                });
            } else {
                let _ = fs::remove_file(&em.video_path);
            }
        }
        let has_video = fs::metadata(&rec.video_path).is_ok_and(|m| m.len() > 0);
        let metadata = has_video
            .then(|| probe_video_metadata(&rec.video_path))
            .flatten();
        if !has_video || metadata.is_none() {
            let log_tail = fs::read_to_string(&rec.log_path).unwrap_or_default();
            let _ = fs::remove_file(&rec.log_path);
            let _ = fs::remove_file(&rec.sidecar_path);
            let _ = fs::remove_file(first_frame_path(&rec.video_path));
            if let Some(camera) = rec.camera.take() {
                camera.discard();
            }
            if first_frame_ts.is_none() && !rec.live.load(Ordering::Relaxed) {
                for track in &saved_extra_tracks {
                    let _ = fs::remove_file(&track.video_path);
                }
                let _ = fs::remove_file(&rec.video_path);
                return Err("the recording was stopped before its first frame".into());
            }
            let reason = log_tail
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("recorder produced no saved file");
            return Err(format!("recording failed: {reason}"));
        }
        let _ = fs::remove_file(&rec.log_path);

        let anchor_realtime_us = first_frame_ts
            .map(|(_, real)| real)
            .unwrap_or(rec.started_realtime_us);
        let first_frame_mono_us = first_frame_ts.map(|(mono, _)| mono);
        let anchor = TakeAnchor {
            realtime_us: anchor_realtime_us,
            mono_us: first_frame_mono_us,
        };

        let (probed_w, probed_h, probed_ms) =
            metadata.unwrap_or((rec.width, rec.height, elapsed_ms.max(500)));
        let duration_ms = probed_ms.max(500);

        let raw_samples = lock_unpoison(&rec.samples).clone();
        let mut samples: Vec<CursorSample> = raw_samples
            .into_iter()
            .map(|s| {
                let rel_ms = anchor.since_ms(s.realtime_us, s.mono_us);
                CursorSample {
                    t_ms: rel_ms.saturating_sub(s.paused_offset_ms).min(duration_ms),
                    x: s.x,
                    y: s.y,
                    clicked: s.clicked,
                    button: s.button,
                    monitor: s.monitor,
                    shape: s.shape,
                }
            })
            .collect();
        let has_real_clicks = samples
            .iter()
            .any(|s| s.clicked && s.button.as_deref() != Some("dwell"));
        if has_real_clicks {
            for s in &mut samples {
                if s.button.as_deref() == Some("dwell") {
                    s.clicked = false;
                    s.button = None;
                }
            }
        }
        samples.sort_by_key(|s| s.t_ms);

        let raw_keys = lock_unpoison(&rec.keystrokes).clone();
        let mut keystrokes: Vec<KeystrokeEvent> = raw_keys
            .into_iter()
            .map(|k| {
                let rel_ms = anchor.since_ms(k.realtime_us, k.mono_us);
                KeystrokeEvent {
                    t_ms: rel_ms.saturating_sub(k.paused_offset_ms).min(duration_ms),
                    label: k.label,
                }
            })
            .collect();
        keystrokes.sort_by_key(|k| k.t_ms);

        let sidecar = TelemetrySidecar {
            version: 1,
            width: probed_w,
            height: probed_h,
            fps: rec.fps,
            duration_ms,
            samples: samples.clone(),
            keystrokes: keystrokes.clone(),
            pause_acknowledgements: std::mem::take(&mut rec.pause_acknowledgements),
            surface_exposure: rec.surface_tracker.finish(
                duration_ms,
                (i128::from(rec.started_realtime_us) - i128::from(anchor_realtime_us)) / 1000,
            ),
        };
        let telemetry_written = serde_json::to_string_pretty(&sidecar)
            .is_ok_and(|json| write_file_durable(&rec.telemetry_path, json.as_bytes()).is_ok());
        commit_point("telemetry-written");
        let zooms = if rec.auto_zoom {
            generate_auto_zooms(&samples, duration_ms, 1.65)
        } else {
            Vec::new()
        };

        let camera_take = rec
            .camera
            .take()
            .and_then(|camera| camera.finish(anchor_realtime_us));
        commit_point("camera-joined");
        let saved_webcam = camera_take
            .as_ref()
            .map(|t| t.path.to_string_lossy().into_owned());
        let webcam = WebcamConfig {
            enabled: rec.webcam_enabled || saved_webcam.is_some(),
            ..WebcamConfig::default()
        };

        let mut monitor_tracks = Vec::new();
        if !saved_extra_tracks.is_empty() {
            if let Some(ref pname) = rec.primary_monitor_name {
                monitor_tracks.push(MonitorTrack {
                    name: pname.clone(),
                    x: rec.primary_monitor_rect.x,
                    y: rec.primary_monitor_rect.y,
                    width: probed_w,
                    height: probed_h,
                    logical_width: Some(rec.primary_monitor_rect.width.max(2) as u32),
                    logical_height: Some(rec.primary_monitor_rect.height.max(2) as u32),
                    video_path: rec.video_path.to_string_lossy().into_owned(),
                    proxy_path: None,
                    first_frame_offset_ms: None,
                    lost_at_ms: None,
                });
            }
            monitor_tracks.extend(saved_extra_tracks);
        }
        let raw_switches = lock_unpoison(&rec.monitor_switches).clone();
        let mut monitor_switches: Vec<MonitorSwitch> = raw_switches
            .into_iter()
            .map(|sw| {
                let rel_ms = anchor.since_ms(sw.realtime_us, sw.mono_us);
                MonitorSwitch {
                    t_ms: rel_ms.saturating_sub(sw.paused_offset_ms).min(duration_ms),
                    from_monitor: sw.from_monitor,
                    to_monitor: sw.to_monitor,
                }
            })
            .collect();
        monitor_switches.sort_by_key(|sw| sw.t_ms);

        let proj = VideoProject {
            id: rec.project_id.clone(),
            revision: 1,
            title: format!(
                "{} Take {}",
                if interrupted { "Recovered" } else { "Launch" },
                chrono::Local::now().format("%H:%M")
            ),
            created_at: now_iso(),
            video_path: rec.video_path.to_string_lossy().into_owned(),
            proxy_path: None,
            peaks_path: None,
            poster_path: None,
            webcam_path: saved_webcam,
            webcam_offset_ms: None,
            preview_video: None,
            camera_parts: camera_take
                .as_ref()
                .map(|t| {
                    t.pending_parts
                        .iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default(),
            camera_sync: camera_take.as_ref().map(|t| t.sync.clone()),
            telemetry_path: telemetry_written
                .then(|| rec.telemetry_path.to_string_lossy().into_owned()),
            cursor_baked_in: rec.cursor_baked_in,
            audio_tracks: rec.audio_tracks.clone(),
            first_frame_mono_us,
            width: probed_w,
            height: probed_h,
            fps: rec.fps,
            duration_ms,
            backdrop: BackdropConfig::default(),
            frame: FrameStyle::default(),
            trim: VideoTrimRange {
                start_ms: 0,
                end_ms: duration_ms,
                cuts: Vec::new(),
                speed: 1.0,
                speed_ramps: Vec::new(),
            },
            zooms,
            chapters: crate::notes::chapters_for_project(
                &projects_dir(),
                &rec.project_id,
                duration_ms,
            ),
            transition: "cut".into(),
            smooth_cursor: true,
            click_ripples: true,
            show_keystrokes: !keystrokes.is_empty(),
            cursor_scale: 1.15,
            cursor_style: "default".into(),
            captions: Vec::new(),
            show_captions: false,
            caption_style: CaptionStyle::default(),
            webcam,
            audio_mix: reaper_audio::AudioMixConfig::default(),
            preview_audio_path: None,
            monitor_tracks,
            monitor_switches,
            monitor_transition_ms: 320,
            telemetry: Some(sidecar),
            format: None,
            watermark: None,
            min_reader: 0,
            annotations: Vec::new(),
            extra: serde_json::Map::new(),
        };
        save_project(&projects_dir(), &ReaperProject::Video(proj.clone()))
            .map_err(|e| e.to_string())?;
        commit_point("project-saved");
        for leftover in camera_take.iter().flat_map(|t| &t.leftovers) {
            let _ = fs::remove_file(leftover);
        }
        commit_point("camera-leftovers-removed");
        let _ = fs::remove_file(&rec.sidecar_path);
        commit_point("journal-retired");
        let _ = fs::remove_file(first_frame_path(&rec.video_path));
        if !interrupted {
            let safe_title: String = proj
                .title
                .chars()
                .filter(|c| *c != '\t' && *c != '\n' && *c != '\r')
                .collect();
            let saved_line = format!(
                "{}\t{}\t{}\t{}\n",
                proj.id, proj.duration_ms, safe_title, proj.video_path
            );
            let _ = write_file_durable(&recording_saved_marker_path(), saved_line.as_bytes());
            let state_path = state_json_path();
            let mut state = fs::read_to_string(&state_path)
                .ok()
                .and_then(|raw| ContractStateV1::parse_v1(&raw).ok())
                .unwrap_or(ContractStateV1 {
                    v: 1,
                    recording: None,
                    last_saved: None,
                });
            state.last_saved = Some(ContractLastSavedV1 {
                id: proj.id.clone(),
                path: proj.video_path.clone(),
                title: safe_title,
                duration_ms: proj.duration_ms,
                at: now_realtime_us() / 1_000_000,
            });
            write_contract_state(&state_path, &state);
        }
        commit_point("saved-marker");

        // Kick off non-blocking background proxy + peaks + poster generation
        spawn_post_capture_jobs(
            rec.project_id.clone(),
            rec.video_path.clone(),
            self.catalog_callback(),
        );

        Ok(proj)
    }

    pub fn toggle_pause(&self) -> Result<RecordingStatus, String> {
        self.set_paused(None)
    }

    pub fn set_paused(&self, requested: Option<bool>) -> Result<RecordingStatus, String> {
        let mut guard = lock_unpoison(&self.active);
        let rec = guard
            .as_mut()
            .ok_or_else(|| "no active recording".to_string())?;
        let was_paused = rec.paused_at.is_some();
        let next_paused = requested.unwrap_or(!was_paused);
        if next_paused == was_paused {
            drop(guard);
            return Ok(self.status());
        }
        let sources: Vec<_> = std::iter::once((
            rec.primary_monitor_name.as_deref().unwrap_or("primary"),
            rec.ipc_socket.as_path(),
        ))
        .chain(
            rec.extra_monitors
                .iter()
                .map(|monitor| (monitor.name.as_str(), monitor.ipc_socket.as_path())),
        )
        .collect();
        if sources.iter().any(|(_, socket)| !socket.exists()) {
            return Err(
                "Pause requires an active recorder connection for every recorded display".into(),
            );
        }
        let set_sources = |paused| {
            thread::scope(|scope| {
                let requests: Vec<_> = sources
                    .iter()
                    .enumerate()
                    .map(|(index, &(connector, socket))| {
                        let id = rec.next_ipc_id();
                        (
                            index,
                            scope.spawn(move || {
                                confirm_recording_pause(
                                    socket,
                                    id,
                                    connector,
                                    paused,
                                    Duration::from_millis(800),
                                )
                            }),
                        )
                    })
                    .collect();
                requests
                    .into_iter()
                    .map(|(index, request)| {
                        request
                            .join()
                            .unwrap_or_else(|_| Err("recorder pause worker stopped".into()))
                            .map_err(|error| format!("{}: {error}", sources[index].0))
                    })
                    .collect::<Vec<_>>()
            })
        };
        let changed = set_sources(next_paused);
        let error = changed
            .iter()
            .find_map(|reply| reply.as_ref().err())
            .cloned();
        let mut acknowledgements: Vec<_> = changed.into_iter().filter_map(Result::ok).collect();
        if let Some(error) = error {
            let restored = set_sources(was_paused);
            let inconsistent = restored.iter().any(Result::is_err);
            acknowledgements.extend(restored.into_iter().filter_map(Result::ok));
            rec.pause_acknowledgements.extend(acknowledgements);
            return Err(if inconsistent {
                format!("Could not confirm the recording state on every display. Stop to save the take. {error}")
            } else {
                format!("Could not change pause state. The prior state was restored. {error}")
            });
        }
        let (effective_at, effective_realtime_us) =
            pause_transition_time(acknowledgements.first(), Instant::now(), now_realtime_us());
        let effective_at = effective_at.max(rec.started_at);
        rec.pause_acknowledgements.extend(acknowledgements);
        if let Some(p_at) = rec.paused_at.take() {
            *lock_unpoison(&self.notice) = None;
            let delta = effective_at.saturating_duration_since(p_at).as_millis() as u64;
            let total = rec.paused_total_ms.fetch_add(delta, Ordering::Relaxed) + delta;
            rec.paused_flag.store(false, Ordering::Relaxed);
            if let Some(camera) = &mut rec.camera {
                camera.resume(total, delta);
                rec.write_journal();
            }
        } else {
            rec.paused_at = Some(effective_at);
            let screen_ms = rec.current_elapsed_ms();
            if let Some(camera) = &mut rec.camera {
                camera.pause(screen_ms);
                rec.write_journal();
            }
            rec.paused_flag.store(true, Ordering::Relaxed);
        }
        {
            let mut marker = lock_unpoison(&rec.marker);
            marker.paused_total_ms = rec.paused_total_ms.load(Ordering::Relaxed);
            marker.paused_since = next_paused.then_some(effective_realtime_us);
            let next_monitor = if !next_paused && marker.mode == "follow" {
                focused_monitor()
                    .map(|monitor| monitor.name)
                    .filter(|name| {
                        rec.primary_monitor_name.as_ref() == Some(name)
                            || rec
                                .extra_monitors
                                .iter()
                                .any(|monitor| monitor.name == *name)
                    })
            } else {
                None
            };
            if let Some(name) = next_monitor.filter(|name| name != &marker.connector) {
                marker.switch(&name, &rec.monitor_switches);
            } else {
                marker.publish();
            }
        }
        drop(guard);
        Ok(self.status())
    }

    pub fn start_replay(&self, opts: ReplayOptions) -> Result<RecordingStatus, String> {
        let mut guard = lock_unpoison(&self.replay);
        if guard.is_some() {
            return Err("replay buffer already running".into());
        }
        let target_mon = opts
            .display
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| focused_monitor().map(|m| m.name))
            .ok_or_else(|| "no Hyprland monitor found for replay".to_string())?;
        let rdir = exports_dir().join("Replays");
        fs::create_dir_all(&rdir).map_err(|e| e.to_string())?;
        let ipc_socket = reaper_runtime_dir().join("gsr-replay.sock");
        let _ = fs::remove_file(&ipc_socket);

        let secs = opts.seconds.clamp(10, 600);
        let replay_storage = if secs > 120 { "disk" } else { "ram" };
        let mut args = vec![
            "-w".into(),
            target_mon,
            "-f".into(),
            normalize_fps(opts.fps).to_string(),
            "-r".into(),
            secs.to_string(),
            "-replay-storage".into(),
            replay_storage.into(),
            "-k".into(),
            "hevc".into(),
            "-q".into(),
            "very_high".into(),
            "-cr".into(),
            "limited".into(),
            "-fm".into(),
            "cfr".into(),
            "-c".into(),
            "mp4".into(),
            "-ipc".into(),
            ipc_socket.to_string_lossy().into_owned(),
        ];
        for (track_arg, _) in resolve_audio_tracks(&opts.audio, None, None, None) {
            args.push("-a".into());
            args.push(track_arg);
        }
        args.push("-o".into());
        args.push(rdir.to_string_lossy().into_owned());

        let mut child =
            pdeathsig_command_with_umask("gpu-screen-recorder", crate::user_file::session_umask())
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("failed to start replay buffer: {e}"))?;

        let deadline = Instant::now() + Duration::from_millis(1500);
        while !ipc_socket.exists() && Instant::now() < deadline {
            if let Ok(Some(st)) = child.try_wait() {
                return Err(format!("replay buffer exited immediately ({st})"));
            }
            thread::sleep(Duration::from_millis(25));
        }
        if let Ok(Some(st)) = child.try_wait() {
            return Err(format!("replay buffer exited immediately ({st})"));
        }
        *guard = Some(ActiveReplay {
            child,
            ipc_socket,
            output_dir: rdir,
            ipc_seq: AtomicU64::new(0),
        });
        drop(guard);
        Ok(self.status())
    }

    pub fn save_replay(&self) -> Result<String, String> {
        let guard = lock_unpoison(&self.replay);
        let rp = guard
            .as_ref()
            .ok_or_else(|| "replay buffer is not running".to_string())?;
        let seq = rp.ipc_seq.fetch_add(1, Ordering::Relaxed) + 1;
        if rp.ipc_socket.exists() {
            if let Ok(reply) = send_gsr_ipc(
                &rp.ipc_socket,
                seq,
                "save-replay",
                None,
                Duration::from_secs(5),
            ) {
                if let Some(saved) = reply.data.as_ref().and_then(|v| v.as_str()) {
                    return Ok(saved.to_string());
                }
                return Ok(rp.output_dir.to_string_lossy().into_owned());
            }
        }
        if !signal_child(&rp.child, rustix::process::Signal::USR1) {
            return Err("replay process did not accept save signal".into());
        }
        Ok(rp.output_dir.to_string_lossy().into_owned())
    }

    pub fn stop_replay(&self) -> Result<RecordingStatus, String> {
        let mut guard = lock_unpoison(&self.replay);
        if let Some(mut rp) = guard.take() {
            rp.stop_and_reap();
        }
        drop(guard);
        Ok(self.status())
    }
}

pub fn resolve_audio_tracks(
    audio: &str,
    system_device: Option<&str>,
    mic_device: Option<&str>,
    app_audio: Option<&str>,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let sys = app_audio
        .filter(|s| !s.is_empty())
        .map(|a| format!("app:{a}"))
        .or_else(|| system_device.filter(|s| !s.is_empty()).map(str::to_string))
        .unwrap_or_else(|| "default_output".to_string());
    let mic = mic_device
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "default_input".to_string());

    match audio {
        "system" => out.push((sys, "system".into())),
        "mic" => out.push((mic, "mic".into())),
        "both" => {
            out.push((format!("{sys}|{mic}"), "mix".into()));
            out.push((sys, "system".into()));
            out.push((mic, "mic".into()));
        }
        _ => {}
    }
    out
}

pub fn scale_logical_rect_for_monitor(rect: &Rect, monitors: &[HyprMonitor]) -> Rect {
    let cx = rect.x + rect.width / 2;
    let cy = rect.y + rect.height / 2;
    let mon = monitors.iter().find(|m| {
        let lr = m.logical_rect();
        cx >= lr.x && cx < lr.x + lr.width && cy >= lr.y && cy < lr.y + lr.height
    });
    let Some(m) = mon else {
        return *rect;
    };
    let s = if m.scale > 0.0 { m.scale } else { 1.0 };
    if (s - 1.0).abs() < 0.001 {
        return *rect;
    }
    let lr = m.logical_rect();
    let rel_x = ((rect.x - lr.x) as f64 * s).round() as i32;
    let rel_y = ((rect.y - lr.y) as f64 * s).round() as i32;
    let pw = ((rect.width as f64 * s).round() as i32).max(2) & !1;
    let ph = ((rect.height as f64 * s).round() as i32).max(2) & !1;
    Rect {
        x: m.x + rel_x,
        y: m.y + rel_y,
        width: pw.max(2),
        height: ph.max(2),
    }
}

pub fn build_gsr_args(
    window_arg: &str,
    opts: &RecordStartOptions,
    out_path: &Path,
    rect: Rect,
) -> Vec<String> {
    build_gsr_args_with_ipc(window_arg, opts, out_path, rect, None).0
}

pub fn build_gsr_args_with_ipc(
    window_arg: &str,
    opts: &RecordStartOptions,
    out_path: &Path,
    rect: Rect,
    ipc_socket: Option<&Path>,
) -> (Vec<String>, Vec<String>) {
    let clamped_fps = normalize_fps(opts.fps);
    // gpu-screen-recorder `-keyint` takes seconds, not frames; 1s keeps seeking and cuts instant.
    let keyint = "1".to_string();
    let (codec, pixfmt, quality) = match opts.preset.as_str() {
        "sharp" => ("hevc", "yuv444", "very_high"),
        "showcase" => ("av1", "yuv420", "very_high"),
        "hdr" => ("hevc_hdr", "yuv420", "very_high"),
        _ => ("h264", "yuv420", "very_high"),
    };
    let mut args = vec![
        "-w".into(),
        window_arg.into(),
        "-f".into(),
        clamped_fps.to_string(),
        "-k".into(),
        codec.into(),
        "-pixfmt".into(),
        pixfmt.into(),
        "-q".into(),
        quality.into(),
        "-cr".into(),
        "limited".into(),
        "-fm".into(),
        "cfr".into(),
        "-keyint".into(),
        keyint,
        "-c".into(),
        "mp4".into(),
        "-ffmpeg-opts".into(),
        "movflags=+hybrid_fragmented+frag_keyframe".into(),
        "-write-first-frame-ts".into(),
        "yes".into(),
        "-cursor".into(),
        "no".into(),
    ];
    if let Some(sock) = ipc_socket {
        args.push("-ipc".into());
        args.push(sock.to_string_lossy().into_owned());
    }
    if window_arg == "portal" {
        let token_path = reaper_runtime_dir().join("portal-session.token");
        args.push("-restore-portal-session".into());
        args.push("yes".into());
        args.push("-portal-session-token-filepath".into());
        args.push(token_path.to_string_lossy().into_owned());
    }
    if window_arg == "region" {
        args.push("-region".into());
        args.push(format!(
            "{}x{}+{}+{}",
            rect.width.max(2),
            rect.height.max(2),
            rect.x,
            rect.y
        ));
    }
    let resolved = resolve_audio_tracks(
        &opts.audio,
        opts.system_audio_device.as_deref(),
        opts.mic_audio_device.as_deref(),
        opts.app_audio.as_deref(),
    );
    let mut track_names = Vec::new();
    for (flag_val, label) in resolved {
        args.push("-a".into());
        args.push(flag_val);
        track_names.push(label);
    }
    args.push("-o".into());
    args.push(out_path.to_string_lossy().into_owned());
    (args, track_names)
}

pub(crate) fn probe_video_metadata(path: &Path) -> Option<(u32, u32, u64)> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height:format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let w = v["streams"][0]["width"].as_u64()? as u32;
    let h = v["streams"][0]["height"].as_u64()? as u32;
    let dur_s = v["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    Some((w.max(2), h.max(2), (dur_s * 1000.0).round() as u64))
}

fn patch_project_derivatives(
    project_id: &str,
    proxy: Option<&PathBuf>,
    peaks: Option<&PathBuf>,
    poster: Option<&PathBuf>,
    on_change: &Option<CatalogCallback>,
) {
    if proxy.is_none() && peaks.is_none() && poster.is_none() {
        return;
    }
    let pdir = projects_dir();
    for _ in 0..4 {
        let Ok(ReaperProject::Video(mut vp)) = crate::project::load_project(&pdir, project_id)
        else {
            return;
        };
        let expected = Some(vp.revision);
        if let Some(p) = proxy {
            let ps = p.to_string_lossy().into_owned();
            vp.proxy_path = Some(ps.clone());
            for tr in &mut vp.monitor_tracks {
                if tr.video_path == vp.video_path {
                    tr.proxy_path = Some(ps.clone());
                }
            }
        }
        if let Some(p) = peaks {
            vp.peaks_path = Some(p.to_string_lossy().into_owned());
        }
        if let Some(p) = poster {
            vp.poster_path = Some(p.to_string_lossy().into_owned());
        }
        match save_project_cas(&pdir, &ReaperProject::Video(vp), expected) {
            Ok(_) => {
                if let Some(cb) = on_change {
                    cb();
                }
                return;
            }
            Err(crate::project::SaveError::Conflict { .. }) => {
                thread::sleep(Duration::from_millis(80));
            }
            Err(_) => return,
        }
    }
}

/// The proxies, filmstrip, camera join and packed camera preview on one thread, poster and
/// peaks on another, so a long peaks pass never delays what the studio plays.
fn spawn_post_capture_jobs(
    project_id: String,
    video_path: PathBuf,
    on_change: Option<CatalogCallback>,
) {
    let proxy_job = BackgroundJob::start();
    let (proxy_id, proxy_source, proxy_change) =
        (project_id.clone(), video_path.clone(), on_change.clone());
    thread::spawn(move || {
        let _job = proxy_job;
        let proxy = generate_preview_proxy(&proxy_source, &proxy_id);
        patch_project_derivatives(&proxy_id, proxy.as_ref(), None, None, &proxy_change);
        crate::filmstrip::filmstrip_job(&proxy_id);
        generate_monitor_proxies(&proxy_id, &proxy_change);
        join_pending_camera(&proxy_id, &proxy_change);
        build_and_store_preview(&proxy_id, &proxy_change);
    });
    let job = BackgroundJob::start();
    thread::spawn(move || {
        let _job = job;
        let poster = generate_poster_frame(&video_path, &project_id);
        patch_project_derivatives(&project_id, None, None, poster.as_ref(), &on_change);
        let peaks = generate_audio_peaks(&video_path, &project_id, 600);
        patch_project_derivatives(&project_id, None, peaks.as_ref(), None, &on_change);
    });
}

static PREVIEWS_BUILDING: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Builds the packed camera preview for a take that has a camera and none yet, in the
/// background. Returns false when there is nothing to build or a build is already running.
fn spawn_preview_video_job(project_id: &str, on_change: Option<CatalogCallback>) -> bool {
    let Ok(ReaperProject::Video(vp)) = crate::project::load_project(&projects_dir(), project_id)
    else {
        return false;
    };
    if vp.webcam_path.is_none()
        || vp
            .preview_video
            .as_ref()
            .is_some_and(|p| Path::new(&p.path).is_file())
    {
        return false;
    }
    if lock_unpoison(&PREVIEWS_BUILDING)
        .iter()
        .any(|id| id == project_id)
    {
        return false;
    }
    let job = BackgroundJob::start();
    let project_id = project_id.to_string();
    thread::spawn(move || {
        let _job = job;
        build_and_store_preview(&project_id, &on_change);
    });
    true
}

fn build_and_store_preview(project_id: &str, on_change: &Option<CatalogCallback>) {
    {
        let mut building = lock_unpoison(&PREVIEWS_BUILDING);
        if building.iter().any(|id| id == project_id) {
            return;
        }
        building.push(project_id.to_string());
    }
    let built = match crate::project::load_project(&projects_dir(), project_id) {
        Ok(ReaperProject::Video(vp)) => crate::preview::build_preview_video(&vp),
        _ => Ok(None),
    };
    lock_unpoison(&PREVIEWS_BUILDING).retain(|id| id != project_id);
    match built {
        Ok(Some(preview)) => {
            patch_video_project(project_id, on_change, |vp| {
                vp.preview_video = Some(preview.clone());
            });
        }
        Ok(None) => {}
        Err(e) => eprintln!("reaper: {e}"),
    }
}

/// Joins camera parts a failed join left separate, then drops them from the project.
fn join_pending_camera(project_id: &str, on_change: &Option<CatalogCallback>) {
    let Ok(ReaperProject::Video(vp)) = crate::project::load_project(&projects_dir(), project_id)
    else {
        return;
    };
    let Some(first) = vp
        .webcam_path
        .as_deref()
        .filter(|_| !vp.camera_parts.is_empty())
    else {
        return;
    };
    let parts: Vec<PathBuf> = vp.camera_parts.iter().map(PathBuf::from).collect();
    if let Err(e) = crate::camera_rec::join_pending(Path::new(first), &parts) {
        eprintln!("reaper: camera parts still unjoined: {e}");
        return;
    }
    let joined = vp.camera_parts.clone();
    if patch_video_project(project_id, on_change, |vp| {
        vp.camera_parts.retain(|p| !joined.contains(p));
    }) {
        for part in &parts {
            let _ = fs::remove_file(part);
        }
    }
}

/// Applies `edit` to the stored project, retrying when a client save lands in between;
/// true once it is saved.
fn patch_video_project(
    project_id: &str,
    on_change: &Option<CatalogCallback>,
    edit: impl Fn(&mut crate::project::VideoProject),
) -> bool {
    let pdir = projects_dir();
    for _ in 0..4 {
        let Ok(ReaperProject::Video(mut vp)) = crate::project::load_project(&pdir, project_id)
        else {
            return false;
        };
        let expected = Some(vp.revision);
        edit(&mut vp);
        match save_project_cas(&pdir, &ReaperProject::Video(vp), expected) {
            Ok(_) => {
                if let Some(cb) = on_change {
                    cb();
                }
                return true;
            }
            Err(crate::project::SaveError::Conflict { .. }) => {
                thread::sleep(Duration::from_millis(80));
            }
            Err(_) => return false,
        }
    }
    false
}

fn generate_poster_frame(video_path: &Path, project_id: &str) -> Option<PathBuf> {
    let poster_path = media_dir().join(format!("{project_id}.poster.jpg"));
    let ok = pdeathsig_command("ffmpeg")
        .args(["-y", "-loglevel", "error", "-ss", "0.25", "-i"])
        .arg(video_path)
        .args(["-frames:v", "1", "-vf", "scale=640:-2", "-q:v", "4"])
        .arg(&poster_path)
        .status()
        .is_ok_and(|s| s.success());
    (ok && poster_path.exists()).then_some(poster_path)
}

pub fn generate_audio_peaks(
    video_path: &Path,
    project_id: &str,
    buckets: usize,
) -> Option<PathBuf> {
    let mut child = pdeathsig_command("ffmpeg")
        .args(["-loglevel", "error", "-i"])
        .arg(video_path)
        .args(["-vn", "-ac", "1", "-ar", "8000", "-f", "s16le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut runs = PeakRuns::default();
    let read = child
        .stdout
        .take()
        .map(|mut stdout| runs.read_s16(&mut stdout));
    if !matches!(read, Some(Ok(()))) {
        let _ = child.kill();
    }
    let _ = child.wait();
    let peaks = runs.buckets(buckets)?;
    let peaks_path = media_dir().join(format!("{project_id}.peaks.json"));
    let json = serde_json::to_string(&peaks).ok()?;
    write_file_durable(&peaks_path, json.as_bytes()).ok()?;
    Some(peaks_path)
}

/// `ffmpeg` at low priority, so a proxy encode leaves the Studio responsive.
pub(crate) fn low_priority_ffmpeg() -> Command {
    if Path::new("/usr/bin/nice").is_file() {
        let mut cmd = pdeathsig_command("/usr/bin/nice");
        cmd.args(["-n", "10", "ffmpeg"]);
        cmd
    } else {
        pdeathsig_command("ffmpeg")
    }
}

/// Loudest sample over runs of `width` samples, read as the audio streams in. Past
/// `PeakRuns::LIMIT` runs, neighbours merge and `width` doubles, so a 45 minute take
/// keeps the same few hundred kilobytes as a one minute one. Short takes keep every
/// sample.
struct PeakRuns {
    width: usize,
    runs: Vec<f32>,
    current: f32,
    filled: usize,
    samples: usize,
}

impl Default for PeakRuns {
    fn default() -> Self {
        Self {
            width: 1,
            runs: Vec::new(),
            current: 0.0,
            filled: 0,
            samples: 0,
        }
    }
}

impl PeakRuns {
    const LIMIT: usize = 1 << 16;

    fn push(&mut self, v: f32) {
        self.current = self.current.max(v);
        self.filled += 1;
        self.samples += 1;
        if self.filled < self.width {
            return;
        }
        self.runs.push(self.current);
        self.current = 0.0;
        self.filled = 0;
        if self.runs.len() == Self::LIMIT {
            let merged: Vec<f32> = self
                .runs
                .as_chunks::<2>()
                .0
                .iter()
                .map(|[a, b]| a.max(*b))
                .collect();
            self.runs = merged;
            self.width *= 2;
        }
    }

    fn read_s16(&mut self, from: &mut impl Read) -> std::io::Result<()> {
        let mut buf = vec![0u8; 64 * 1024];
        let mut carry: Option<u8> = None;
        loop {
            let n = match from.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            let mut bytes = &buf[..n];
            if let Some(lo) = carry.take() {
                self.push((f32::from(i16::from_le_bytes([lo, bytes[0]])) / 32768.0).abs());
                bytes = &bytes[1..];
            }
            let (pairs, rest) = bytes.as_chunks::<2>();
            for pair in pairs {
                self.push((f32::from(i16::from_le_bytes(*pair)) / 32768.0).abs());
            }
            carry = rest.first().copied();
        }
    }

    /// `buckets` (64 to 1200) loudness bars, square-root scaled against the loudest.
    fn buckets(&self, buckets: usize) -> Option<Vec<f32>> {
        let sample_count = self.samples;
        if sample_count < 64 {
            return None;
        }
        let mut runs = self.runs.clone();
        if self.filled > 0 {
            runs.push(self.current);
        }
        let n = buckets.clamp(64, 1200);
        let step = (sample_count / n).max(1);
        let w = self.width;
        let mut peaks = Vec::with_capacity(n);
        let mut max_val = 0.0f32;
        for i in 0..n {
            let start = (i * step).min(sample_count);
            let end = ((i + 1) * step).min(sample_count);
            let first = start / w;
            let last = end.div_ceil(w).min(runs.len());
            let peak = runs
                .get(first..last)
                .unwrap_or_default()
                .iter()
                .fold(0.0f32, |m, v| m.max(*v));
            peaks.push(peak);
            max_val = max_val.max(peak);
        }
        if max_val > 0.0 {
            for p in &mut peaks {
                *p = ((*p / max_val).sqrt() * 1000.0).round() / 1000.0;
            }
        }
        Some(peaks)
    }
}

fn generate_preview_proxy(video_path: &Path, project_id: &str) -> Option<PathBuf> {
    let out = media_dir().join(format!("{project_id}.proxy.mp4"));
    encode_scrub_proxy(video_path, &out, true).then_some(out)
}

/// Encodes `src` as a scrubbing proxy at `out`: H.264 4:2:0, no B-frames, a keyframe
/// every half second, at most 720 lines, moov first. NVENC, then VA-API, then x264.
fn encode_scrub_proxy(src: &Path, out: &Path, with_audio: bool) -> bool {
    let tmp = out.with_extension(format!("{}.part.mp4", uuid::Uuid::new_v4().simple()));
    let gop = (probe_frame_rate(src).unwrap_or(30.0) / 2.0)
        .round()
        .max(1.0)
        .to_string();
    let common = |cmd: &mut Command, vf: &str| {
        cmd.arg("-i").arg(src).args(["-map", "0:v:0"]);
        if with_audio {
            cmd.args(["-map", "0:a?", "-c:a", "aac", "-b:a", "128k"]);
        } else {
            cmd.arg("-an");
        }
        cmd.args(["-vf", vf, "-bf", "0", "-g", &gop, "-keyint_min", &gop])
            .args(["-movflags", "+faststart"]);
    };
    let mut attempts: Vec<Command> = Vec::new();
    {
        let mut cmd = low_priority_ffmpeg();
        cmd.args(["-y", "-loglevel", "error"]);
        common(&mut cmd, "scale=-2:min(ih\\,720),format=yuv420p");
        cmd.args(["-c:v", "h264_nvenc", "-preset", "p1", "-cq", "23"]);
        attempts.push(cmd);
    }
    if let Some((dev, driver)) = find_vaapi_render_node() {
        let mut cmd = low_priority_ffmpeg();
        if let Some(drv) = driver {
            cmd.env("LIBVA_DRIVER_NAME", drv);
        }
        cmd.args(["-y", "-loglevel", "error", "-vaapi_device"])
            .arg(&dev);
        common(&mut cmd, "scale=-2:min(ih\\,720),format=nv12,hwupload");
        cmd.args(["-c:v", "h264_vaapi", "-qp", "23"]);
        attempts.push(cmd);
    }
    {
        let mut cmd = low_priority_ffmpeg();
        cmd.args(["-y", "-loglevel", "error"]);
        common(&mut cmd, "scale=-2:min(ih\\,720),format=yuv420p");
        cmd.args([
            "-c:v", "libx264", "-preset", "veryfast", "-crf", "23", "-pix_fmt", "yuv420p",
        ]);
        attempts.push(cmd);
    }
    for mut cmd in attempts {
        let ok = cmd
            .arg(&tmp)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok && fs::metadata(&tmp).is_ok_and(|m| m.len() > 0) && fs::rename(&tmp, out).is_ok() {
            return true;
        }
        let _ = fs::remove_file(&tmp);
    }
    false
}

fn probe_frame_rate(path: &Path) -> Option<f64> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=avg_frame_rate",
        ])
        .args(["-of", "default=nw=1:nk=1"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (n, d) = text.trim().split_once('/')?;
    let fps = n.parse::<f64>().ok()? / d.parse::<f64>().ok()?;
    (fps.is_finite() && fps > 0.0).then_some(fps)
}

/// A proxy for every monitor track that has none, so switching monitors in the studio
/// never decodes a full-resolution 4:4:4 recording.
fn generate_monitor_proxies(project_id: &str, on_change: &Option<CatalogCallback>) {
    let Ok(ReaperProject::Video(vp)) = crate::project::load_project(&projects_dir(), project_id)
    else {
        return;
    };
    let mut made: Vec<(String, String)> = Vec::new();
    for (i, track) in vp.monitor_tracks.iter().enumerate() {
        if track.proxy_path.is_some() {
            continue;
        }
        let proxy = if track.video_path == vp.video_path {
            vp.proxy_path.clone()
        } else {
            let out = media_dir().join(format!("{project_id}.mon-{i}.proxy.mp4"));
            encode_scrub_proxy(Path::new(&track.video_path), &out, false)
                .then(|| out.to_string_lossy().into_owned())
        };
        if let Some(proxy) = proxy {
            made.push((track.name.clone(), proxy));
        }
    }
    if made.is_empty() {
        return;
    }
    patch_video_project(project_id, on_change, |vp| {
        for track in &mut vp.monitor_tracks {
            if track.proxy_path.is_none() {
                if let Some((_, p)) = made.iter().find(|(n, _)| *n == track.name) {
                    track.proxy_path = Some(p.clone());
                }
            }
        }
    });
}

pub fn parse_slurp_rect(raw: &str) -> Option<Rect> {
    let (pos, dim) = raw.trim().split_once(' ')?;
    let (xs, ys) = pos.split_once(',')?;
    let (ws, hs) = dim.split_once('x')?;
    Some(Rect {
        x: xs.parse().ok()?,
        y: ys.parse().ok()?,
        width: ws.parse().ok()?,
        height: hs.parse().ok()?,
    })
}

pub fn copy_png_to_clipboard(path: &Path) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    copy_png_bytes_to_clipboard(&bytes)
}

pub fn copy_png_bytes_to_clipboard(bytes: &[u8]) -> Result<(), String> {
    let mut cmd = if is_systemd_user_active() {
        let mut scoped = Command::new("systemd-run");
        scoped.args([
            "--user",
            "--scope",
            "--collect",
            "--quiet",
            "--description=Reaper Clipboard",
            "--",
            "wl-copy",
            "--type",
            "image/png",
        ]);
        scoped
    } else {
        let mut plain = Command::new("wl-copy");
        plain.args(["--type", "image/png"]);
        plain
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("wl-copy failed: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(bytes).map_err(|e| e.to_string())?;
    }
    let st = child.wait().map_err(|e| e.to_string())?;
    if !st.success() {
        return Err("wl-copy exited non-zero".into());
    }
    Ok(())
}

pub fn read_png_dimensions(path: &Path) -> Option<(u32, u32)> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() < 24 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_shapes_normalize_and_infer_from_whole_class_tokens() {
        assert_eq!(normalize_cursor_shape(" Left_Ptr "), Some("default"));
        assert_eq!(normalize_cursor_shape("hand2"), Some("pointer"));
        assert_eq!(normalize_cursor_shape("XTERM"), Some("ibeam"));
        assert_eq!(normalize_cursor_shape("spotlight"), Some("dot"));
        assert_eq!(normalize_cursor_shape("wait"), None);
        assert_eq!(normalize_cursor_shape(""), None);

        for class in [
            "kitty",
            "Alacritty",
            "com.mitchellh.ghostty",
            "footclient",
            "org.wezfurlong.wezterm",
            "org.kde.konsole",
            "Code",
            "code-oss",
            "VSCodium",
            "Cursor",
            "dev.zed.Zed",
            "sublime_text",
            "org.gnome.Terminal",
        ] {
            assert_eq!(infer_cursor_shape(class, false), "ibeam", "{class}");
            assert_eq!(infer_cursor_shape(class, true), "ibeam", "{class}");
        }
        for class in [
            "firefox",
            "xcode-like-viewer",
            "footage-player",
            "",
            "kdenlive",
        ] {
            assert_eq!(infer_cursor_shape(class, false), "default", "{class}");
            assert_eq!(infer_cursor_shape(class, true), "pointer", "{class}");
        }
    }

    #[test]
    fn portal_only_builds_portal_args_for_any_requested_source() -> Result<(), String> {
        let target = recording_portal_target(false, true).ok_or("missing portal target")?;
        assert_eq!(recording_portal_target(true, false), Some(target));
        assert_eq!(recording_portal_target(false, false), None);
        for source in ["region", "window", "screen"] {
            let opts: RecordStartOptions = serde_json::from_value(serde_json::json!({
                "source": source,
                "display": "absent",
                "follow_monitor": true,
            }))
            .map_err(|err| err.to_string())?;
            let args = build_gsr_args(
                target,
                &opts,
                Path::new("output.mp4"),
                Rect {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                },
            );
            assert_eq!(&args[..2], ["-w", "portal"]);
            assert!(!args.iter().any(|arg| arg == "-region"));
            assert!(args
                .windows(2)
                .any(|w| w == ["-restore-portal-session", "yes"]));
            assert!(args
                .iter()
                .any(|arg| arg == "-portal-session-token-filepath"));
        }
        assert!(!cursor_is_baked_in("portal", Some(false), || true));
        assert!(cursor_is_baked_in("DP-3", Some(false), || false));
        assert!(!cursor_is_baked_in("eDP-1", Some(true), || true));
        Ok(())
    }

    #[test]
    fn a_take_claims_its_name_alone_and_gives_it_back_if_it_never_starts() -> std::io::Result<()> {
        let base =
            std::env::temp_dir().join(format!("reaper-claim-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&base)?;
        let first = TakeClaim::new(&base).map_err(std::io::Error::other)?;
        let second = TakeClaim::new(&base).map_err(std::io::Error::other)?;
        assert_ne!(first.id, second.id);
        assert_eq!(first.id.len(), "vid-".len() + 16);
        let journal = first.journal.clone();
        let started = second.journal.clone();
        assert!(fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&journal)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists));
        drop(first);
        assert!(!journal.exists(), "a start that gave up leaves no journal");
        fs::write(&started, b"{}")?;
        second.keep();
        assert!(started.exists(), "a started take keeps its journal");
        let third = TakeClaim::new(&base).map_err(std::io::Error::other)?;
        let written = third.journal.clone();
        fs::write(&written, b"{}")?;
        drop(third);
        assert!(
            written.exists(),
            "a written journal is never removed by the claim"
        );
        fs::remove_dir_all(&base)
    }

    #[test]
    fn monitors_whose_names_clean_to_the_same_file_get_their_own() {
        let mut used = HashSet::new();
        let stems: Vec<String> = ["DP 1", "DP_1", "DP?1", "HDMI-A-1", "DP_1-2"]
            .iter()
            .map(|name| monitor_file_stem(name, &mut used))
            .collect();
        assert_eq!(stems, ["DP_1", "DP_1-2", "DP_1-3", "HDMI-A-1", "DP_1-2-2"]);
    }

    #[test]
    fn a_take_records_and_saves_one_frame_rate() -> Result<(), String> {
        assert_eq!(normalize_fps(0), 60);
        assert_eq!(normalize_fps(10), 24);
        assert_eq!(normalize_fps(144), 144);
        assert_eq!(normalize_fps(1000), 240);
        for (asked, recorded) in [(0, "60"), (10, "24"), (30, "30"), (500, "240")] {
            let opts: RecordStartOptions =
                serde_json::from_value(serde_json::json!({ "source": "screen", "fps": asked }))
                    .map_err(|err| err.to_string())?;
            let args = build_gsr_args(
                "screen",
                &opts,
                Path::new("output.mp4"),
                Rect {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                },
            );
            let rate = args
                .iter()
                .position(|arg| arg == "-f")
                .and_then(|i| args.get(i + 1))
                .ok_or("no -f")?;
            assert_eq!(rate, recorded, "asked for {asked}");
            assert_eq!(normalize_fps(asked).to_string(), *rate);
        }
        Ok(())
    }

    #[test]
    fn detects_one_pixel_cursor_motion_at_1080p() {
        let previous = Some((0.5, 0.5));
        assert!(cursor_moved(previous, 0.5 + 1.0 / 1920.0, 0.5));
        assert!(cursor_moved(previous, 0.5, 0.5 + 1.0 / 1080.0));
        assert!(!cursor_moved(previous, 0.5, 0.5));
        assert!(!cursor_moved(previous, 0.5 + 0.0001, 0.5));
        assert!(cursor_moved(None, 0.5, 0.5));
    }

    #[test]
    fn a_monitor_whose_recorder_dies_is_marked_lost_and_the_take_goes_on() -> std::io::Result<()> {
        let base =
            std::env::temp_dir().join(format!("reaper-lost-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&base)?;
        let rect = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let dying = Command::new("sh")
            .args(["-c", "echo 'output disconnected' >&2; exit 3"])
            .stderr(File::create(base.join("mon.log"))?)
            .spawn()?;
        let ctrl = RecorderController::new();
        *lock_unpoison(&ctrl.active) = Some(ActiveRecording {
            created_at: now_iso(),
            project_id: "take".into(),
            video_path: base.join("take.mp4"),
            telemetry_path: base.join("take.kcap.json"),
            log_path: base.join("take.log"),
            marker: Arc::new(Mutex::new(RecordingMarker {
                path: base.join("marker"),
                id: "take".into(),
                since: 0,
                target: "the screen".into(),
                pid: 0,
                paused_total_ms: 0,
                connector: String::new(),
                mode: "display",
                paused_since: Some(0),
                stopping: false,
                closed: false,
            })),
            sidecar_path: base.join("take.active.json"),
            ipc_socket: base.join("take.sock"),
            child: Command::new("sleep").arg("30").spawn()?,
            extra_monitors: vec![ExtraMonitorRecorder {
                name: "HDMI-A-1".into(),
                rect,
                width: 1920,
                height: 1080,
                video_path: base.join("take.mon-HDMI-A-1.mp4"),
                ipc_socket: base.join("mon.sock"),
                log_path: base.join("mon.log"),
                child: dying,
                lost_at_ms: None,
            }],
            primary_monitor_name: Some("DP-1".into()),
            primary_monitor_rect: rect,
            camera: None,
            started_at: Instant::now(),
            started_realtime_us: 0,
            paused_at: None,
            paused_total_ms: Arc::new(AtomicU64::new(0)),
            paused_flag: Arc::new(AtomicBool::new(false)),
            source: CaptureSource::Screen,
            fps: 60,
            preset: "share".into(),
            width: 1920,
            height: 1080,
            logical_bounds: rect,
            auto_zoom: false,
            webcam_enabled: false,
            cursor_baked_in: false,
            audio_tracks: Vec::new(),
            stop_telemetry: Arc::new(AtomicBool::new(false)),
            samples: Arc::default(),
            keystrokes: Arc::default(),
            monitor_switches: Arc::default(),
            ipc_seq: AtomicU64::new(0),
            live: AtomicBool::new(false),
            mic_device: None,
            pause_acknowledgements: Vec::new(),
            surface_tracker: SurfaceTracker::disabled(),
        });
        thread::sleep(Duration::from_millis(300));
        assert!(ctrl.status().recording, "the take goes on");
        let journal: ActiveRecordingSidecar =
            serde_json::from_slice(&fs::read(base.join("take.active.json"))?)?;
        let lost = journal.extra_monitors[0].track.lost_at_ms;
        assert!(
            lost.is_some_and(|ms| ms < 5_000),
            "journalled as lost: {lost:?}"
        );
        let again = ctrl.status();
        assert!(again.recording);
        let still: ActiveRecordingSidecar =
            serde_json::from_slice(&fs::read(base.join("take.active.json"))?)?;
        assert_eq!(
            still.extra_monitors[0].track.lost_at_ms, lost,
            "stamped once"
        );
        drop(lock_unpoison(&ctrl.active).take());
        let _ = fs::remove_dir_all(&base);
        Ok(())
    }

    #[test]
    fn events_keep_their_place_when_the_wall_clock_steps() {
        let anchor = TakeAnchor {
            realtime_us: 1_764_770_000_000_000,
            mono_us: Some(50_000_000),
        };
        let stepped_back = 1_764_770_000_000_000 - 30_000_000;
        assert_eq!(anchor.since_ms(stepped_back, 52_500_000), 2_500);
        assert_eq!(
            anchor.since_ms(stepped_back + 90_000_000, 54_000_000),
            4_000
        );
        let wall_only = TakeAnchor {
            mono_us: None,
            ..anchor
        };
        assert_eq!(wall_only.since_ms(1_764_770_001_200_000, 52_500_000), 1_200);
        assert!(now_mono_us() > 0);
        let before = now_mono_us();
        assert!(now_mono_us() >= before);
    }

    const STOP_STEPS: &[&str] = &[
        "before-stop",
        "recorders-stopped",
        "telemetry-written",
        "camera-joined",
        "project-saved",
        "camera-leftovers-removed",
        "journal-retired",
        "saved-marker",
        "returned",
    ];

    const RECOVERY_STEPS: &[Option<&str>] = &[
        None,
        Some("recovery-primary-salvaged"),
        Some("recovery-camera-assembled"),
        Some("recovery-monitors-salvaged"),
        Some("recovery-project-created"),
        Some("recovery-leftovers-removed"),
    ];

    const KILL_ID: &str = "vid-killtest";

    /// Runs inside a child of the kill test (`REAPER_KILL_ROLE`): records a take with an
    /// extra monitor and a camera into `REAPER_DATA_DIR` and stops it, or recovers that
    /// folder, until `REAPER_KILL_AT` kills it.
    #[test]
    fn kill_harness_child() {
        match std::env::var("REAPER_KILL_ROLE").as_deref() {
            Ok("take") => kill_harness_take(),
            Ok("recover") => {
                recover_orphaned_recordings_in(
                    &media_dir(),
                    &projects_dir(),
                    &recording_marker_path(),
                    false,
                    true,
                );
            }
            _ => {}
        }
    }

    fn kill_harness_take() {
        let mdir = media_dir();
        let run = reaper_runtime_dir();
        let stamp = |video: &Path| {
            fs::write(
                first_frame_path(video),
                format!("{} {}\n", now_mono_us(), now_realtime_us()),
            )
            .unwrap();
        };
        let video = mdir.join(format!("{KILL_ID}.mp4"));
        let monitor = mdir.join(format!("{KILL_ID}.mon-HDMI-A-1.mp4"));
        let camera = crate::camera_rec::CameraRecorder::start(
            crate::camera_rec::CameraInput::Clock,
            mdir.join(format!("{KILL_ID}.cam.mp4")),
        )
        .expect("camera starts");
        let started_realtime_us = now_realtime_us();
        stamp(&video);
        stamp(&monitor);
        make_video(&video, 3.0, true);
        make_video(&monitor, 3.0, true);
        thread::sleep(Duration::from_millis(2500));
        let rect = Rect {
            x: 0,
            y: 0,
            width: 160,
            height: 90,
        };
        let sample = |ms: u64, x: f64| TimedCursorSample {
            realtime_us: started_realtime_us + ms * 1000,
            mono_us: 0,
            paused_offset_ms: 0,
            x,
            y: 0.5,
            clicked: false,
            button: None,
            monitor: None,
            shape: None,
        };
        let ctrl = RecorderController::new();
        *lock_unpoison(&ctrl.active) = Some(ActiveRecording {
            created_at: now_iso(),
            project_id: KILL_ID.into(),
            video_path: video.clone(),
            telemetry_path: mdir.join(format!("{KILL_ID}.kcap.json")),
            log_path: mdir.join(format!("{KILL_ID}.gsr.log")),
            marker: Arc::new(Mutex::new(RecordingMarker {
                path: recording_marker_path(),
                id: KILL_ID.into(),
                since: 0,
                target: "the screen".into(),
                pid: 0,
                paused_total_ms: 0,
                connector: "DP-1".into(),
                mode: "display",
                paused_since: None,
                stopping: false,
                closed: false,
            })),
            sidecar_path: mdir.join(format!("{KILL_ID}.active.json")),
            ipc_socket: run.join(format!("gsr-{KILL_ID}.sock")),
            child: Command::new("sleep").arg("30").spawn().unwrap(),
            extra_monitors: vec![ExtraMonitorRecorder {
                name: "HDMI-A-1".into(),
                rect,
                width: 160,
                height: 90,
                video_path: monitor,
                ipc_socket: run.join(format!("gsr-{KILL_ID}-mon.sock")),
                log_path: mdir.join(format!("{KILL_ID}.mon-HDMI-A-1.gsr.log")),
                child: Command::new("sleep").arg("30").spawn().unwrap(),
                lost_at_ms: None,
            }],
            primary_monitor_name: Some("DP-1".into()),
            primary_monitor_rect: rect,
            camera: Some(camera),
            started_at: Instant::now(),
            started_realtime_us,
            paused_at: None,
            paused_total_ms: Arc::new(AtomicU64::new(0)),
            paused_flag: Arc::new(AtomicBool::new(false)),
            source: CaptureSource::Screen,
            fps: 30,
            preset: "share".into(),
            width: 160,
            height: 90,
            logical_bounds: rect,
            auto_zoom: true,
            webcam_enabled: true,
            cursor_baked_in: false,
            audio_tracks: Vec::new(),
            stop_telemetry: Arc::new(AtomicBool::new(false)),
            samples: Arc::new(Mutex::new(vec![sample(400, 0.2), sample(1600, 0.8)])),
            keystrokes: Arc::default(),
            monitor_switches: Arc::default(),
            ipc_seq: AtomicU64::new(0),
            live: AtomicBool::new(true),
            mic_device: None,
            pause_acknowledgements: Vec::new(),
            surface_tracker: SurfaceTracker::disabled(),
        });
        if let Some(rec) = lock_unpoison(&ctrl.active).as_ref() {
            rec.write_journal();
        }
        commit_point("before-stop");
        let saved = ctrl.stop_recording();
        assert!(saved.is_ok(), "the take saves: {saved:?}");
        commit_point("returned");
    }

    fn kill_harness_run(root: &Path, role: &str, step: Option<&str>) -> std::process::ExitStatus {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "capture::tests::kill_harness_child",
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .env("REAPER_KILL_ROLE", role)
        .env("REAPER_DATA_DIR", root.join("data"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env_remove("REAPER_KILL_AT")
        .stdout(Stdio::null())
        .stderr(File::create(root.join(format!("{role}.log"))).unwrap());
        if let Some(step) = step {
            cmd.env("REAPER_KILL_AT", step);
        }
        cmd.status().unwrap()
    }

    /// Copies a killed take's data and runtime folders, pointing its journals at the copy.
    fn kill_harness_copy(root: &Path, copy: &Path) {
        fs::create_dir_all(copy).unwrap();
        let (from, to) = (root.join("data"), copy.join("data"));
        let (from, to) = (from.to_string_lossy(), to.to_string_lossy());
        for dir in ["data", "run"] {
            let copied = Command::new("cp")
                .arg("-a")
                .arg(root.join(dir))
                .arg(copy.join(dir))
                .status()
                .is_ok_and(|s| s.success());
            assert!(copied, "copy {dir}");
        }
        for (rel, bytes) in kill_harness_snapshot(&copy.join("data")) {
            if rel.ends_with(".json") {
                let text = String::from_utf8_lossy(&bytes).replace(&*from, &to);
                fs::write(copy.join("data").join(rel), text).unwrap();
            }
        }
    }

    fn kill_harness_snapshot(root: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        let mut files = std::collections::BTreeMap::new();
        let mut dirs = vec![root.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    let rel = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned();
                    files.insert(rel, fs::read(&path).unwrap_or_default());
                }
            }
        }
        files
    }

    /// Kills a take at every step of its stop where something becomes durable, then kills
    /// its first recovery at every step of that, and requires two more restarts to leave
    /// byte-identical data with the take saved once, whole, and nothing quarantined.
    #[test]
    fn a_take_killed_at_any_commit_point_recovers_the_same_project_twice() {
        use std::os::unix::process::ExitStatusExt;
        let base =
            std::env::temp_dir().join(format!("reaper-kill-{}", uuid::Uuid::new_v4().simple()));
        let workers: Vec<_> = STOP_STEPS
            .iter()
            .map(|&step| {
                let root = base.join(step);
                thread::spawn(move || -> Vec<String> {
                    let mut failures = Vec::new();
                    fs::create_dir_all(root.join("data")).unwrap();
                    fs::create_dir_all(root.join("run")).unwrap();
                    let status = kill_harness_run(&root, "take", Some(step));
                    if status.signal() != Some(9) {
                        let log = fs::read_to_string(root.join("take.log")).unwrap_or_default();
                        return vec![format!("{step}: the take was not killed ({status}): {log}")];
                    }
                    for recovery_step in RECOVERY_STEPS {
                        let label = format!("{step} / {}", recovery_step.unwrap_or("recovered"));
                        let copy = root.join(recovery_step.unwrap_or("whole"));
                        kill_harness_copy(&root, &copy);
                        let status = kill_harness_run(&copy, "recover", *recovery_step);
                        let unsaved = STOP_STEPS.iter().position(|s| *s == step)
                            < STOP_STEPS.iter().position(|s| *s == "project-saved");
                        let expected = if unsaved && recovery_step.is_some() {
                            status.signal() == Some(9)
                        } else {
                            status.success()
                        };
                        if !expected {
                            failures.push(format!("{label}: recovery ended with {status}"));
                            continue;
                        }
                        let (mdir, pdir) = (copy.join("data/media"), copy.join("data/projects"));
                        let marker = copy.join("run/reaper/recording.active");
                        recover_orphaned_recordings_in(&mdir, &pdir, &marker, false, true);
                        let first = kill_harness_snapshot(&copy.join("data"));
                        recover_orphaned_recordings_in(&mdir, &pdir, &marker, false, true);
                        let second = kill_harness_snapshot(&copy.join("data"));
                        if first != second {
                            let changed: Vec<_> = first
                                .keys()
                                .chain(second.keys())
                                .filter(|k| first.get(*k) != second.get(*k))
                                .collect();
                            failures.push(format!("{label}: restarts differ in {changed:?}"));
                        }
                        let journals: Vec<_> = first
                            .keys()
                            .filter(|k| k.ends_with(".active.json"))
                            .collect();
                        if !journals.is_empty() {
                            failures.push(format!("{label}: journals left {journals:?}"));
                        }
                        let quarantined: Vec<_> =
                            first.keys().filter(|k| k.contains("quarantine/")).collect();
                        if !quarantined.is_empty() {
                            failures.push(format!("{label}: quarantined {quarantined:?}"));
                        }
                        let project = match crate::project::load_project(&pdir, KILL_ID) {
                            Ok(ReaperProject::Video(project)) => project,
                            other => {
                                failures.push(format!("{label}: no project ({other:?})"));
                                continue;
                            }
                        };
                        let saved = first
                            .keys()
                            .filter(|k| k.starts_with("projects/") && k.ends_with(".reaper.json"))
                            .filter(|k| !k.contains("revisions/"))
                            .count();
                        if saved != 1 {
                            failures.push(format!("{label}: {saved} projects"));
                        }
                        let tracks: Vec<_> = project
                            .monitor_tracks
                            .iter()
                            .map(|t| t.name.as_str())
                            .collect();
                        if tracks != ["DP-1", "HDMI-A-1"] {
                            failures.push(format!("{label}: monitor tracks {tracks:?}"));
                        }
                        let media: Vec<&str> = std::iter::once(project.video_path.as_str())
                            .chain(project.monitor_tracks.iter().map(|t| t.video_path.as_str()))
                            .chain(project.webcam_path.as_deref())
                            .chain(project.camera_parts.iter().map(String::as_str))
                            .collect();
                        for path in media {
                            if !path.starts_with(&*copy.to_string_lossy())
                                || probe_video_metadata(Path::new(path)).is_none()
                            {
                                failures.push(format!("{label}: {path} does not play"));
                            }
                        }
                        if project.webcam_path.is_none() && project.camera_parts.is_empty() {
                            failures.push(format!("{label}: the camera was lost"));
                        }
                    }
                    failures
                })
            })
            .collect();
        let failures: Vec<String> = workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect();
        assert!(
            failures.is_empty(),
            "kept in {} for a look:\n{}",
            base.display(),
            failures.join("\n")
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_take_is_journalled_and_stays_paused_through_sleep() -> std::io::Result<()> {
        let base =
            std::env::temp_dir().join(format!("reaper-sleep-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&base)?;
        let rect = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let ctrl = RecorderController::new();
        assert!(!ctrl.checkpoint_for_sleep(), "nothing to checkpoint");
        fs::write(base.join("take.mp4"), b"frames")?;
        *lock_unpoison(&ctrl.active) = Some(ActiveRecording {
            created_at: now_iso(),
            project_id: "take".into(),
            video_path: base.join("take.mp4"),
            telemetry_path: base.join("take.kcap.json"),
            log_path: base.join("take.log"),
            marker: Arc::new(Mutex::new(RecordingMarker {
                path: base.join("marker"),
                id: "take".into(),
                since: 0,
                target: "the screen".into(),
                pid: 0,
                paused_total_ms: 0,
                connector: String::new(),
                mode: "display",
                paused_since: Some(0),
                stopping: false,
                closed: false,
            })),
            sidecar_path: base.join("take.active.json"),
            ipc_socket: base.join("take.sock"),
            child: Command::new("sleep").arg("30").spawn()?,
            extra_monitors: Vec::new(),
            primary_monitor_name: None,
            primary_monitor_rect: rect,
            camera: None,
            started_at: Instant::now(),
            started_realtime_us: 0,
            paused_at: Some(Instant::now()),
            paused_total_ms: Arc::new(AtomicU64::new(0)),
            paused_flag: Arc::new(AtomicBool::new(true)),
            source: CaptureSource::Screen,
            fps: 60,
            preset: "share".into(),
            width: 1920,
            height: 1080,
            logical_bounds: rect,
            auto_zoom: false,
            webcam_enabled: false,
            cursor_baked_in: false,
            audio_tracks: Vec::new(),
            stop_telemetry: Arc::new(AtomicBool::new(false)),
            samples: Arc::default(),
            keystrokes: Arc::default(),
            monitor_switches: Arc::default(),
            ipc_seq: AtomicU64::new(0),
            live: AtomicBool::new(true),
            mic_device: None,
            pause_acknowledgements: Vec::new(),
            surface_tracker: SurfaceTracker::disabled(),
        });
        assert!(ctrl.checkpoint_for_sleep());
        let journal: ActiveRecordingSidecar =
            serde_json::from_slice(&fs::read(base.join("take.active.json"))?)?;
        assert_eq!(journal.project_id, "take");
        assert!(
            lock_unpoison(&ctrl.active)
                .as_ref()
                .is_some_and(|rec| rec.paused_at.is_some()),
            "still paused after the checkpoint"
        );
        drop(lock_unpoison(&ctrl.active).take());
        let _ = fs::remove_dir_all(&base);
        Ok(())
    }

    #[test]
    fn a_stopping_recorder_is_killed_only_after_it_stops_writing() -> std::io::Result<()> {
        let dir =
            std::env::temp_dir().join(format!("reaper-reap-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir)?;
        let out = dir.join("take.mp4");
        let mut writing = Command::new("sh")
            .args([
                "-c",
                "for i in $(seq 12); do echo frame >> \"$1\"; sleep 0.25; done",
                "sh",
            ])
            .arg(&out)
            .spawn()?;
        let started = Instant::now();
        reap_child_while_writing(
            &mut writing,
            &[&out],
            Duration::from_millis(800),
            Duration::from_secs(30),
        );
        assert!(
            writing.wait()?.success(),
            "a recorder still writing finishes on its own"
        );
        assert!(started.elapsed() >= Duration::from_millis(2500));
        assert_eq!(fs::read_to_string(&out)?.lines().count(), 12);

        let mut silent = Command::new("sleep").arg("30").spawn()?;
        let started = Instant::now();
        reap_child_while_writing(
            &mut silent,
            &[&out],
            Duration::from_millis(500),
            Duration::from_secs(30),
        );
        assert!(!silent.wait()?.success(), "a silent one is killed");
        assert!(started.elapsed() < Duration::from_secs(3));
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn free_space_is_read_for_the_media_folder() {
        let free = free_bytes(&std::env::temp_dir());
        assert!(free.is_some_and(|f| f > 0), "{free:?}");
        const { assert!(DISK_FLOOR < DISK_TO_START) };
    }

    #[test]
    fn a_take_is_recording_only_once_its_sources_show_frames() {
        let soon = Duration::from_millis(300);
        let late = SECONDARY_FIRST_FRAME;
        assert!(!first_frames_in(false, &[], soon), "no screen frame yet");
        assert!(
            !first_frames_in(false, &[true], late),
            "the screen never waits out"
        );
        assert!(first_frames_in(true, &[], soon));
        assert!(
            !first_frames_in(true, &[true, false], soon),
            "camera still opening"
        );
        assert!(first_frames_in(true, &[true, true], soon));
        assert!(
            first_frames_in(true, &[false], late),
            "a slow camera stops holding the take"
        );
    }

    #[test]
    fn monitor_first_frame_offsets_use_the_signed_monotonic_delta() {
        let primary = Some((2_000_000, 7_000_000));
        let later = Some((2_325_750, 6_000_000));
        assert_eq!(first_frame_offset_ms(primary, later), Some(325));
        assert_eq!(first_frame_offset_ms(later, primary), Some(-325));
        assert_eq!(first_frame_offset_ms(primary, None), None);
    }

    #[test]
    fn builds_separate_audio_tracks_hybrid_mp4_and_first_frame_ts_gsr_args() {
        let r = parse_slurp_rect("120,240 1280x720").unwrap();
        assert_eq!(
            r,
            Rect {
                x: 120,
                y: 240,
                width: 1280,
                height: 720
            }
        );
        let opts = RecordStartOptions {
            source: CaptureSource::Region,
            fps: 60,
            audio: "both".into(),
            preset: "sharp".into(),
            display: None,
            window_address: None,
            region: None,
            track_cursor: true,
            auto_zoom: true,
            webcam_enabled: false,
            system_audio_device: None,
            mic_audio_device: None,
            app_audio: Some("firefox".into()),
            camera_device: None,
            follow_monitor: false,
            use_portal: false,
            overlay_managed: false,
        };
        let (args, tracks) = build_gsr_args_with_ipc(
            "region",
            &opts,
            Path::new("/tmp/out.mp4"),
            r,
            Some(Path::new("/tmp/gsr.sock")),
        );
        assert!(args.contains(&"hevc".to_string()));
        assert!(args.contains(&"yuv444".to_string()));
        assert!(args.contains(&"limited".to_string()));
        assert!(args.contains(&"cfr".to_string()));
        assert!(args.windows(2).any(|w| w[0] == "-keyint" && w[1] == "1"));
        assert!(args.contains(&"movflags=+hybrid_fragmented+frag_keyframe".to_string()));
        assert!(args.contains(&"-write-first-frame-ts".to_string()));
        assert!(args.contains(&"/tmp/gsr.sock".to_string()));
        assert!(args.contains(&"app:firefox|default_input".to_string()));
        assert!(args.contains(&"app:firefox".to_string()));
        assert!(args.contains(&"default_input".to_string()));
        assert_eq!(args.iter().filter(|a| *a == "-a").count(), 3);
        assert_eq!(
            tracks,
            vec!["mix".to_string(), "system".to_string(), "mic".to_string()]
        );
    }

    #[test]
    fn scale_logical_rect_converts_fractional_monitor_coordinates() {
        let mon = HyprMonitor {
            name: "eDP-1".into(),
            x: 0,
            y: 0,
            width: 2880,
            height: 1800,
            scale: 1.5,
            refresh_rate: 60.0,
            transform: 0,
            focused: true,
            hardware_cursors_in_use: Some(true),
        };
        let logical = Rect {
            x: 100,
            y: 200,
            width: 800,
            height: 600,
        };
        let phys = scale_logical_rect_for_monitor(&logical, &[mon]);
        assert_eq!(
            phys,
            Rect {
                x: 150,
                y: 300,
                width: 1200,
                height: 900
            }
        );
    }

    #[test]
    fn parses_gsr_first_frame_ts_sidecar() {
        let tmp = std::env::temp_dir().join("reaper-test-first-frame.ts");
        fs::write(
            &tmp,
            "monotonic_microsec\trealtime_microsec\n984460807891\t1796150795789020\n",
        )
        .unwrap();
        let parsed = parse_first_frame_ts(&tmp);
        let _ = fs::remove_file(&tmp);
        assert_eq!(parsed, Some((984460807891, 1796150795789020)));
    }

    #[test]
    fn status_reaps_all_companions_and_cleans_failed_take() -> std::io::Result<()> {
        use std::os::unix::process::ExitStatusExt;

        let base = std::env::temp_dir().join(new_id("reaper-crash-test"));
        fs::create_dir(&base)?;
        let marker = base.join("recording.active");
        let sidecar = base.join("take.active.json");
        let primary_socket = base.join("primary.sock");
        let primary_log = base.join("primary.log");
        let video = base.join("take.mp4");
        let webcam = base.join("take.cam.mp4");
        for path in [
            &marker,
            &sidecar,
            &primary_socket,
            &primary_log,
            &video,
            &webcam,
        ] {
            fs::write(path, "take\n")?;
        }
        fs::write(first_frame_path(&video), "1000 1000\n")?;

        let mut primary = Command::new("sh").args(["-c", "exit 1"]).spawn()?;
        assert!(!primary.wait()?.success());
        let camera = crate::camera_rec::CameraRecorder::stalled_for_test(&webcam)?;
        let webcam_pid = camera.pid_for_test();
        let mut companions = Vec::new();
        let mut companion_artifacts = Vec::new();
        for name in ["DP-1", "DP-2"] {
            let video_path = base.join(format!("{name}.mp4"));
            let ipc_socket = base.join(format!("{name}.sock"));
            let log_path = base.join(format!("{name}.log"));
            for path in [
                &video_path,
                &ipc_socket,
                &log_path,
                &first_frame_path(&video_path),
            ] {
                fs::write(path, "2000 2000\n")?;
                companion_artifacts.push(path.to_path_buf());
            }
            companions.push(ExtraMonitorRecorder {
                name: name.into(),
                rect: Rect {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                },
                width: 1920,
                height: 1080,
                video_path,
                ipc_socket,
                log_path,
                child: Command::new("sleep").arg("30").spawn()?,
                lost_at_ms: None,
            });
        }
        let companion_pids: Vec<_> = std::iter::once(webcam_pid)
            .chain(companions.iter().map(|monitor| monitor.child.id()))
            .collect();
        let stop_telemetry = Arc::new(AtomicBool::new(false));
        let ctrl = RecorderController::new();
        *lock_unpoison(&ctrl.active) = Some(ActiveRecording {
            created_at: now_iso(),
            project_id: "take".into(),
            video_path: video.clone(),
            telemetry_path: base.join("take.kcap.json"),
            log_path: primary_log.clone(),
            marker: Arc::new(Mutex::new(RecordingMarker {
                path: marker.clone(),
                id: "take".into(),
                since: 0,
                target: "the screen".into(),
                pid: primary.id(),
                paused_total_ms: 0,
                connector: String::new(),
                mode: "display",
                paused_since: None,
                stopping: false,
                closed: false,
            })),
            sidecar_path: sidecar.clone(),
            ipc_socket: primary_socket.clone(),
            child: primary,
            extra_monitors: companions,
            primary_monitor_name: None,
            primary_monitor_rect: Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            camera: Some(camera),
            started_at: Instant::now(),
            started_realtime_us: 0,
            paused_at: None,
            paused_total_ms: Arc::new(AtomicU64::new(0)),
            paused_flag: Arc::new(AtomicBool::new(false)),
            source: CaptureSource::Screen,
            fps: 60,
            preset: "share".into(),
            width: 1920,
            height: 1080,
            logical_bounds: Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            auto_zoom: true,
            webcam_enabled: true,
            cursor_baked_in: false,
            audio_tracks: Vec::new(),
            stop_telemetry: Arc::clone(&stop_telemetry),
            surface_tracker: SurfaceTracker::disabled(),
            samples: Arc::default(),
            keystrokes: Arc::default(),
            monitor_switches: Arc::default(),
            ipc_seq: AtomicU64::new(0),
            pause_acknowledgements: Vec::new(),
            live: AtomicBool::new(false),
            mic_device: None,
        });
        fs::write(&video, [])?;

        let status = ctrl.status();
        assert_eq!(status.phase, "idle");
        assert!(!status.recording);
        assert!(stop_telemetry.load(Ordering::Relaxed));
        assert!(companion_pids
            .iter()
            .all(|pid| !PathBuf::from(format!("/proc/{pid}")).exists()));
        assert!(companion_artifacts.iter().all(|path| !path.exists()));
        for path in [
            marker,
            sidecar,
            primary_socket,
            primary_log,
            first_frame_path(&video),
            webcam,
        ] {
            assert!(!path.exists(), "{} survived cleanup", path.display());
        }
        fs::remove_dir_all(base)?;

        let mut stuck_child = Command::new("sleep").arg("30").spawn()?;
        signal_child(&stuck_child, rustix::process::Signal::STOP);
        reap_child(&mut stuck_child, Instant::now());
        assert_eq!(stuck_child.wait()?.signal(), Some(9));
        Ok(())
    }

    fn make_video(path: &Path, seconds: f64, fragmented: bool) {
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-y", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg(format!("testsrc2=size=160x90:rate=30:duration={seconds}"))
            .args([
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-g",
                "15",
                "-pix_fmt",
                "yuv420p",
            ]);
        if fragmented {
            cmd.args(["-movflags", "+frag_keyframe+empty_moov"]);
        }
        assert!(cmd.arg(path).status().is_ok_and(|s| s.success()));
    }

    struct Take {
        base: PathBuf,
        mdir: PathBuf,
        pdir: PathBuf,
        marker: PathBuf,
    }

    impl Take {
        fn new() -> Self {
            let base =
                std::env::temp_dir().join(format!("reaper-take-{}", uuid::Uuid::new_v4().simple()));
            let (mdir, pdir) = (base.join("media"), base.join("projects"));
            fs::create_dir_all(&mdir).unwrap();
            fs::create_dir_all(&pdir).unwrap();
            let marker = base.join("recording.active");
            Self {
                base,
                mdir,
                pdir,
                marker,
            }
        }

        fn recover(&self) -> Vec<String> {
            recover_orphaned_recordings_in(&self.mdir, &self.pdir, &self.marker, false, false)
        }

        fn project_bytes(&self, id: &str) -> Vec<u8> {
            fs::read(self.pdir.join(format!("{id}.reaper.json"))).unwrap()
        }

        fn journal(&self, id: &str, extra: ActiveRecordingSidecar) -> PathBuf {
            let path = self.mdir.join(format!("{id}.active.json"));
            let meta = ActiveRecordingSidecar {
                project_id: id.into(),
                video_path: self.mdir.join(format!("{id}.mp4")),
                telemetry_path: self.mdir.join(format!("{id}.kcap.json")),
                ipc_socket: self.base.join(format!("gsr-{id}.sock")),
                pid: 0,
                fps: 30,
                width: 160,
                height: 90,
                created_at: now_iso(),
                started_realtime_us: 1_764_770_000_000_000,
                ..extra
            };
            fs::write(&path, serde_json::to_string(&meta).unwrap()).unwrap();
            path
        }

        fn camera_part(
            &self,
            name: &str,
            seconds: f64,
            start_us: u64,
            paused_at: Option<u64>,
        ) -> crate::camera_rec::CameraPart {
            let path = self.mdir.join(name);
            make_video(&path, seconds, true);
            let log = path.with_extension("log");
            fs::write(
                &log,
                format!(
                    "  Duration: N/A, start: {:.6}, bitrate: N/A\n",
                    start_us as f64 / 1e6
                ),
            )
            .unwrap();
            crate::camera_rec::CameraPart {
                path,
                log,
                spawned_realtime_us: start_us,
                paused_before_ms: 0,
                paused_at_screen_ms: paused_at,
            }
        }
    }

    impl Drop for Take {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn scrub_proxies_are_420_without_b_frames_with_half_second_keyframes() {
        let t = Take::new();
        let src = t.mdir.join("mon.mp4");
        let ok = Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1920x1080:rate=60:duration=3",
            ])
            .args([
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv444p",
                "-g",
                "300",
            ])
            .arg(&src)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok);
        let out = t.mdir.join("mon.proxy.mp4");
        assert!(encode_scrub_proxy(&src, &out, false));
        let probe = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
            .args([
                "stream=height,pix_fmt,has_b_frames:packet=pts_time,flags",
                "-of",
                "json",
            ])
            .arg(&out)
            .output()
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
        let stream = &v["streams"][0];
        assert_eq!(stream["pix_fmt"], "yuv420p");
        assert_eq!(stream["height"], 720);
        assert_eq!(stream["has_b_frames"], 0);
        let mut keys: Vec<f64> = v["packets"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["flags"].as_str().is_some_and(|f| f.starts_with('K')))
            .filter_map(|p| p["pts_time"].as_str()?.parse().ok())
            .collect();
        keys.sort_by(f64::total_cmp);
        assert!(keys.len() >= 6, "keyframes at {keys:?}");
        assert!(
            keys.windows(2).all(|w| w[1] - w[0] <= 0.51),
            "keyframes at {keys:?}"
        );
    }

    #[test]
    fn recovery_never_overwrites_a_committed_take() {
        let t = Take::new();
        let id = "vid-committed-1";
        make_video(&t.mdir.join(format!("{id}.mp4")), 1.0, false);
        let anchor = 1_764_770_000_000_000;
        let part0 = t.camera_part(&format!("{id}.cam.mp4"), 0.5, anchor + 200_000, None);
        let part1 = t.camera_part(&format!("{id}.cam.1.mp4"), 0.5, anchor + 900_000, None);
        let mut committed: VideoProject = match crate::project::load_project(&t.pdir, id) {
            Ok(ReaperProject::Video(v)) => v,
            _ => {
                t.journal(id, ActiveRecordingSidecar::default());
                assert_eq!(t.recover(), vec![id.to_string()]);
                match crate::project::load_project(&t.pdir, id).unwrap() {
                    ReaperProject::Video(v) => v,
                    ReaperProject::Screenshot(_) => unreachable!(),
                }
            }
        };
        committed.title = "Launch Take 10:00".into();
        committed.revision = 7;
        committed.webcam_path = Some(part0.path.to_string_lossy().into_owned());
        save_project(&t.pdir, &ReaperProject::Video(committed)).unwrap();
        let before = t.project_bytes(id);

        let sidecar = t.journal(
            id,
            ActiveRecordingSidecar {
                camera: Some(crate::camera_rec::CameraJournal {
                    final_path: part0.path.clone(),
                    parts: vec![part0.clone(), part1.clone()],
                    pauses: Vec::new(),
                }),
                ..ActiveRecordingSidecar::default()
            },
        );
        for _ in 0..2 {
            assert!(t.recover().is_empty());
            assert_eq!(
                t.project_bytes(id),
                before,
                "a committed project is never rewritten"
            );
        }
        assert!(!sidecar.exists());
        assert!(part0.path.exists(), "the committed camera stays");
        assert!(!part1.path.exists() && !part0.log.exists() && !part1.log.exists());
    }

    #[test]
    fn recovery_salvages_every_journalled_track_once() {
        let t = Take::new();
        let id = "vid-crash-2";
        let anchor = 1_764_770_000_000_000;
        make_video(&t.mdir.join(format!("{id}.mp4")), 2.0, true);
        let side = t.mdir.join(format!("{id}.mon-HDMI.mp4"));
        make_video(&side, 2.0, true);
        let part0 = t.camera_part(&format!("{id}.cam.mp4"), 0.8, anchor + 300_000, Some(1100));
        let part1 = t.camera_part(&format!("{id}.cam.1.mp4"), 0.8, anchor + 1_500_000, None);
        let track = |name: &str, path: &Path| MonitorTrack {
            name: name.into(),
            x: 0,
            y: 0,
            width: 160,
            height: 90,
            logical_width: Some(160),
            logical_height: Some(90),
            video_path: path.to_string_lossy().into_owned(),
            proxy_path: None,
            first_frame_offset_ms: None,
            lost_at_ms: None,
        };
        t.journal(
            id,
            ActiveRecordingSidecar {
                primary_track: Some(track("DP-1", &t.mdir.join(format!("{id}.mp4")))),
                extra_monitors: vec![JournalMonitor {
                    track: track("HDMI", &side),
                    identity: None,
                }],
                camera: Some(crate::camera_rec::CameraJournal {
                    final_path: part0.path.clone(),
                    parts: vec![part0.clone(), part1.clone()],
                    pauses: vec![reaper_scene::CameraPause {
                        screen_ms: 1100.0,
                        paused_ms: 0.0,
                    }],
                }),
                ..ActiveRecordingSidecar::default()
            },
        );
        assert_eq!(t.recover(), vec![id.to_string()]);
        let first = t.project_bytes(id);
        let ReaperProject::Video(v) = crate::project::load_project(&t.pdir, id).unwrap() else {
            unreachable!()
        };
        assert_eq!(v.webcam_path.as_deref(), Some(part0.path.to_str().unwrap()));
        assert!(v.camera_parts.is_empty());
        let sync = v.camera_sync.expect("camera clock map");
        let starts: Vec<f64> = sync.segments.iter().map(|s| s.screen_ms.round()).collect();
        assert_eq!(starts, [300.0, 1500.0]);
        let joined = crate::camera_rec::tail_decodes(&part0.path);
        assert!(
            joined && !part1.path.exists(),
            "parts are joined into the camera file"
        );
        let names: Vec<&str> = v.monitor_tracks.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["DP-1", "HDMI"]);
        assert!(t.recover().is_empty());
        assert_eq!(
            t.project_bytes(id),
            first,
            "a second restart changes nothing"
        );
    }

    #[test]
    fn recovery_trims_a_truncated_take_and_quarantines_what_it_cannot_read() {
        let t = Take::new();
        let id = "vid-cut-1";
        let video = t.mdir.join(format!("{id}.mp4"));
        make_video(&video, 3.0, true);
        let len = fs::metadata(&video).unwrap().len();
        let f = fs::OpenOptions::new().write(true).open(&video).unwrap();
        f.set_len(len - 11 * 1024).unwrap();
        let garbage = t.mdir.join(format!("{id}.mon-HDMI.mp4"));
        fs::write(&garbage, b"not a video at all ".repeat(64)).unwrap();
        let track = MonitorTrack {
            name: "HDMI".into(),
            x: 0,
            y: 0,
            width: 160,
            height: 90,
            logical_width: None,
            logical_height: None,
            video_path: garbage.to_string_lossy().into_owned(),
            proxy_path: None,
            first_frame_offset_ms: None,
            lost_at_ms: None,
        };
        t.journal(
            id,
            ActiveRecordingSidecar {
                extra_monitors: vec![JournalMonitor {
                    track,
                    identity: None,
                }],
                ..ActiveRecordingSidecar::default()
            },
        );
        assert_eq!(t.recover(), vec![id.to_string()]);
        let ReaperProject::Video(v) = crate::project::load_project(&t.pdir, id).unwrap() else {
            unreachable!()
        };
        assert!(
            v.duration_ms > 500 && v.duration_ms < 3000,
            "{} ms",
            v.duration_ms
        );
        assert!(crate::camera_rec::tail_decodes(&video));
        assert!(v.monitor_tracks.is_empty());
        assert!(t
            .mdir
            .join("quarantine")
            .join(garbage.file_name().unwrap())
            .is_file());

        let lost = "vid-lost-1";
        let lost_video = t.mdir.join(format!("{lost}.mp4"));
        fs::write(&lost_video, b"\0\0\0\x18ftypisom".repeat(40)).unwrap();
        let sidecar = t.journal(lost, ActiveRecordingSidecar::default());
        assert!(t.recover().is_empty());
        assert!(!sidecar.exists() && !lost_video.exists());
        assert!(
            t.mdir
                .join("quarantine")
                .join(format!("{lost}.mp4"))
                .is_file(),
            "never deleted"
        );
    }

    #[test]
    fn a_failed_camera_join_keeps_every_part_for_a_later_join() {
        let t = Take::new();
        let anchor = 1_764_770_000_000_000;
        let part0 = t.camera_part("vid-j.cam.mp4", 0.5, anchor + 100_000, None);
        let part1 = t.camera_part("vid-j.cam\n1.mp4", 0.5, anchor + 900_000, None);
        let take = crate::camera_rec::assemble_camera(
            crate::camera_rec::CameraJournal {
                final_path: part0.path.clone(),
                parts: vec![part0.clone(), part1.clone()],
                pauses: Vec::new(),
            },
            anchor,
            false,
        )
        .unwrap();
        assert_eq!(take.path, part0.path);
        assert_eq!(take.pending_parts, vec![part1.path.clone()]);
        assert_eq!(take.sync.segments.len(), 2);
        assert!(!take.leftovers.contains(&part1.path));
        assert!(part0.path.is_file() && part1.path.is_file());
    }

    #[test]
    fn crash_recovery_salvages_mp4_and_clears_sidecar_and_marker() {
        let base = std::env::temp_dir().join(format!(
            "reaper-recover-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let mdir = base.join("media");
        let pdir = base.join("projects");
        let marker = base.join("recording.active");
        fs::create_dir_all(&mdir).unwrap();
        fs::create_dir_all(&pdir).unwrap();

        let video_path = mdir.join("vid-crash-1.mp4");
        let gen = Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30:duration=1",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&video_path)
            .status();
        assert!(gen.is_ok_and(|s| s.success()));

        let sidecar_path = mdir.join("vid-crash-1.active.json");
        let sidecar = ActiveRecordingSidecar {
            project_id: "vid-crash-1".into(),
            video_path: video_path.clone(),
            telemetry_path: mdir.join("vid-crash-1.kcap.json"),
            ipc_socket: base.join("gsr-vid-crash-1.sock"),
            pid: 999_999_999,
            fps: 30,
            width: 320,
            height: 180,
            cursor_baked_in: false,
            audio_tracks: vec!["system".into()],
            created_at: now_iso(),
            ..ActiveRecordingSidecar::default()
        };
        fs::write(&sidecar_path, serde_json::to_string(&sidecar).unwrap()).unwrap();
        fs::write(&marker, "vid-crash-1\n").unwrap();
        let timestamp = first_frame_path(&video_path);
        fs::write(&timestamp, "1000 2000\n").unwrap();

        let recovered = recover_orphaned_recordings_in(&mdir, &pdir, &marker, false, false);
        assert_eq!(recovered, vec!["vid-crash-1".to_string()]);
        assert!(
            !sidecar_path.exists(),
            "sidecar must be removed after durable recovery"
        );
        assert!(
            !marker.exists(),
            "matching recording.active marker must be removed"
        );
        let loaded = crate::project::load_project(&pdir, "vid-crash-1").unwrap();
        match loaded {
            ReaperProject::Video(v) => {
                assert_eq!(v.width, 320);
                assert_eq!(v.height, 180);
                assert_eq!(v.audio_tracks, vec!["system".to_string()]);
                assert_eq!(v.first_frame_mono_us, Some(1000));
                assert!(!timestamp.exists());
            }
            _ => unreachable!("expected recovered video project"),
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// Whether `pid` has finished becoming the fake recorder: its own argv, not a parent's
    /// copy (before exec) or the empty command line the kernel shows while exec runs.
    fn is_fake_recorder(pid: u32) -> bool {
        fs::read(format!("/proc/{pid}/cmdline"))
            .is_ok_and(|b| b.starts_with(b"gpu-screen-recorder\0"))
    }

    /// A process that looks like gpu-screen-recorder to `is_gsr_pid_alive`, returned only once
    /// its exec has finished, so its command line can't change under the test.
    fn fake_recorder() -> std::process::Child {
        use std::os::unix::process::CommandExt;
        let child = Command::new("sleep")
            .arg0("gpu-screen-recorder")
            .arg("30")
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !is_fake_recorder(child.id()) {
            assert!(Instant::now() < deadline, "the fake recorder never exec'd");
            thread::yield_now();
        }
        child
    }

    /// The race the reclaim test used to lose under load: a shell that will exec into the
    /// recorder already matches `is_gsr_pid_alive` (its own `-c` argument names it), and
    /// during the exec its command line is empty, so a check there sees no recorder.
    #[test]
    fn a_shell_about_to_exec_a_recorder_is_not_yet_one() {
        let mut shell = Command::new("bash")
            .args(["-c", "read -r _; exec -a gpu-screen-recorder sleep 30"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let pid = shell.id();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !is_gsr_pid_alive(pid) {
            assert!(Instant::now() < deadline, "bash never started");
            thread::yield_now();
        }
        assert!(
            !is_fake_recorder(pid),
            "still bash, blocked before its exec"
        );
        drop(shell.stdin.take());
        while !is_fake_recorder(pid) {
            assert!(Instant::now() < deadline, "bash never exec'd");
            thread::yield_now();
        }
        let _ = shell.kill();
        let _ = shell.wait();

        for _ in 0..50 {
            let mut fake = fake_recorder();
            assert!(journal_recorder_alive(fake.id(), None));
            let _ = fake.kill();
            let _ = fake.wait();
        }
    }

    #[test]
    fn startup_reclaim_stops_a_live_orphaned_recorder_and_salvages_it() {
        let base =
            std::env::temp_dir().join(format!("reaper-orphan-{}", uuid::Uuid::new_v4().simple()));
        let mdir = base.join("media");
        let pdir = base.join("projects");
        let marker = base.join("recording.active");
        fs::create_dir_all(&mdir).unwrap();
        fs::create_dir_all(&pdir).unwrap();
        let video_path = mdir.join("vid-orphan-1.mp4");
        let gen = Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30:duration=1",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&video_path)
            .status();
        assert!(gen.is_ok_and(|s| s.success()));
        let telemetry_path = mdir.join("vid-orphan-1.kcap.json");
        fs::write(&telemetry_path, "{}").unwrap();

        let mut fake = fake_recorder();
        let pid = fake.id();

        let sidecar_path = mdir.join("vid-orphan-1.active.json");
        let sidecar = ActiveRecordingSidecar {
            project_id: "vid-orphan-1".into(),
            video_path: video_path.clone(),
            telemetry_path: telemetry_path.clone(),
            ipc_socket: base.join("gsr-vid-orphan-1.sock"),
            pid,
            fps: 30,
            width: 320,
            height: 180,
            cursor_baked_in: false,
            audio_tracks: vec!["system".into()],
            created_at: now_iso(),
            ..ActiveRecordingSidecar::default()
        };
        fs::write(&sidecar_path, serde_json::to_string(&sidecar).unwrap()).unwrap();

        let untouched = recover_orphaned_recordings_in(&mdir, &pdir, &marker, false, false);
        assert!(untouched.is_empty());
        assert!(is_gsr_pid_alive(pid));

        let recovered = recover_orphaned_recordings_in(&mdir, &pdir, &marker, false, true);
        let _ = fake.wait();
        assert_eq!(recovered, vec!["vid-orphan-1".to_string()]);
        assert!(!sidecar_path.exists());
        match crate::project::load_project(&pdir, "vid-orphan-1").unwrap() {
            ReaperProject::Video(v) => {
                assert_eq!(
                    v.telemetry_path.as_deref(),
                    Some(telemetry_path.to_string_lossy().as_ref())
                );
            }
            _ => unreachable!("expected recovered video project"),
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn audio_classification_uses_roles_not_output_substring() {
        let mut outputs = HashSet::new();
        outputs.insert("alsa_output.pci-0000.analog-stereo".into());
        let mut inputs = HashSet::new();
        inputs.insert("usb_mic_with_output_monitor_in_name".into());

        assert!(classify_audio_device_is_output(
            "alsa_output.pci-0000.analog-stereo",
            &outputs,
            &inputs
        ));
        assert!(classify_audio_device_is_output(
            "foo.monitor",
            &outputs,
            &inputs
        ));
        assert!(!classify_audio_device_is_output(
            "usb_mic_with_output_monitor_in_name",
            &outputs,
            &inputs
        ));
    }

    #[test]
    fn audio_validation_rejects_stale_explicit_device() {
        let inv = AudioInventory {
            outputs: vec![AudioDeviceInfo {
                id: "alsa_output.live".into(),
                label: "Live".into(),
                kind: "output".into(),
            }],
            inputs: vec![AudioDeviceInfo {
                id: "alsa_input.mic".into(),
                label: "Mic".into(),
                kind: "input".into(),
            }],
            apps: vec![],
        };
        let mut opts = RecordStartOptions {
            source: CaptureSource::Screen,
            fps: 60,
            audio: "both".into(),
            preset: "sharp".into(),
            display: None,
            window_address: None,
            region: None,
            track_cursor: false,
            auto_zoom: false,
            webcam_enabled: false,
            system_audio_device: Some("alsa_output.gone".into()),
            mic_audio_device: None,
            app_audio: None,
            camera_device: None,
            follow_monitor: false,
            use_portal: false,
            overlay_managed: false,
        };
        assert!(validate_and_select_audio(&mut opts, &inv).is_err());
        opts.system_audio_device = Some("alsa_output.live".into());
        assert!(validate_and_select_audio(&mut opts, &inv).is_ok());
    }

    #[test]
    fn pause_retries_the_same_absolute_command_after_an_applied_reply_is_lost(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let socket = std::env::temp_dir().join(format!("pause-{}.sock", std::process::id()));
        let listener = std::os::unix::net::UnixListener::bind(&socket)?;
        let applied = Arc::new(AtomicBool::new(false));
        thread::scope(|scope| {
            let state = Arc::clone(&applied);
            scope.spawn(move || {
                for attempt in 0..2 {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut line = String::new();
                    BufReader::new(&stream).read_line(&mut line).unwrap();
                    let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                    assert_eq!(request["name"], "set-paused");
                    state.store(request["data"].as_bool().unwrap(), Ordering::Relaxed);
                    if attempt == 1 {
                        stream
                            .write_all(
                                b"{\"result\":\"ok\",\"data\":{\"effective_realtime_us\":1001}}\n",
                            )
                            .unwrap();
                    }
                }
            });
            let ack = confirm_recording_pause(&socket, 5, "DP-3", true, Duration::from_millis(100))
                .unwrap();
            assert!(applied.load(Ordering::Relaxed));
            assert_eq!(ack.effective_realtime_us, Some(1001));
            assert_eq!(ack.connector, "DP-3");
        });
        fs::remove_file(socket)?;
        Ok(())
    }

    #[test]
    fn pause_clock_uses_the_effective_change_before_a_retry_reply() {
        let now = Instant::now();
        let reply = PauseAcknowledgement {
            connector: "DP-3".into(),
            paused: true,
            requested_realtime_us: 10_000_000,
            acknowledged_realtime_us: 10_850_000,
            effective_realtime_us: Some(10_020_000),
        };
        let (paused_at, paused_since) = pause_transition_time(Some(&reply), now, 10_850_000);
        assert_eq!(now.duration_since(paused_at), Duration::from_millis(830));
        assert_eq!(paused_since, 10_020_000);
        let resumed = PauseAcknowledgement {
            paused: false,
            requested_realtime_us: 12_000_000,
            acknowledged_realtime_us: 12_600_000,
            effective_realtime_us: Some(12_030_000),
            ..reply
        };
        let (resumed_at, _) = pause_transition_time(
            Some(&resumed),
            now + Duration::from_millis(1750),
            12_600_000,
        );
        assert_eq!(
            resumed_at.duration_since(paused_at),
            Duration::from_millis(2010)
        );
    }

    #[test]
    fn marker_project_id_parses_legacy_and_extended_formats() {
        assert_eq!(marker_project_id("vid-123\n"), "vid-123");
        assert_eq!(
            marker_project_id("vid-456\t1796215000\tDP-3\t9876\n"),
            "vid-456"
        );
        assert_eq!(marker_project_id("   "), "");
    }

    /// The peaks as they were made before they streamed: every sample kept.
    fn exact_peaks(samples: &[f32], buckets: usize) -> Vec<f32> {
        let n = buckets.clamp(64, 1200);
        let step = (samples.len() / n).max(1);
        let raw: Vec<f32> = (0..n)
            .map(|i| {
                let end = ((i + 1) * step).min(samples.len());
                samples[(i * step).min(end)..end]
                    .iter()
                    .fold(0.0f32, |m, v| m.max(*v))
            })
            .collect();
        let top = raw.iter().fold(0.0f32, |m, v| m.max(*v));
        raw.iter()
            .map(|p| ((p / top).sqrt() * 1000.0).round() / 1000.0)
            .collect()
    }

    /// Hands out a byte stream in odd-sized pieces, as a pipe may.
    struct Dribble<'a>(&'a [u8], usize);

    impl Read for Dribble<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.1 = self.1 % 7 + 1;
            let n = self.1.min(buf.len()).min(self.0.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn peaks_stream_in_bounded_memory_and_match_the_exact_bars() -> std::io::Result<()> {
        let wave = |i: usize| ((i * 2_654_435_761) % 65_536) as i16 / 3;
        for count in [64, 5_000, 40_001] {
            let pcm: Vec<i16> = (0..count).map(wave).collect();
            let bytes: Vec<u8> = pcm.iter().flat_map(|v| v.to_le_bytes()).collect();
            let mut runs = PeakRuns::default();
            runs.read_s16(&mut Dribble(&bytes, 0))?;
            let samples: Vec<f32> = pcm
                .iter()
                .map(|v| (f32::from(*v) / 32768.0).abs())
                .collect();
            assert_eq!(
                runs.buckets(600),
                Some(exact_peaks(&samples, 600)),
                "{count} samples"
            );
        }
        let count = 45 * 60 * 8000;
        let mut runs = PeakRuns::default();
        let mut samples = Vec::with_capacity(count);
        for i in 0..count {
            let v =
                (f32::from(wave(i)) / 32768.0).abs() * if i % 400_000 < 8_000 { 1.0 } else { 0.2 };
            runs.push(v);
            samples.push(v);
        }
        assert!(
            runs.runs.len() < PeakRuns::LIMIT,
            "{} runs kept",
            runs.runs.len()
        );
        let streamed = runs.buckets(600).expect("bars for a long take");
        let exact = exact_peaks(&samples, 600);
        let off = streamed
            .iter()
            .zip(&exact)
            .filter(|(a, b)| (*a - *b).abs() > 0.002)
            .count();
        assert!(off <= 12, "{off} of 600 bars moved");
        Ok(())
    }

    #[test]
    fn the_encoder_list_is_read_once_per_ffmpeg_binary() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("reaper-enc-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir)?;
        let bin = dir.join("ffmpeg");
        fs::write(&bin, "#!/bin/sh\n")?;
        let cache = dir.join("cache").join("encoders.json");
        let mut probes = 0;
        let mut read = |listing: &str| {
            ffmpeg_encoders(&cache, &bin, |_| {
                probes += 1;
                Some(listing.to_string())
            })
        };
        let first = read(" V....D h264_nvenc ");
        assert!(first.nvenc && !first.av1);
        let again = read(" V....D av1_nvenc ");
        assert_eq!(again, first, "an unchanged ffmpeg is not asked again");
        fs::write(&bin, "#!/bin/sh\n# a new build\n")?;
        let rebuilt = read(" V....D av1_nvenc ");
        assert!(rebuilt.av1 && !rebuilt.nvenc);
        assert_eq!(probes, 2);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn pdeathsig_command_executes_cleanly() -> Result<(), Box<dyn std::error::Error>> {
        let status = pdeathsig_command("true").status()?;
        assert!(status.success());
        Ok(())
    }

    #[test]
    fn a_replay_clip_is_written_under_the_session_umask() -> Result<(), Box<dyn std::error::Error>>
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "reaper-replay-umask-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir)?;
        let clip = dir.join("Replay_2027-01-01_00-00-00.mp4");
        let out = pdeathsig_command_with_umask("sh", 0o022)
            .args(["-c", r#"umask; : > "$1""#, "sh"])
            .arg(&clip)
            .output()?;
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "0022");
        assert_eq!(fs::metadata(&clip)?.permissions().mode() & 0o777, 0o644);
        let odd = dir.join("it's \"quoted\" $HOME;.mp4");
        let st = pdeathsig_command_with_umask("touch", 0o027)
            .arg(&odd)
            .status()?;
        assert!(st.success());
        assert_eq!(fs::metadata(&odd)?.permissions().mode() & 0o777, 0o640);
        fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn dropping_active_replay_stops_and_reaps_child_and_socket(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let base = std::env::temp_dir().join(format!(
            "reaper-replay-drop-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&base)?;
        let sock = base.join("gsr-replay.sock");
        fs::write(&sock, "placeholder")?;
        let child = pdeathsig_command("sleep").arg("30").spawn()?;
        let pid = child.id();
        {
            let _replay = ActiveReplay {
                child,
                ipc_socket: sock.clone(),
                output_dir: base.clone(),
                ipc_seq: AtomicU64::new(0),
            };
        }
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "replay child pid {pid} should be reaped on drop"
        );
        assert!(!sock.exists(), "replay socket should be removed on drop");
        let _ = fs::remove_dir_all(&base);
        Ok(())
    }

    #[test]
    fn contract_v1_golden_fixtures_parse_and_validate() -> Result<(), Box<dyn std::error::Error>> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contract/v1");
        let recording =
            ContractStateV1::parse_v1(&fs::read_to_string(dir.join("recording.json"))?)?;
        assert_eq!(
            recording.recording.as_ref().map(|r| r.phase.as_str()),
            Some("recording")
        );
        assert_eq!(
            recording.recording.as_ref().map(|r| r.screens.clone()),
            Some(vec!["DP-3".to_owned()])
        );

        let paused = ContractStateV1::parse_v1(&fs::read_to_string(dir.join("paused.json"))?)?;
        assert_eq!(
            paused.recording.as_ref().map(|r| r.phase.as_str()),
            Some("paused")
        );
        assert_eq!(
            paused.recording.as_ref().map(|r| r.paused_total_ms),
            Some(4200)
        );

        let stopping = ContractStateV1::parse_v1(&fs::read_to_string(dir.join("stopping.json"))?)?;
        assert_eq!(
            stopping.recording.as_ref().map(|r| r.phase.as_str()),
            Some("stopping")
        );

        let idle = ContractStateV1::parse_v1(&fs::read_to_string(dir.join("idle.json"))?)?;
        assert!(idle.recording.is_none());
        assert_eq!(
            idle.last_saved.as_ref().map(|s| s.id.as_str()),
            Some("vid_01abc")
        );

        let stale = ContractStateV1::parse_v1(&fs::read_to_string(dir.join("stale.json"))?)?;
        assert!(
            !stale.is_recording_live(),
            "stale fixture must report not live"
        );

        assert!(
            ContractStateV1::parse_v1(&fs::read_to_string(dir.join("future-v2.json"))?).is_err(),
            "v2 contract must be rejected by v1 parser"
        );
        Ok(())
    }
}
