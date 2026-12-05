use crate::provenance::{self, Source};
use crate::sfx::{self, Sound};
use crate::{quick_annotate, show_corner_screenshot_toast, show_shot_status, BridgeClient};
use anyhow::{anyhow, bail, Context, Result};
use gtk4::gdk_pixbuf::{Colorspace, Pixbuf};
use gtk4::prelude::*;
use gtk4::{
    cairo, gdk, gio, glib, pango, Align, Application, ApplicationWindow, Box as GtkBox, Button,
    DrawingArea, EventControllerKey, EventControllerMotion, Fixed, GestureDrag, Label, Orientation,
    Overlay,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use serde::Deserialize;
use std::cell::{Cell, RefCell};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const NATIVE_CAPTURE_BUDGET: Duration = Duration::from_millis(1500);
/// How long `grim` may take once the native path gave up. A stalled compositor blocks it
/// too, and the capture worker is joined, so this is what keeps a freeze-shot bounded.
const GRIM_BUDGET: Duration = Duration::from_secs(4);
const CHILD_POLL: Duration = Duration::from_millis(20);

const PROBE_UNKNOWN: u8 = 0;
const PROBE_ALLOWED: u8 = 1;
const PROBE_BLOCKED: u8 = 2;

static NATIVE_PROBE: AtomicU8 = AtomicU8::new(PROBE_UNKNOWN);
static NATIVE_PROBE_LOCK: Mutex<()> = Mutex::new(());
static GRABBING: AtomicUsize = AtomicUsize::new(0);

/// Held while an output's pixels are being read: nothing of Reaper's may appear until then,
/// or it lands in the picture.
struct Grab;

impl Grab {
    fn new() -> Self {
        GRABBING.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for Grab {
    fn drop(&mut self) {
        GRABBING.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) fn grabbing() -> bool {
    GRABBING.load(Ordering::Acquire) > 0
}

const DRAG_THRESHOLD: f64 = 8.0;
type Point = (f64, f64);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl Rect {
    fn between(a: Point, b: Point) -> Self {
        Self {
            left: a.0.min(b.0),
            top: a.1.min(b.1),
            right: a.0.max(b.0),
            bottom: a.1.max(b.1),
        }
    }

    fn width(self) -> f64 {
        self.right - self.left
    }

    fn height(self) -> f64 {
        self.bottom - self.top
    }

    fn within(self, bounds: Self) -> Option<Self> {
        let clipped = Self {
            left: self.left.max(bounds.left),
            top: self.top.max(bounds.top),
            right: self.right.min(bounds.right),
            bottom: self.bottom.min(bounds.bottom),
        };
        (clipped.width() > 0.0 && clipped.height() > 0.0).then_some(clipped)
    }

    fn contains(self, (x, y): Point) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    fn pixel_crop(self, bounds: Self, (width, height): (i32, i32)) -> Option<[i32; 4]> {
        let rect = self.within(bounds)?;
        let sx = f64::from(width) / bounds.width();
        let sy = f64::from(height) / bounds.height();
        let left = ((rect.left - bounds.left) * sx).floor() as i32;
        let top = ((rect.top - bounds.top) * sy).floor() as i32;
        let right = (((rect.right - bounds.left) * sx).ceil() as i32).min(width);
        let bottom = (((rect.bottom - bounds.top) * sy).ceil() as i32).min(height);
        Some([left, top, right - left, bottom - top])
    }
}

#[derive(Deserialize)]
struct Workspace {
    #[serde(default)]
    id: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Monitor {
    id: i64,
    name: String,
    x: i32,
    y: i32,
    active_workspace: Workspace,
    special_workspace: Workspace,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Client {
    #[serde(default)]
    address: String,
    monitor: i64,
    workspace: Workspace,
    at: [i32; 2],
    size: [i32; 2],
    mapped: bool,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    fullscreen: i32,
    #[serde(default)]
    floating: bool,
    #[serde(default = "unknown_focus", rename = "focusHistoryID")]
    focus_history_id: i32,
    class: String,
    title: String,
}

fn unknown_focus() -> i32 {
    -1
}

struct SnapWindow {
    /// The visible part, clipped to the output.
    rect: Rect,
    /// The client's full bounds before clipping.
    full: Rect,
    fullscreen: bool,
    title: String,
    /// Hyprland's address for the window, as a number.
    address: Option<u64>,
}

impl SnapWindow {
    /// Which of the crop's corners `[top-left, top-right, bottom-right, bottom-left]` are the
    /// window's own rounded corners: none for a fullscreen window, and never one the output
    /// edge or a drag has cut through.
    fn rounded_corners(&self, crop: Rect) -> [bool; 4] {
        if self.fullscreen {
            return [false; 4];
        }
        let same = |a: f64, b: f64| (a - b).abs() < 0.5;
        let (l, t) = (
            same(crop.left, self.full.left),
            same(crop.top, self.full.top),
        );
        let (r, b) = (
            same(crop.right, self.full.right),
            same(crop.bottom, self.full.bottom),
        );
        [l && t, r && t, r && b, l && b]
    }
}

fn visible_windows(monitor: &Monitor, bounds: Rect, mut clients: Vec<Client>) -> Vec<SnapWindow> {
    let special = monitor.special_workspace.id;
    clients.retain(|client| {
        client.monitor == monitor.id
            && client.mapped
            && !client.hidden
            && client.size[0] > 0
            && client.size[1] > 0
            && (client.pinned
                || client.workspace.id == monitor.active_workspace.id
                || (special != 0 && client.workspace.id == special))
    });
    let fullscreen = clients
        .iter()
        .any(|c| c.fullscreen != 0 && c.workspace.id == monitor.active_workspace.id);
    if fullscreen {
        clients.retain(|c| {
            c.fullscreen != 0 || c.pinned || (special != 0 && c.workspace.id == special)
        });
    }
    clients.sort_by_key(|client| {
        (
            !(special != 0 && client.workspace.id == special),
            !client.pinned,
            !client.floating,
            u32::try_from(client.focus_history_id).unwrap_or(u32::MAX),
        )
    });
    clients
        .into_iter()
        .filter_map(|client| {
            let left = f64::from(client.at[0]) - f64::from(monitor.x);
            let top = f64::from(client.at[1]) - f64::from(monitor.y);
            let full = Rect {
                left,
                top,
                right: left + f64::from(client.size[0]),
                bottom: top + f64::from(client.size[1]),
            };
            let rect = full.within(bounds)?;
            let title = if client.title.is_empty() {
                client.class
            } else {
                client.title
            };
            Some(SnapWindow {
                rect,
                full,
                fullscreen: client.fullscreen != 0,
                title,
                address: parse_address(&client.address),
            })
        })
        .collect()
}

/// `0x55d4c2a3b120` as a number, so a pick can carry it by value.
fn parse_address(raw: &str) -> Option<u64> {
    u64::from_str_radix(raw.strip_prefix("0x")?, 16).ok()
}

fn hit_window(windows: &[SnapWindow], point: Point) -> Option<&SnapWindow> {
    windows.iter().find(|window| window.rect.contains(point))
}

#[derive(Clone)]
struct Pixels {
    bytes: glib::Bytes,
    width: i32,
    height: i32,
    rowstride: i32,
    alpha: bool,
}

impl Pixels {
    fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self> {
        let width = i32::try_from(width)?;
        let height = i32::try_from(height)?;
        Ok(Self {
            bytes: glib::Bytes::from_owned(rgba),
            width,
            height,
            rowstride: width.checked_mul(4).context("capture too wide")?,
            alpha: true,
        })
    }

    fn load(path: &Path) -> Result<Self> {
        let pixbuf = Pixbuf::from_file(path).context("load frozen PNG")?;
        Ok(Self {
            bytes: pixbuf.read_pixel_bytes(),
            width: pixbuf.width(),
            height: pixbuf.height(),
            rowstride: pixbuf.rowstride(),
            alpha: pixbuf.has_alpha(),
        })
    }

    fn from_ppm(bytes: &[u8]) -> Result<Self> {
        let mut cursor = 0usize;
        let next_token = |cur: &mut usize| -> Option<&[u8]> {
            while *cur < bytes.len() {
                if bytes[*cur] == b'#' {
                    while *cur < bytes.len() && bytes[*cur] != b'\n' {
                        *cur += 1;
                    }
                } else if bytes[*cur].is_ascii_whitespace() {
                    *cur += 1;
                } else {
                    break;
                }
            }
            let start = *cur;
            while *cur < bytes.len() && !bytes[*cur].is_ascii_whitespace() && bytes[*cur] != b'#' {
                *cur += 1;
            }
            (*cur > start).then_some(&bytes[start..*cur])
        };
        let magic = next_token(&mut cursor).context("empty PPM")?;
        if magic != b"P6" {
            bail!("unsupported PPM magic");
        }
        let width_tok = next_token(&mut cursor).context("missing PPM width")?;
        let height_tok = next_token(&mut cursor).context("missing PPM height")?;
        let maxval_tok = next_token(&mut cursor).context("missing PPM maxval")?;
        let width: i32 = std::str::from_utf8(width_tok)?.parse()?;
        let height: i32 = std::str::from_utf8(height_tok)?.parse()?;
        let maxval: u32 = std::str::from_utf8(maxval_tok)?.parse()?;
        if width <= 0 || height <= 0 || maxval != 255 {
            bail!("unsupported PPM dimensions or maxval");
        }
        if cursor >= bytes.len() || !bytes[cursor].is_ascii_whitespace() {
            bail!("missing PPM header separator");
        }
        cursor += 1;
        let rowstride = width.checked_mul(3).context("PPM capture too wide")?;
        let expected = usize::try_from(rowstride)?
            .checked_mul(usize::try_from(height)?)
            .context("PPM capture too large")?;
        let payload = bytes
            .get(cursor..cursor + expected)
            .context("truncated PPM pixel data")?;
        Ok(Self {
            bytes: glib::Bytes::from(payload),
            width,
            height,
            rowstride,
            alpha: false,
        })
    }

    fn load_ppm(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).context("read frozen PPM")?;
        Self::from_ppm(&bytes)
    }

    fn pixbuf(&self) -> Pixbuf {
        Pixbuf::from_bytes(
            &self.bytes,
            Colorspace::Rgb,
            self.alpha,
            8,
            self.width,
            self.height,
            self.rowstride,
        )
    }
}

struct FrozenFrame {
    monitor_origin: (i32, i32),
    bounds: Rect,
    windows: Vec<SnapWindow>,
    pixels: Pixels,
    /// Captured pixels per logical pixel.
    scale: f64,
}

/// Hyprland's window corners in captured pixels: `decoration:rounding` scaled to the
/// output, and `decoration:rounding_power` (2 = circle, 4 = squircle).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rounding {
    px: f64,
    power: f64,
}

struct TempCapture(PathBuf);

impl TempCapture {
    fn new() -> io::Result<Self> {
        let dir = crate::bridge_client::runtime_dir()
            .join(format!("freeze-{}", glib::uuid_string_random()));
        DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempCapture {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("frame.ppm"));
        let _ = fs::remove_file(self.0.join("frame.png"));
        let _ = fs::remove_dir(&self.0);
    }
}

fn hypr_json<T: serde::de::DeserializeOwned>(command: &str) -> Result<T> {
    let bytes =
        crate::hypr::json_bytes(command).with_context(|| format!("hyprctl {command} failed"))?;
    serde_json::from_slice(&bytes).with_context(|| format!("parse hyprctl {command}"))
}

fn hypr_option(name: &str, key: &str) -> Option<f64> {
    crate::hypr::option_json(name)?.get(key)?.as_f64()
}

/// Hyprland's corner for the window at `address`, in logical px: the window's own
/// `rounding` and `rounding_power` (window rules included), else the global decoration.
fn window_rounding_logical(address: Option<u64>) -> Rounding {
    let address = address.map(|a| format!("0x{a:x}"));
    let prop = |name: &str| {
        address
            .as_deref()
            .and_then(|a| crate::hypr::getprop(a, name))
    };
    let own = (prop("rounding"), prop("rounding_power"));
    let global = || {
        (
            hypr_option("decoration:rounding", "int"),
            hypr_option("decoration:rounding_power", "float"),
        )
    };
    let (px, power) = match own {
        (Some(px), Some(power)) => (Some(px), Some(power)),
        (px, power) => {
            let (gpx, gpower) = global();
            (px.or(gpx), power.or(gpower))
        }
    };
    Rounding::logical(px, power)
}

impl Rounding {
    const NONE: Self = Self {
        px: 0.0,
        power: 2.0,
    };

    /// Hyprland's radius and power with its defaults and ranges: no radius, power 2 (a
    /// circle), power between 1 and 10.
    fn logical(px: Option<f64>, power: Option<f64>) -> Self {
        Self {
            px: px.filter(|px| px.is_finite()).unwrap_or(0.0).max(0.0),
            power: power
                .filter(|p| p.is_finite())
                .unwrap_or(2.0)
                .clamp(1.0, 10.0),
        }
    }

    /// In captured pixels, at `scale` of them per logical pixel.
    fn scaled(self, scale: f64) -> Self {
        Self {
            px: self.px * scale.max(0.0),
            ..self
        }
    }
}

/// Runs `command` to completion within `budget`. A child still running at the deadline is
/// killed and reaped, so nothing that joins the caller can hang on it.
fn status_within(command: &mut Command, budget: Duration) -> Result<ExitStatus> {
    let mut child = command.spawn()?;
    wait_within(&mut child, budget)
}

/// Waits for `child` until `budget` runs out, then kills and reaps it.
pub(crate) fn wait_within(child: &mut std::process::Child, budget: Duration) -> Result<ExitStatus> {
    let deadline = Instant::now() + budget;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("timed out after {} ms", budget.as_millis());
        }
        std::thread::sleep(CHILD_POLL);
    }
}

fn hypr_permissions_enforced() -> bool {
    let Some(opt) = crate::hypr::option_json("ecosystem:enforce_permissions") else {
        return false;
    };
    opt.get("bool").and_then(serde_json::Value::as_bool) == Some(true)
        || opt.get("int").and_then(serde_json::Value::as_i64) == Some(1)
}

fn native_capture_session_identity() -> Option<(String, String)> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
        .ok()
        .filter(|s| !s.is_empty() && !s.contains('\t') && !s.contains('\n'))?;
    let exe = fs::canonicalize("/proc/self/exe").ok()?;
    let exe = exe.to_string_lossy();
    if exe.contains('\t') || exe.contains('\n') {
        return None;
    }
    Some((sig.clone(), format!("{sig}\t{exe}")))
}

fn native_capture_blocked_path() -> PathBuf {
    crate::bridge_client::runtime_dir().join("native-capture-blocked")
}

fn is_native_capture_blocked_in(path: &Path, key: &str) -> bool {
    fs::read_to_string(path)
        .map(|body| body.lines().any(|line| line == key))
        .unwrap_or(false)
}

fn record_native_capture_blocked_in(path: &Path, sig: &str, key: &str) {
    let prefix = format!("{sig}\t");
    let mut lines: Vec<String> = fs::read_to_string(path)
        .ok()
        .map(|body| {
            body.lines()
                .filter(|line| line.starts_with(&prefix))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    if !lines.iter().any(|line| line == key) {
        lines.push(key.to_string());
    }
    let Some(parent) = path.parent() else {
        return;
    };
    let tmp = parent.join(format!(
        ".native-capture-blocked.{}",
        glib::uuid_string_random()
    ));
    if let Ok(mut file) = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)
    {
        let content = format!("{}\n", lines.join("\n"));
        if file.write_all(content.as_bytes()).is_ok() {
            let _ = fs::rename(&tmp, path);
            return;
        }
        let _ = fs::remove_file(&tmp);
    }
}

fn looks_like_permission_timeout(err: &anyhow::Error) -> bool {
    err.to_string().contains("timed out waiting for the frame")
}

fn capture_output_grim(name: &str) -> Result<Pixels> {
    let temp = TempCapture::new()?;
    let ppm_path = temp.0.join("frame.ppm");
    let status = status_within(
        Command::new("grim")
            .args(["-t", "ppm", "-o", name])
            .arg(&ppm_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null()),
        GRIM_BUDGET,
    )
    .context("run grim")?;
    if !status.success() {
        bail!("grim couldn't capture {name}");
    }
    Pixels::load_ppm(&ppm_path).or_else(|_| Pixels::load(&ppm_path))
}

/// One output's pixels: straight from the compositor over `ext_image_copy_capture_v1`
/// into shared memory, or through `grim` when the compositor doesn't offer it or hasn't
/// allowlisted this executable for the active Hyprland session.
fn capture_output(name: &str) -> Result<Pixels> {
    let _grab = Grab::new();
    if crate::executable_is_deleted() {
        eprintln!("reaper-overlay: executable replaced on disk; using grim until re-exec");
        return capture_output_grim(name);
    }
    let session_id = native_capture_session_identity();
    if NATIVE_PROBE.load(Ordering::Acquire) == PROBE_BLOCKED {
        return capture_output_grim(name);
    }
    if let Some((_, ref key)) = session_id {
        if is_native_capture_blocked_in(&native_capture_blocked_path(), key) {
            NATIVE_PROBE.store(PROBE_BLOCKED, Ordering::Release);
            return capture_output_grim(name);
        }
    }

    let _probe_guard = if NATIVE_PROBE.load(Ordering::Acquire) == PROBE_UNKNOWN {
        Some(
            NATIVE_PROBE_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    } else {
        None
    };

    if NATIVE_PROBE.load(Ordering::Acquire) == PROBE_BLOCKED {
        return capture_output_grim(name);
    }
    if crate::executable_is_deleted() {
        return capture_output_grim(name);
    }

    match reaper_capture::shm_capture::capture_output_rgba_within(
        name,
        false,
        NATIVE_CAPTURE_BUDGET,
    ) {
        Ok(frame) => {
            NATIVE_PROBE.store(PROBE_ALLOWED, Ordering::Release);
            Pixels::from_rgba(frame.width, frame.height, frame.pixels)
        }
        Err(native) => {
            eprintln!("reaper-overlay: native capture unavailable ({native:#}); using grim");
            let pixels = capture_output_grim(name)?;
            if looks_like_permission_timeout(&native) && hypr_permissions_enforced() {
                NATIVE_PROBE.store(PROBE_BLOCKED, Ordering::Release);
                if let Some((ref sig, ref key)) = session_id {
                    record_native_capture_blocked_in(&native_capture_blocked_path(), sig, key);
                }
            }
            Ok(pixels)
        }
    }
}

impl FrozenFrame {
    fn capture(monitor: Monitor, logical_size: (i32, i32)) -> Result<Self> {
        let (width, height) = logical_size;
        let bounds = Rect::between((0.0, 0.0), (f64::from(width), f64::from(height)));
        let name = monitor.name.clone();
        let shot = std::thread::spawn(move || capture_output(&name));
        let clients = hypr_json("clients");
        let pixels = shot
            .join()
            .map_err(|_| anyhow!("capture worker stopped"))??;
        let scale = f64::from(pixels.width) / f64::from(width.max(1));
        let origin = (monitor.x, monitor.y);
        let windows = visible_windows(&monitor, bounds, clients?);
        Ok(Self {
            monitor_origin: origin,
            bounds,
            windows,
            pixels,
            scale,
        })
    }

    fn crop(&self, rect: Rect) -> Option<[i32; 4]> {
        rect.pixel_crop(self.bounds, (self.pixels.width, self.pixels.height))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Save, copy and show the corner thumbnail.
    Screenshot,
    /// Copy the words only; the pixels never reach disk history.
    Ocr,
    /// A private draft for Quick-Annotate; nothing is saved or copied until the user commits.
    Annotate,
    /// Copy to the clipboard with a shutter sound, nothing else.
    Quick,
    /// Select a region, scroll underneath with a floating HUD, and stitch into one tall image.
    Scroll,
}

/// What the selector hands back: the pixel crop and which corners are a window's own.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pick {
    crop: [i32; 4],
    corners: [bool; 4],
    /// The window picked whole, whose own corners the crop keeps.
    window: Option<u64>,
}

#[derive(Default)]
struct Selection {
    point: Option<Point>,
    drag: Option<Drag>,
    keyboard: Option<Rect>,
}

struct Drag {
    start: Point,
    crossed_threshold: bool,
}

impl Selection {
    fn update(&mut self, point: Point) {
        self.point = Some(point);
        if let Some(drag) = &mut self.drag {
            let dx = point.0 - drag.start.0;
            let dy = point.1 - drag.start.1;
            drag.crossed_threshold |= dx.hypot(dy) >= DRAG_THRESHOLD;
        }
    }

    fn keyboard_move(&mut self, frame: &FrozenFrame, dx: f64, dy: f64, resize: bool) {
        let bounds = frame.bounds;
        let crop = self.preview(frame).map(|(rect, _)| rect).unwrap_or(Rect {
            left: bounds.left + bounds.width() / 3.0,
            top: bounds.top + bounds.height() / 3.0,
            right: bounds.right - bounds.width() / 3.0,
            bottom: bounds.bottom - bounds.height() / 3.0,
        });
        self.keyboard = Some(if resize {
            Rect {
                right: (crop.right + dx).clamp(crop.left + 1.0, bounds.right),
                bottom: (crop.bottom + dy).clamp(crop.top + 1.0, bounds.bottom),
                ..crop
            }
        } else {
            let x = (crop.left + dx).clamp(bounds.left, bounds.right - crop.width());
            let y = (crop.top + dy).clamp(bounds.top, bounds.bottom - crop.height());
            Rect {
                left: x,
                top: y,
                right: x + crop.width(),
                bottom: y + crop.height(),
            }
        });
    }

    fn preview<'a>(&self, frame: &'a FrozenFrame) -> Option<(Rect, Option<&'a SnapWindow>)> {
        if let Some(rect) = self.keyboard {
            return Some((rect, None));
        }
        let mut point = self.point?;
        if let Some(drag) = &self.drag {
            if drag.crossed_threshold {
                return Rect::between(drag.start, point)
                    .within(frame.bounds)
                    .map(|rect| (rect, None));
            }
            point = drag.start;
        }
        hit_window(&frame.windows, point).map(|window| (window.rect, Some(window)))
    }

    fn pick(&self, frame: &FrozenFrame) -> Option<Pick> {
        let (rect, window) = self.preview(frame)?;
        let corners = window.map_or([false; 4], |w| w.rounded_corners(rect));
        Some(Pick {
            crop: frame.crop(rect)?,
            corners,
            window: window
                .filter(|_| corners.contains(&true))
                .and_then(|w| w.address),
        })
    }
}

fn draw_selection(
    cr: &cairo::Context,
    background: &cairo::Pattern,
    frame: &FrozenFrame,
    selection: &Selection,
) -> Result<()> {
    cr.save()?;
    cr.scale(
        frame.bounds.width() / f64::from(frame.pixels.width),
        frame.bounds.height() / f64::from(frame.pixels.height),
    );
    cr.set_source(background)?;
    cr.paint()?;
    cr.restore()?;

    let preview = selection.preview(frame);
    cr.save()?;
    cr.rectangle(0.0, 0.0, frame.bounds.width(), frame.bounds.height());
    if let Some((rect, _)) = preview {
        cr.rectangle(rect.left, rect.top, rect.width(), rect.height());
    }
    cr.set_fill_rule(cairo::FillRule::EvenOdd);
    cr.clip();
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.42);
    cr.paint()?;
    let dragging = selection
        .drag
        .as_ref()
        .is_some_and(|drag| drag.crossed_threshold);
    if dragging {
        if let Some((x, y)) = selection.point {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.30);
            cr.set_line_width(1.0);
            cr.set_dash(&[4.0, 5.0], 0.0);
            cr.move_to(x, 0.0);
            cr.line_to(x, frame.bounds.height());
            cr.move_to(0.0, y);
            cr.line_to(frame.bounds.width(), y);
            cr.stroke()?;
        }
    }
    cr.restore()?;

    if let Some((rect, _)) = preview {
        cr.set_source_rgb(0.98, 0.98, 1.0);
        cr.set_line_width(2.0);
        cr.rectangle(
            rect.left + 1.0,
            rect.top + 1.0,
            (rect.width() - 2.0).max(0.0),
            (rect.height() - 2.0).max(0.0),
        );
        cr.stroke()?;
        if dragging {
            for x in [rect.left, rect.right] {
                for y in [rect.top, rect.bottom] {
                    cr.rectangle(x - 3.0, y - 3.0, 6.0, 6.0);
                }
            }
            cr.fill()?;
        }
    }
    Ok(())
}

fn update_preview(
    area: &DrawingArea,
    badges: &Fixed,
    badge: &Label,
    frame: &FrozenFrame,
    selection: &Selection,
) {
    area.queue_draw();
    let Some((rect, title)) = selection.preview(frame) else {
        badge.set_visible(false);
        return;
    };
    let label = match title.map(|w| w.title.as_str()) {
        Some(title) => {
            let dimensions = format!("{:.0} × {:.0}", rect.width(), rect.height());
            if title.is_empty() {
                dimensions
            } else {
                let mut title = title.split_whitespace().collect::<Vec<_>>().join(" ");
                if let Some((end, _)) = title.char_indices().nth(40) {
                    title.truncate(end);
                    title.push('…');
                }
                format!("{title} · {dimensions}")
            }
        }
        None => {
            let Some([_, _, width, height]) = frame.crop(rect) else {
                badge.set_visible(false);
                return;
            };
            format!("{width} × {height}")
        }
    };
    badge.set_text(&label);
    badge.set_visible(true);
    let (_, badge_width, _, _) = badge.measure(gtk4::Orientation::Horizontal, -1);
    let (_, badge_height, _, _) = badge.measure(gtk4::Orientation::Vertical, badge_width);
    let width = f64::from(area.width());
    let height = f64::from(area.height());
    let left = rect.left * width / frame.bounds.width();
    let top = rect.top * height / frame.bounds.height();
    let x = (left + 8.0).min((width - f64::from(badge_width) - 8.0).max(0.0));
    let above = top - f64::from(badge_height) - 8.0;
    let y = if above >= 8.0 { above } else { top + 8.0 };
    badges.move_(
        badge,
        x.round(),
        y.min((height - f64::from(badge_height)).max(0.0)).round(),
    );
}

fn show_selector(
    app: &Application,
    monitor: &gdk::Monitor,
    frame: FrozenFrame,
    complete: impl FnOnce(Option<Pick>) + 'static,
) -> Result<()> {
    let surface = cairo::RecordingSurface::create(cairo::Content::Color, None)?;
    let cr = cairo::Context::new(&surface)?;
    cr.set_source_pixbuf(&frame.pixels.pixbuf(), 0.0, 0.0);
    let background = cr.source();
    background.set_extend(cairo::Extend::Pad);
    let one_to_one = (frame.bounds.width().round() as i32 - frame.pixels.width).abs() <= 1
        && (frame.bounds.height().round() as i32 - frame.pixels.height).abs() <= 1;
    background.set_filter(if one_to_one {
        cairo::Filter::Nearest
    } else {
        cairo::Filter::Best
    });

    let win = ApplicationWindow::builder()
        .application(app)
        .title("Reaper screenshot selector")
        .decorated(false)
        .build();
    win.add_css_class("reaper-window");
    win.add_css_class("reaper-freeze-window");
    crate::current_theme().apply_class(&win);
    win.init_layer_shell();
    win.set_monitor(Some(monitor));
    win.set_layer(Layer::Overlay);
    win.set_namespace(Some("reaper-freeze"));
    for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
        win.set_anchor(edge, true);
    }
    win.set_exclusive_zone(-1);
    win.set_keyboard_mode(KeyboardMode::Exclusive);

    let area = DrawingArea::new();
    area.set_focusable(true);
    area.set_cursor_from_name(Some("crosshair"));
    let badge = Label::builder()
        .halign(Align::Start)
        .valign(Align::Start)
        .can_target(false)
        .ellipsize(pango::EllipsizeMode::End)
        .max_width_chars(52)
        .visible(false)
        .build();
    badge.add_css_class("shot-selection-badge");

    let layers = Overlay::new();
    layers.set_child(Some(&area));
    let badges = Fixed::new();
    badges.set_can_target(false);
    badges.put(&badge, 0.0, 0.0);
    layers.add_overlay(&badges);
    layers.set_clip_overlay(&badges, true);
    let hint = Label::new(Some(
        "Arrows move · Shift+arrows resize · Enter captures · Esc cancels",
    ));
    hint.add_css_class("shot-selection-badge");
    hint.set_halign(Align::Center);
    hint.set_valign(Align::End);
    hint.set_margin_bottom(24);
    hint.set_margin_start(12);
    hint.set_margin_end(12);
    hint.set_wrap(true);
    hint.set_wrap_mode(pango::WrapMode::WordChar);
    hint.set_justify(gtk4::Justification::Center);
    hint.set_can_target(false);
    layers.add_overlay(&hint);
    win.set_child(Some(&layers));

    let frame = Rc::new(frame);
    let selection = Rc::new(RefCell::new(Selection::default()));
    let update = {
        let area = area.downgrade();
        let badge = badge.downgrade();
        let badges = badges.downgrade();
        let frame = Rc::clone(&frame);
        let selection = Rc::clone(&selection);
        Rc::new(move || {
            if let (Some(area), Some(badges), Some(badge)) =
                (area.upgrade(), badges.upgrade(), badge.upgrade())
            {
                update_preview(&area, &badges, &badge, &frame, &selection.borrow());
            }
        })
    };

    {
        let frame = Rc::clone(&frame);
        let selection = Rc::clone(&selection);
        area.set_draw_func(move |_, cr, width, height| {
            cr.scale(
                f64::from(width) / frame.bounds.width(),
                f64::from(height) / frame.bounds.height(),
            );
            let _ = draw_selection(cr, &background, &frame, &selection.borrow());
        });
    }

    let result = Rc::new(Cell::new(None));
    let complete = RefCell::new(Some(complete));
    {
        let result = Rc::clone(&result);
        win.connect_close_request(move |win| {
            let complete = complete.take();
            let crop = result.take();
            win.set_visible(false);
            if let Some(complete) = complete {
                complete(crop);
            }
            glib::Propagation::Proceed
        });
    }

    let to_logical = {
        let area = area.downgrade();
        let bounds = frame.bounds;
        move |x, y| {
            area.upgrade().map_or((x, y), |area| {
                (
                    x * bounds.width() / f64::from(area.width().max(1)),
                    y * bounds.height() / f64::from(area.height().max(1)),
                )
            })
        }
    };
    let motion = EventControllerMotion::new();
    {
        let state = Rc::clone(&selection);
        let update = Rc::clone(&update);
        let to_logical = to_logical.clone();
        motion.connect_motion(move |_, x, y| {
            if state.borrow().drag.is_none() {
                state.borrow_mut().update(to_logical(x, y));
                update();
            }
        });
    }
    {
        let state = Rc::clone(&selection);
        let update = Rc::clone(&update);
        motion.connect_leave(move |_| {
            if state.borrow().drag.is_none() {
                state.borrow_mut().point = None;
                update();
            }
        });
    }
    area.add_controller(motion);

    let drag = GestureDrag::new();
    drag.set_button(gdk::BUTTON_PRIMARY);
    {
        let state = Rc::clone(&selection);
        let update = Rc::clone(&update);
        let to_logical = to_logical.clone();
        drag.connect_drag_begin(move |_, x, y| {
            let start = to_logical(x, y);
            let mut selection = state.borrow_mut();
            selection.point = Some(start);
            selection.keyboard = None;
            selection.drag = Some(Drag {
                start,
                crossed_threshold: false,
            });
            drop(selection);
            update();
        });
    }
    let translate_offset = move |selection: &mut Selection, dx, dy| {
        if let Some((x, y)) = selection.drag.as_ref().map(|drag| drag.start) {
            let (dx, dy) = to_logical(dx, dy);
            selection.update((x + dx, y + dy));
        }
    };
    {
        let state = Rc::clone(&selection);
        let update = Rc::clone(&update);
        let translate_offset = translate_offset.clone();
        drag.connect_drag_update(move |_, dx, dy| {
            translate_offset(&mut state.borrow_mut(), dx, dy);
            update();
        });
    }
    {
        let win = win.downgrade();
        let frame = Rc::clone(&frame);
        let state = Rc::clone(&selection);
        let update = Rc::clone(&update);
        let result = Rc::clone(&result);
        drag.connect_drag_end(move |gesture, dx, dy| {
            let released = gesture.current_event().is_some_and(|event| {
                matches!(
                    event.event_type(),
                    gdk::EventType::ButtonRelease | gdk::EventType::TouchEnd
                )
            });
            if !released {
                return;
            }
            let mut selection = state.borrow_mut();
            translate_offset(&mut selection, dx, dy);
            let pick = selection.pick(&frame);
            selection.drag = None;
            drop(selection);
            if let (Some(pick), Some(win)) = (pick, win.upgrade()) {
                result.set(Some(pick));
                win.close();
            } else {
                update();
            }
        });
    }
    {
        let selection = Rc::clone(&selection);
        let update = Rc::clone(&update);
        drag.connect_cancel(move |_, _| {
            selection.borrow_mut().drag = None;
            update();
        });
    }
    area.add_controller(drag);

    let keys = EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    {
        let win = win.downgrade();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let step = 12.0;
            let offset = match key {
                gdk::Key::Left => Some((-step, 0.0)),
                gdk::Key::Right => Some((step, 0.0)),
                gdk::Key::Up => Some((0.0, -step)),
                gdk::Key::Down => Some((0.0, step)),
                _ => None,
            };
            if let Some((dx, dy)) = offset {
                let resize = modifiers.contains(gdk::ModifierType::SHIFT_MASK);
                selection.borrow_mut().keyboard_move(&frame, dx, dy, resize);
                update();
                return glib::Propagation::Stop;
            }
            match key {
                gdk::Key::Return | gdk::Key::KP_Enter => {
                    result.set(selection.borrow().pick(&frame));
                    if result.get().is_none() {
                        return glib::Propagation::Stop;
                    }
                }
                gdk::Key::space => result.set(frame.crop(frame.bounds).map(|crop| Pick {
                    crop,
                    corners: [false; 4],
                    window: None,
                })),
                gdk::Key::Escape => result.set(None),
                _ => return glib::Propagation::Proceed,
            }
            if let Some(win) = win.upgrade() {
                win.close();
            }
            glib::Propagation::Stop
        });
    }
    win.add_controller(keys);
    win.connect_map(move |_| {
        area.grab_focus();
    });
    win.present();
    Ok(())
}

fn write_new_png(path: &Path, png: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    if let Err(error) = file.write_all(png) {
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

/// Writes the `Screenshot_<stamp>.png` picture under a free name: private while it is written,
/// then readable as any picture the person saves under `umask`.
fn save_picture_in(dir: &Path, png: &[u8], stamp: &str, umask: u32) -> Result<PathBuf> {
    fs::create_dir_all(dir)?;
    for index in 1..1000 {
        let path = dir.join(reaper_core::user_file::screenshot_name(stamp, index));
        match write_new_png(&path, png).and_then(|()| {
            reaper_core::user_file::share_with_user_as(&path, umask).inspect_err(|_| {
                let _ = fs::remove_file(&path);
            })
        }) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            result => return result.map(|()| path).context("save picture"),
        }
    }
    bail!("couldn't choose a screenshot filename")
}

/// Gives the saved picture a name in Reaper's media folder for the Studio: a hard link, so the
/// pixels are stored once, or a private copy when the two folders are on different disks.
fn link_into_media(picture: &Path, media: &Path, png: &[u8]) -> Result<()> {
    match fs::hard_link(picture, media) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(error).context("media name taken")
        }
        Err(_) => write_new_png(media, png).context("save screenshot media"),
    }
}

/// Where [`store_in`] writes.
pub(crate) struct ShotFolders {
    pub media: PathBuf,
    pub pictures: PathBuf,
    pub projects: PathBuf,
    pub umask: u32,
}

impl ShotFolders {
    pub fn current() -> Self {
        Self {
            media: crate::pins_tray::media_dir(),
            pictures: crate::pins_tray::pictures_dir(),
            projects: reaper_core::project::projects_dir(),
            umask: reaper_core::user_file::session_umask(),
        }
    }
}

/// What a capture is saved as. Every kind lands in the screenshots folder; `studio` also
/// makes it a Studio project, through a link in Reaper's media folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Keep {
    pub studio: bool,
}

/// Saves `png` once in the screenshots folder and, with `keep.studio`, links it into Reaper's
/// media folder with its sidecar and a new Studio project written straight to disk (the
/// bridge isn't needed, so a stopped or busy bridge never holds a screenshot up).
pub(crate) fn store_in(
    folders: &ShotFolders,
    png: &[u8],
    now: &glib::DateTime,
    keep: Keep,
) -> Result<Source> {
    let (width, height) = png_size(png).context("not a PNG")?;
    let stamp = now.format("%Y%m%d_%H%M%S")?;
    let picture = save_picture_in(&folders.pictures, png, &stamp, folders.umask)?;
    if !keep.studio {
        return Ok(Source {
            path: picture.clone(),
            picture: Some(picture),
            ..Source::default()
        });
    }
    let id = format!("shot-{}{:06}", now.to_unix(), now.microsecond());
    let studio = (|| -> Result<PathBuf> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&folders.media)?;
        let media = folders.media.canonicalize()?.join(format!("{id}.png"));
        link_into_media(&picture, &media, png)?;
        let links = provenance::Links {
            picture: Some(picture.clone()),
            project_id: Some(id.clone()),
        };
        if let Err(error) = provenance::write_links(&media, &links) {
            eprintln!("reaper-overlay: couldn't link the screenshot twin: {error}");
        }
        let media_str = media.to_str().context("screenshot path isn't UTF-8")?;
        let title = format!("Capture {}", now.format("%H:%M")?);
        let created_at = now.to_utc()?.format_iso8601()?;
        let project = provenance::screenshot_project(
            &id,
            &title,
            created_at.as_str(),
            media_str,
            (width, height),
        );
        let project: reaper_core::project::ReaperProject =
            serde_json::from_value(project).context("build the Studio project")?;
        fs::create_dir_all(&folders.projects)?;
        if let Err(error) = reaper_core::project::create_project(&folders.projects, &project) {
            let _ = fs::remove_file(provenance::links_path(&media));
            let _ = fs::remove_file(&media);
            return Err(error).context("save the Studio project");
        }
        Ok(media)
    })();
    Ok(match studio {
        Ok(media) => Source {
            path: media.clone(),
            media: Some(media),
            picture: Some(picture),
            project_id: Some(id),
            draft: false,
        },
        Err(error) => {
            eprintln!("reaper-overlay: screenshot saved without a Studio project: {error:#}");
            Source {
                path: picture.clone(),
                picture: Some(picture),
                ..Source::default()
            }
        }
    })
}

/// How long `wl-copy` may take to read the bytes and go to the background.
const CLIPBOARD_BUDGET: Duration = Duration::from_secs(3);

fn copy_bytes(mime: &str, bytes: &[u8]) -> Result<()> {
    let mut child = Command::new("wl-copy")
        .args(["--type", mime])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("start wl-copy")?;
    let written = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("wl-copy has no input pipe"))
        .and_then(|mut stdin| stdin.write_all(bytes).context("write wl-copy input"));
    let status = wait_within(&mut child, CLIPBOARD_BUDGET);
    written?;
    if !status?.success() {
        bail!("wl-copy failed");
    }
    Ok(())
}

/// Reads the words in `png` from a private temporary file that is gone when this returns.
fn ocr_png(png: &[u8]) -> Result<&'static str> {
    let temp = TempCapture::new()?;
    let path = temp.0.join("frame.png");
    write_new_png(&path, png)?;
    let text = crate::ocr::read_text(&path, &crate::ocr::preferred_language());
    drop(temp);
    let Some(text) = text? else {
        bail!("tesseract isn't installed");
    };
    if text.is_empty() {
        return Ok("No text detected");
    }
    copy_bytes("text/plain;charset=utf-8", text.as_bytes())?;
    Ok("Text copied to clipboard")
}

enum ShotResult {
    Screenshot {
        source: Source,
        status: &'static str,
    },
    Draft(PathBuf),
    /// The raw shot is saved and copied; Quick Annotate opens on it.
    Annotate(Source),
    Copied,
    Ocr(&'static str),
}

/// Traces the crop outline with Hyprland's own corner (`r` px, superellipse `power`) on
/// the corners `[top-left, top-right, bottom-right, bottom-left]` flagged, square elsewhere.
fn window_outline(cr: &cairo::Context, w: f64, h: f64, r: f64, power: f64, corners: [bool; 4]) {
    let r = r.min(w * 0.5).min(h * 0.5);
    let k = 2.0 / power.max(1.0);
    let steps = 24;
    let corner = |cx: f64, cy: f64, a0: f64, on: bool, sx: f64, sy: f64| {
        if !on || r <= 0.0 {
            cr.line_to(cx + sx * r, cy + sy * r);
            return;
        }
        for i in 0..=steps {
            let a = a0 + std::f64::consts::FRAC_PI_2 * f64::from(i) / f64::from(steps);
            let (c, s) = (a.cos(), a.sin());
            cr.line_to(
                cx + r * c.signum() * c.abs().powf(k),
                cy + r * s.signum() * s.abs().powf(k),
            );
        }
    };
    use std::f64::consts::{FRAC_PI_2, PI};
    cr.new_sub_path();
    corner(w - r, r, -FRAC_PI_2, corners[1], 1.0, -1.0);
    corner(w - r, h - r, 0.0, corners[2], 1.0, 1.0);
    corner(r, h - r, FRAC_PI_2, corners[3], -1.0, 1.0);
    corner(r, r, PI, corners[0], -1.0, -1.0);
    cr.close_path();
}

fn encode_crop_png(
    pixbuf: &Pixbuf,
    [x, y, width, height]: [i32; 4],
    rounding: Rounding,
    corners: [bool; 4],
) -> Result<Vec<u8>> {
    let sub = pixbuf.new_subpixbuf(x, y, width, height);
    if rounding.px <= 0.5 || width <= 2 || height <= 2 || !corners.contains(&true) {
        return sub
            .save_to_bufferv("png", &[])
            .context("encode selected PNG");
    }
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height)
        .context("create rounded crop surface")?;
    {
        let cr = cairo::Context::new(&surface).context("create rounded crop context")?;
        cr.set_operator(cairo::Operator::Clear);
        cr.paint().context("clear rounded crop surface")?;
        cr.set_operator(cairo::Operator::Over);
        window_outline(
            &cr,
            f64::from(width),
            f64::from(height),
            rounding.px,
            rounding.power,
            corners,
        );
        cr.clip();
        cr.set_source_pixbuf(&sub, 0.0, 0.0);
        cr.paint().context("paint rounded crop")?;
    }
    let mut png = Vec::new();
    surface
        .write_to_png(&mut png)
        .context("encode rounded PNG")?;
    Ok(png)
}

fn png_size(png: &[u8]) -> Option<(i32, i32)> {
    let w = i32::try_from(u32::from_be_bytes(png.get(16..20)?.try_into().ok()?)).ok()?;
    let h = i32::try_from(u32::from_be_bytes(png.get(20..24)?.try_into().ok()?)).ok()?;
    Some((w, h))
}

/// Saves a finished screenshot (see [`store_in`]) and copies it when `copy` is set. Returns
/// its provenance and a status line. The Studio hears about it in the background.
pub(crate) fn store_screenshot(
    bridge: &BridgeClient,
    png: &[u8],
    copy: bool,
    keep: Keep,
) -> Result<(Source, &'static str)> {
    let now = glib::DateTime::now_local()?;
    let source = store_in(&ShotFolders::current(), png, &now, keep)?;
    let copied = copy
        && copy_bytes("image/png", png)
            .map_err(|error| eprintln!("reaper-overlay: clipboard error: {error}"))
            .is_ok();
    if source.project_id.is_some() {
        let mut bridge = bridge.clone();
        std::thread::spawn(move || bridge.signal_catalog_change());
    }
    let status = if copied {
        "Copied to clipboard"
    } else {
        "Saved to Pictures"
    };
    Ok((source, status))
}

fn draft_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{}-{nanos}", std::process::id())
}

fn finish_capture(
    bridge: BridgeClient,
    mode: Mode,
    pixels: Pixels,
    pick: Pick,
    scale: f64,
    prefs: ShotPrefs,
) -> Result<ShotResult> {
    let rounding = if pick.corners.contains(&true) {
        window_rounding_logical(pick.window).scaled(scale)
    } else {
        Rounding::NONE
    };
    let png = encode_crop_png(&pixels.pixbuf(), pick.crop, rounding, pick.corners)?;
    drop(pixels);
    finish_png(&bridge, mode, &png, prefs)
}

/// The preferences a capture reads, taken on the main thread before it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShotPrefs {
    /// Annotate saves and copies the raw shot the moment the editor opens.
    pub annotate_keeps_raw: bool,
}

impl ShotPrefs {
    pub fn current() -> Self {
        let keeps_raw = crate::ui().map(|ui| ui.prefs.borrow().annotate_keeps_raw);
        Self {
            annotate_keeps_raw: keeps_raw
                .unwrap_or_else(|| crate::pins_tray::Prefs::load().annotate_keeps_raw),
        }
    }
}

/// Does what `mode` asks with a finished capture.
fn finish_png(
    bridge: &BridgeClient,
    mode: Mode,
    png: &[u8],
    prefs: ShotPrefs,
) -> Result<ShotResult> {
    match mode {
        Mode::Quick => {
            store_screenshot(bridge, png, true, Keep { studio: false })?;
            Ok(ShotResult::Copied)
        }
        Mode::Ocr => ocr_png(png).map(ShotResult::Ocr),
        Mode::Annotate if prefs.annotate_keeps_raw => {
            store_screenshot(bridge, png, true, Keep { studio: true })
                .map(|(source, _)| ShotResult::Annotate(source))
        }
        Mode::Annotate => {
            let dir = crate::bridge_client::runtime_dir();
            let draft = provenance::write_draft(&dir, &draft_id(), png)
                .context("write the private annotate draft")?;
            Ok(ShotResult::Draft(draft))
        }
        Mode::Screenshot => store_screenshot(bridge, png, true, Keep { studio: true })
            .map(|(source, status)| ShotResult::Screenshot { source, status }),
        Mode::Scroll => Ok(ShotResult::Copied),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ScrollRegion {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    scale: f64,
}

impl ScrollRegion {
    fn for_pick(origin: (i32, i32), bounds: Rect, pixel_size: (i32, i32), crop: [i32; 4]) -> Self {
        let scale = (f64::from(pixel_size.0.max(1)) / bounds.width().max(1.0)).max(0.1);
        let x0 = (f64::from(crop[0]) / scale).round() as i32;
        let y0 = (f64::from(crop[1]) / scale).round() as i32;
        let x1 = (f64::from(crop[0] + crop[2]) / scale).round() as i32;
        let y1 = (f64::from(crop[1] + crop[3]) / scale).round() as i32;
        Self {
            x: origin.0 + x0,
            y: origin.1 + y0,
            w: (x1 - x0).max(2),
            h: (y1 - y0).max(2),
            scale,
        }
    }

    fn geometry(self) -> String {
        format!("{},{} {}x{}", self.x, self.y, self.w, self.h)
    }
}

const SCROLL_HUD_BAND: i32 = 96;
const SCROLL_SETTLE: Duration = Duration::from_millis(150);
const SCROLL_MAX_FRAMES: usize = 32;

fn scroll_hud_placement(region: ScrollRegion, monitor: (i32, i32, i32, i32)) -> (Edge, bool) {
    let (_, my, _, mh) = monitor;
    if region.y + region.h <= my + mh - SCROLL_HUD_BAND {
        (Edge::Bottom, false)
    } else if region.y >= my + SCROLL_HUD_BAND {
        (Edge::Top, false)
    } else {
        (Edge::Bottom, true)
    }
}

fn grim_scroll_frame(region: ScrollRegion, dest: &Path) -> Result<()> {
    let status = status_within(
        Command::new("grim")
            .args([
                "-s",
                &format!("{:.4}", region.scale),
                "-l",
                "1",
                "-g",
                &region.geometry(),
            ])
            .arg(dest)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
        GRIM_BUDGET,
    )?;
    if !status.success() {
        bail!("grim failed");
    }
    Ok(())
}

async fn capture_scroll_frame(
    win: &ApplicationWindow,
    hide_hud: bool,
    region: ScrollRegion,
    dest: PathBuf,
) -> Result<PathBuf> {
    if hide_hud {
        win.set_opacity(0.0);
        glib::timeout_future(SCROLL_SETTLE).await;
    }
    let out = dest.clone();
    let res = gio::spawn_blocking(move || grim_scroll_frame(region, &out))
        .await
        .map_err(|_| anyhow!("scroll capture worker stopped"))
        .and_then(|r| r);
    if hide_hud {
        win.set_opacity(1.0);
    }
    res.map(|()| dest)
}

fn open_scroll_hud(
    app: &Application,
    client: &Rc<RefCell<BridgeClient>>,
    pending: &Rc<Cell<bool>>,
    monitor: &gdk::Monitor,
    region: ScrollRegion,
    monitor_rect: (i32, i32, i32, i32),
) {
    let dir =
        crate::bridge_client::runtime_dir().join(format!("scroll-{}", glib::uuid_string_random()));
    if DirBuilder::new().mode(0o700).create(&dir).is_err() {
        pending.set(false);
        show_shot_status(app, "Couldn't start scroll capture");
        return;
    }
    let (edge, hide_hud) = scroll_hud_placement(region, monitor_rect);

    let win = ApplicationWindow::builder()
        .application(app)
        .title("Reaper scroll capture")
        .decorated(false)
        .resizable(false)
        .build();
    win.add_css_class("reaper-window");
    crate::current_theme().apply_class(&win);
    win.init_layer_shell();
    win.set_monitor(Some(monitor));
    win.set_layer(Layer::Overlay);
    win.set_namespace(Some("reaper-scroll"));
    win.set_anchor(edge, true);
    win.set_margin(edge, 28);
    win.set_exclusive_zone(-1);
    win.set_keyboard_mode(KeyboardMode::None);

    let bar = GtkBox::new(Orientation::Horizontal, 8);
    bar.add_css_class("toast-card");
    bar.set_margin_top(6);
    bar.set_margin_bottom(6);
    bar.set_margin_start(10);
    bar.set_margin_end(10);

    let status_lbl = Label::new(Some("Scroll · 1 frame"));
    status_lbl.add_css_class("pill-timer");
    let capture_btn = Button::with_label("+ Capture frame");
    capture_btn.add_css_class("pill-btn");
    let done_btn = Button::with_label("Done");
    done_btn.add_css_class("pill-cta");
    let cancel_btn = Button::with_label("Cancel");
    cancel_btn.add_css_class("pill-btn");

    bar.append(&status_lbl);
    bar.append(&capture_btn);
    bar.append(&done_btn);
    bar.append(&cancel_btn);
    win.set_child(Some(&bar));

    let frames: Rc<RefCell<Vec<PathBuf>>> = Rc::new(RefCell::new(Vec::new()));
    let working = Rc::new(Cell::new(true));
    let temp_dir = Rc::new(dir);
    let cleanup: Rc<dyn Fn()> = {
        let busy = RefCell::new(Some(crate::BusyGuard::new()));
        let pending = Rc::clone(pending);
        let temp_dir = Rc::clone(&temp_dir);
        Rc::new(move || {
            if busy.borrow_mut().take().is_some() {
                let _ = fs::remove_dir_all(temp_dir.as_ref());
                pending.set(false);
            }
        })
    };

    {
        let frames = Rc::clone(&frames);
        let working = Rc::clone(&working);
        let temp_dir = Rc::clone(&temp_dir);
        let status_lbl = status_lbl.clone();
        let capture_btn_c = capture_btn.clone();
        let done_btn_c = done_btn.clone();
        let win_w = win.downgrade();
        capture_btn.connect_clicked(move |_| {
            if working.get() || frames.borrow().len() >= SCROLL_MAX_FRAMES {
                return;
            }
            let Some(win) = win_w.upgrade() else {
                return;
            };
            working.set(true);
            capture_btn_c.set_sensitive(false);
            done_btn_c.set_sensitive(false);
            let next_idx = frames.borrow().len() + 1;
            let dest = temp_dir.join(format!("frame-{next_idx:02}.png"));
            let frames = Rc::clone(&frames);
            let working = Rc::clone(&working);
            let status_lbl = status_lbl.clone();
            let capture_btn = capture_btn_c.clone();
            let done_btn = done_btn_c.clone();
            glib::spawn_future_local(async move {
                let res = capture_scroll_frame(&win, hide_hud, region, dest).await;
                working.set(false);
                match res {
                    Ok(path) => {
                        sfx::play(Sound::Shutter);
                        frames.borrow_mut().push(path);
                        let n = frames.borrow().len();
                        status_lbl.set_text(&format!("Scroll · {n} frames"));
                        capture_btn.set_sensitive(n < SCROLL_MAX_FRAMES);
                    }
                    Err(_) => {
                        capture_btn.set_sensitive(true);
                        status_lbl.set_text("Capture failed · try again");
                    }
                }
                done_btn.set_sensitive(true);
            });
        });
    }

    {
        let app = app.clone();
        let client = Rc::clone(client);
        let frames = Rc::clone(&frames);
        let working = Rc::clone(&working);
        let status_lbl = status_lbl.clone();
        let capture_btn_c = capture_btn.clone();
        let done_btn_c = done_btn.clone();
        let cancel_btn_c = cancel_btn.clone();
        let cleanup = Rc::clone(&cleanup);
        let win_w = win.downgrade();
        done_btn.connect_clicked(move |_| {
            if working.get() {
                return;
            }
            working.set(true);
            capture_btn_c.set_sensitive(false);
            done_btn_c.set_sensitive(false);
            cancel_btn_c.set_sensitive(false);
            status_lbl.set_text("Stitching…");
            let list: Vec<String> = frames
                .borrow()
                .iter()
                .filter_map(|p| p.to_str().map(str::to_owned))
                .collect();
            let mut bridge = client.borrow().clone();
            let app = app.clone();
            let client = Rc::clone(&client);
            let cleanup = Rc::clone(&cleanup);
            let win_w = win_w.clone();
            let working_done = Rc::clone(&working);
            let capture_btn_done = capture_btn_c.clone();
            let done_btn_done = done_btn_c.clone();
            let cancel_btn_done = cancel_btn_c.clone();
            let status_done = status_lbl.clone();
            glib::spawn_future_local(async move {
                let res = gio::spawn_blocking(move || -> Result<ShotResult> {
                    bridge.refresh_token();
                    if list.len() < 2 {
                        let first = list.first().context("no scroll frame captured")?;
                        let bytes = fs::read(first)?;
                        return store_screenshot(&bridge, &bytes, true, Keep { studio: true })
                            .map(|(source, status)| ShotResult::Screenshot { source, status });
                    }
                    let resp = bridge.scroll_stitch(&list).map_err(|e| anyhow!(e))?;
                    let path = resp
                        .get("image_path")
                        .and_then(|v| v.as_str())
                        .context("scroll stitch did not return an image path")?;
                    let source = provenance::resolve(
                        Path::new(path),
                        &crate::pins_tray::media_dir(),
                        &crate::pins_tray::pictures_dir(),
                    );
                    Ok(ShotResult::Screenshot {
                        source,
                        status: "Scroll capture stitched",
                    })
                })
                .await
                .map_err(|_| anyhow!("stitch worker stopped"))
                .and_then(|r| r);
                match res {
                    Ok(ok) => {
                        cleanup();
                        if let Some(w) = win_w.upgrade() {
                            w.close();
                        }
                        deliver(&app, &client, Mode::Scroll, Ok(ok));
                    }
                    Err(err) => {
                        working_done.set(false);
                        capture_btn_done.set_sensitive(true);
                        done_btn_done.set_sensitive(true);
                        cancel_btn_done.set_sensitive(true);
                        status_done.set_text(&format!("Stitch failed: {err}"));
                    }
                }
            });
        });
    }

    {
        let win_w = win.downgrade();
        let working = Rc::clone(&working);
        let frames = Rc::clone(&frames);
        cancel_btn.connect_clicked(move |_| {
            if working.get() && !frames.borrow().is_empty() {
                return;
            }
            if let Some(w) = win_w.upgrade() {
                w.close();
            }
        });
    }

    {
        let cleanup = Rc::clone(&cleanup);
        win.connect_close_request(move |_| {
            cleanup();
            glib::Propagation::Proceed
        });
    }

    let app = app.clone();
    let first = temp_dir.join("frame-01.png");
    glib::spawn_future_local(async move {
        glib::timeout_future(SCROLL_SETTLE).await;
        let out = first.clone();
        let res = gio::spawn_blocking(move || grim_scroll_frame(region, &out))
            .await
            .map_err(|_| anyhow!("scroll capture worker stopped"))
            .and_then(|r| r);
        match res {
            Ok(()) => {
                frames.borrow_mut().push(first);
                working.set(false);
                win.present();
            }
            Err(error) => {
                cleanup();
                win.destroy();
                report_error(&app, Mode::Scroll, &error);
            }
        }
    });
}

async fn capture_pointer_output() -> Result<(gdk::Monitor, FrozenFrame)> {
    let monitor: Monitor = gio::spawn_blocking(|| {
        let layout = crate::hypr::monitors();
        let target =
            crate::pointer_hypr_monitor(&layout).context("Hyprland has no capture monitor")?;
        hypr_json::<Vec<Monitor>>("monitors")?
            .into_iter()
            .find(|monitor| monitor.name == target.name)
            .context("The capture monitor was disconnected")
    })
    .await
    .map_err(|_| anyhow!("monitor query worker stopped"))??;
    let output = crate::monitor_named(&monitor.name)
        .with_context(|| format!("capture output {} isn't available in GTK", monitor.name))?;
    let geometry =
        crate::monitor_layout(&output).context("The capture display was disconnected")?;
    if geometry.width() <= 0 || geometry.height() <= 0 {
        bail!("focused output has no logical size");
    }
    let frame = gio::spawn_blocking(move || {
        FrozenFrame::capture(monitor, (geometry.width(), geometry.height()))
    })
    .await
    .map_err(|_| anyhow!("screenshot worker stopped"))??;
    Ok((output, frame))
}

pub fn open(
    app: &Application,
    client: &Rc<RefCell<BridgeClient>>,
    pending: &Rc<Cell<bool>>,
    mode: Mode,
) {
    if pending.replace(true) {
        return;
    }
    let app = app.clone();
    let client = Rc::clone(client);
    let pending = Rc::clone(pending);
    glib::spawn_future_local(async move {
        let result = async {
            if !gtk4_layer_shell::is_supported() {
                bail!("layer shell isn't available");
            }
            let (output, frame) = capture_pointer_output().await?;
            let pixels = frame.pixels.clone();
            let scale = frame.scale;
            let origin = frame.monitor_origin;
            let bounds = frame.bounds;
            let pixel_size = (frame.pixels.width, frame.pixels.height);
            let shot_app = app.clone();
            let done = Rc::clone(&pending);
            let out_mon = output.clone();
            show_selector(&app, &output, frame, move |selection| {
                let Some(pick) = selection else {
                    done.set(false);
                    return;
                };
                if mode != Mode::Ocr {
                    sfx::play(Sound::Shutter);
                }
                if mode == Mode::Scroll {
                    let region = ScrollRegion::for_pick(origin, bounds, pixel_size, pick.crop);
                    let monitor_rect = (
                        origin.0,
                        origin.1,
                        bounds.width().round() as i32,
                        bounds.height().round() as i32,
                    );
                    open_scroll_hud(&shot_app, &client, &done, &out_mon, region, monitor_rect);
                    return;
                }
                let bridge = client.borrow().clone();
                let prefs = ShotPrefs::current();
                glib::spawn_future_local(async move {
                    let busy = crate::BusyGuard::new();
                    let result = gio::spawn_blocking(move || {
                        finish_capture(bridge, mode, pixels, pick, scale, prefs)
                    })
                    .await
                    .map_err(|_| anyhow!("screenshot worker stopped"))
                    .and_then(|result| result);
                    drop(busy);
                    done.set(false);
                    deliver(&shot_app, &client, mode, result);
                });
            })
        }
        .await;
        if let Err(error) = result {
            pending.set(false);
            report_error(&app, mode, &error);
        }
    });
}

fn deliver(
    app: &Application,
    client: &Rc<RefCell<BridgeClient>>,
    mode: Mode,
    result: Result<ShotResult>,
) {
    match result {
        Ok(ShotResult::Screenshot { source, status }) => {
            show_corner_screenshot_toast(app, client, source, status);
        }
        Ok(ShotResult::Draft(path)) => quick_annotate::open(app, client, Source::draft(path)),
        Ok(ShotResult::Annotate(source)) => {
            crate::notify_captures_changed();
            quick_annotate::open(app, client, source);
        }
        Ok(ShotResult::Copied) => {}
        Ok(ShotResult::Ocr(status)) => show_shot_status(app, status),
        Err(error) => report_error(app, mode, &error),
    }
}

/// Every output stitched at their layout positions, at the sharpest output's scale.
fn capture_all_png() -> Result<Vec<u8>> {
    let monitors: Vec<crate::hypr::MonitorInfo> =
        crate::hypr::json("monitors").context("list Hyprland monitors")?;
    if monitors.is_empty() {
        bail!("no monitors to capture");
    }
    let rects: Vec<(i32, i32, i32, i32)> = monitors.iter().map(|m| m.logical_rect()).collect();
    let x0 = rects.iter().map(|r| r.0).min().unwrap_or(0);
    let y0 = rects.iter().map(|r| r.1).min().unwrap_or(0);
    let x1 = rects.iter().map(|r| r.0 + r.2).max().unwrap_or(1);
    let y1 = rects.iter().map(|r| r.1 + r.3).max().unwrap_or(1);
    let scale = monitors
        .iter()
        .map(|m| m.scale)
        .fold(1.0_f64, f64::max)
        .clamp(1.0, 4.0);
    let width = (f64::from(x1 - x0) * scale).ceil() as i32;
    let height = (f64::from(y1 - y0) * scale).ceil() as i32;
    let workers: Vec<_> = monitors
        .iter()
        .map(|m| {
            let name = m.name.clone();
            std::thread::spawn(move || capture_output(&name))
        })
        .collect();
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height)
        .context("create the stitched canvas")?;
    {
        let cr = cairo::Context::new(&surface)?;
        for (worker, rect) in workers.into_iter().zip(&rects) {
            let pixels = worker
                .join()
                .map_err(|_| anyhow!("capture worker stopped"))??;
            let pb = pixels.pixbuf();
            cr.save()?;
            cr.translate(
                f64::from(rect.0 - x0) * scale,
                f64::from(rect.1 - y0) * scale,
            );
            cr.scale(
                f64::from(rect.2) * scale / f64::from(pb.width().max(1)),
                f64::from(rect.3) * scale / f64::from(pb.height().max(1)),
            );
            cr.set_source_pixbuf(&pb, 0.0, 0.0);
            cr.source().set_filter(cairo::Filter::Best);
            cr.paint()?;
            cr.restore()?;
        }
    }
    surface.flush();
    let mut png = Vec::new();
    surface.write_to_png(&mut png)?;
    Ok(png)
}

/// `--shot-all`: every monitor in one image, saved, copied and shown as a thumbnail.
pub fn open_all(app: &Application, client: &Rc<RefCell<BridgeClient>>, pending: &Rc<Cell<bool>>) {
    if pending.replace(true) {
        return;
    }
    let app = app.clone();
    let client = Rc::clone(client);
    let pending = Rc::clone(pending);
    let bridge = client.borrow().clone();
    glib::spawn_future_local(async move {
        let busy = crate::BusyGuard::new();
        let result = gio::spawn_blocking(move || {
            let png = capture_all_png()?;
            store_screenshot(&bridge, &png, true, Keep { studio: true })
        })
        .await
        .map_err(|_| anyhow!("screenshot worker stopped"))
        .and_then(|r| r);
        drop(busy);
        pending.set(false);
        if result.is_ok() {
            sfx::play(Sound::Shutter);
        }
        let result = result.map(|(source, status)| ShotResult::Screenshot { source, status });
        deliver(&app, &client, Mode::Screenshot, result);
    });
}

/// A capture without a selector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direct {
    /// The focused window, with its own rounded corners.
    Window,
    /// The monitor with keyboard focus.
    Monitor,
}

/// The output a window is on: its own monitor id, else the one holding its centre.
fn window_monitor(
    monitors: &[crate::hypr::MonitorInfo],
    window: &crate::hypr::WindowInfo,
) -> Option<crate::hypr::MonitorInfo> {
    let (cx, cy) = (
        window.at[0] + window.size[0] / 2,
        window.at[1] + window.size[1] / 2,
    );
    monitors
        .iter()
        .find(|m| m.id == window.monitor)
        .or_else(|| {
            monitors.iter().find(|m| {
                let (x, y, w, h) = m.logical_rect();
                cx >= x && cx < x + w && cy >= y && cy < y + h
            })
        })
        .cloned()
}

/// What a window shot crops from its monitor's picture: the pixel crop, which corners are
/// the window's own, and how many captured pixels make a logical one.
fn window_crop(
    monitor: &crate::hypr::MonitorInfo,
    window: &crate::hypr::WindowInfo,
    pixel_size: (i32, i32),
) -> Option<([i32; 4], [bool; 4], f64)> {
    let (mx, my, mw, mh) = monitor.logical_rect();
    let bounds = Rect::between((0.0, 0.0), (f64::from(mw), f64::from(mh)));
    let left = f64::from(window.at[0] - mx);
    let top = f64::from(window.at[1] - my);
    let full = Rect {
        left,
        top,
        right: left + f64::from(window.size[0]),
        bottom: top + f64::from(window.size[1]),
    };
    let snap = SnapWindow {
        rect: full.within(bounds)?,
        full,
        fullscreen: window.fullscreen != 0,
        title: String::new(),
        address: parse_address(&window.address),
    };
    let crop = snap.rect.pixel_crop(bounds, pixel_size)?;
    let scale = f64::from(pixel_size.0) / bounds.width().max(1.0);
    Some((crop, snap.rounded_corners(snap.rect), scale))
}

fn capture_window_png() -> Result<Vec<u8>> {
    let window = crate::hypr::active_window().context("No window has focus")?;
    let monitor = window_monitor(&crate::hypr::monitors(), &window)
        .context("The window's monitor was disconnected")?;
    let pixels = capture_output(&monitor.name)?;
    let (crop, corners, scale) = window_crop(&monitor, &window, (pixels.width, pixels.height))
        .context("The window is off screen")?;
    let rounding = if corners.contains(&true) {
        window_rounding_logical(parse_address(&window.address)).scaled(scale)
    } else {
        Rounding::NONE
    };
    encode_crop_png(&pixels.pixbuf(), crop, rounding, corners)
}

fn capture_focused_monitor_png() -> Result<Vec<u8>> {
    let monitors = crate::hypr::monitors();
    let monitor = monitors
        .iter()
        .find(|m| m.focused)
        .or_else(|| monitors.first())
        .context("Hyprland has no monitor")?;
    capture_output(&monitor.name)?
        .pixbuf()
        .save_to_bufferv("png", &[])
        .context("encode the monitor PNG")
}

/// `--window-shot` and `--monitor-shot`: captured by the overlay itself, then saved, copied
/// and shown as a thumbnail like every other screenshot.
pub fn open_direct(
    app: &Application,
    client: &Rc<RefCell<BridgeClient>>,
    pending: &Rc<Cell<bool>>,
    what: Direct,
) {
    if pending.replace(true) {
        return;
    }
    let app = app.clone();
    let client = Rc::clone(client);
    let pending = Rc::clone(pending);
    let bridge = client.borrow().clone();
    glib::spawn_future_local(async move {
        let busy = crate::BusyGuard::new();
        let result = gio::spawn_blocking(move || {
            let png = match what {
                Direct::Window => capture_window_png()?,
                Direct::Monitor => capture_focused_monitor_png()?,
            };
            store_screenshot(&bridge, &png, true, Keep { studio: true })
        })
        .await
        .map_err(|_| anyhow!("screenshot worker stopped"))
        .and_then(|r| r);
        drop(busy);
        pending.set(false);
        if result.is_ok() {
            sfx::play(Sound::Shutter);
        }
        let result = result.map(|(source, status)| ShotResult::Screenshot { source, status });
        deliver(&app, &client, Mode::Screenshot, result);
    });
}

fn report_error(app: &Application, mode: Mode, error: &anyhow::Error) {
    eprintln!("reaper-overlay: {error:#}");
    let message = match mode {
        Mode::Ocr => "Couldn't copy text from screenshot",
        Mode::Annotate => "Couldn’t open Quick Annotate",
        Mode::Scroll => "Couldn't complete scroll capture",
        Mode::Quick | Mode::Screenshot => "Couldn't take screenshot",
    };
    show_shot_status(app, message);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn the_pictures_twin_is_readable_like_any_saved_picture() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "reaper-overlay-twin-{}-{}",
            std::process::id(),
            glib::monotonic_time()
        ));
        let png = b"\x89PNG\r\n\x1a\nfake";
        let mode = |p: &Path| -> Result<u32> { Ok(fs::metadata(p)?.permissions().mode() & 0o777) };
        let first = save_picture_in(&dir, png, "20270101_000000", 0o022)?;
        assert_eq!(
            first.file_name(),
            Some("Screenshot_20270101_000000.png".as_ref())
        );
        assert_eq!(mode(&first)?, 0o644);
        let second = save_picture_in(&dir, png, "20270101_000000", 0o027)?;
        assert_eq!(
            second.file_name(),
            Some("Screenshot_20270101_000000-2.png".as_ref())
        );
        assert_eq!(mode(&second)?, 0o640);
        assert_eq!(fs::read(&second)?, png);
        fs::remove_dir_all(&dir)?;
        Ok(())
    }

    fn a_png(width: u32, height: u32) -> Result<Vec<u8>> {
        let surface =
            cairo::ImageSurface::create(cairo::Format::ARgb32, width as i32, height as i32)?;
        let mut png = Vec::new();
        surface.write_to_png(&mut png)?;
        Ok(png)
    }

    pub(crate) fn shot_folders(root: &Path) -> ShotFolders {
        ShotFolders {
            media: root.join("data/media"),
            pictures: root.join("Pictures/Screenshots"),
            projects: root.join("data/projects"),
            umask: 0o022,
        }
    }

    #[test]
    fn a_screenshot_is_stored_once_and_linked_into_the_studio() -> Result<()> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let root = crate::provenance::tests::TempDir::new("store-once")?;
        let folders = shot_folders(&root.0);
        let png = a_png(40, 30)?;
        let now = glib::DateTime::from_local(2027, 1, 2, 3, 4, 5.0)?;
        let source = store_in(&folders, &png, &now, Keep { studio: true })?;
        let picture = source.picture.clone().context("picture")?;
        let media = source.media.clone().context("media")?;
        assert_eq!(
            picture.file_name(),
            Some("Screenshot_20270102_030405.png".as_ref())
        );
        assert_eq!(picture.parent(), Some(folders.pictures.as_path()));
        assert_eq!(fs::metadata(&picture)?.permissions().mode() & 0o777, 0o644);
        assert_eq!(
            fs::metadata(&picture)?.ino(),
            fs::metadata(&media)?.ino(),
            "the Studio's copy is a link, not a second file"
        );
        assert_eq!(fs::read(&media)?, png);
        let id = source.project_id.clone().context("project")?;
        let project = reaper_core::project::load_project(&folders.projects, &id)?;
        let reaper_core::project::ReaperProject::Screenshot(project) = project else {
            bail!("not a screenshot project");
        };
        assert_eq!(Path::new(&project.image_path), media);
        assert_eq!((project.width, project.height), (40, 30));
        assert_eq!(
            provenance::read_links(&media).and_then(|l| l.picture),
            Some(picture.clone())
        );
        let resolved = provenance::resolve(&picture, &folders.media, &folders.pictures);
        assert_eq!(resolved.media, Some(media.clone()));
        assert_eq!(resolved.project_id, Some(id));

        let quick = store_in(&folders, &png, &now, Keep { studio: false })?;
        assert_eq!(
            quick.picture.as_deref().and_then(Path::file_name),
            Some("Screenshot_20270102_030405-2.png".as_ref())
        );
        assert!(quick.media.is_none() && quick.project_id.is_none());
        assert_eq!(
            fs::read_dir(&folders.media)?
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().ends_with(".png"))
                .count(),
            1,
            "a quick shot goes to Pictures only"
        );
        Ok(())
    }

    #[test]
    fn a_media_folder_on_another_disk_gets_a_private_copy() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::provenance::tests::TempDir::new("store-copy")?;
        let png = a_png(8, 8)?;
        let picture = root.0.join("Screenshot_x.png");
        fs::write(&picture, &png)?;
        let media = root.0.join("missing-dir/shot-1.png");
        assert!(link_into_media(&picture, &media, &png).is_err());
        fs::create_dir_all(root.0.join("media"))?;
        let media = root.0.join("media/shot-1.png");
        fs::write(&media, b"taken")?;
        assert!(
            link_into_media(&picture, &media, &png).is_err(),
            "an existing media name is never replaced"
        );
        let other = root.0.join("media/shot-2.png");
        let copy = write_new_png(&other, &png);
        assert!(copy.is_ok());
        assert_eq!(fs::metadata(&other)?.permissions().mode() & 0o777, 0o600);
        Ok(())
    }

    #[test]
    fn window_corners_use_hyprlands_defaults_ranges_and_the_output_scale() {
        let r = Rounding::logical(Some(18.0), Some(4.0));
        assert_eq!(
            r,
            Rounding {
                px: 18.0,
                power: 4.0
            }
        );
        assert_eq!(
            r.scaled(1.5),
            Rounding {
                px: 27.0,
                power: 4.0
            },
            "logical px become captured px"
        );
        assert_eq!(
            Rounding::logical(Some(96.0), None),
            Rounding {
                px: 96.0,
                power: 2.0
            },
            "a large window-rule radius is kept; the outline clamps it to the crop"
        );
        assert_eq!(Rounding::logical(None, None), Rounding::NONE);
        assert_eq!(Rounding::logical(Some(-3.0), Some(0.2)).px, 0.0);
        assert_eq!(Rounding::logical(Some(4.0), Some(0.2)).power, 1.0);
        assert_eq!(Rounding::logical(Some(4.0), Some(40.0)).power, 10.0);
        assert_eq!(
            Rounding::logical(Some(f64::NAN), Some(f64::NAN)),
            Rounding::NONE
        );
        assert_eq!(parse_address("0x55d4c2a3b120"), Some(0x55d4_c2a3_b120));
        assert_eq!(parse_address("55d4"), None);
        assert_eq!(parse_address("0xzz"), None);
    }

    #[test]
    fn a_squircle_corner_is_clear_outside_hyprlands_curve() -> Result<()> {
        let pixbuf = Pixbuf::new(Colorspace::Rgb, false, 8, 64, 64).context("pixbuf")?;
        pixbuf.fill(0xffff_ffff);
        let corner = |power: f64, at: (usize, usize)| -> Result<u8> {
            let png = encode_crop_png(
                &pixbuf,
                [0, 0, 64, 64],
                Rounding { px: 20.0, power },
                [true; 4],
            )?;
            let mut surface = cairo::ImageSurface::create_from_png(&mut std::io::Cursor::new(png))?;
            let stride = surface.stride() as usize;
            let data = surface.data()?;
            Ok(data[at.1 * stride + at.0 * 4 + 3])
        };
        assert_eq!(corner(2.0, (0, 0))?, 0, "the very corner is cut");
        assert_eq!(corner(4.0, (0, 0))?, 0);
        assert_eq!(corner(2.0, (32, 32))?, 255, "the middle is untouched");
        let circle = corner(2.0, (4, 4))?;
        let squircle = corner(4.0, (4, 4))?;
        assert!(
            squircle > circle,
            "a squircle (power 4) keeps more of the corner than a circle: {squircle} vs {circle}"
        );
        Ok(())
    }

    fn monitor(id: i64, x: i32, y: i32, w: i32, h: i32, scale: f64) -> crate::hypr::MonitorInfo {
        crate::hypr::MonitorInfo {
            id,
            name: format!("OUT-{id}"),
            focused: false,
            x,
            y,
            width: w,
            height: h,
            scale,
            transform: 0,
            reserved: [0; 4],
        }
    }

    fn client(
        at: [i32; 2],
        size: [i32; 2],
        monitor: i64,
        fullscreen: i32,
    ) -> crate::hypr::WindowInfo {
        crate::hypr::WindowInfo {
            address: "0x1f".into(),
            at,
            size,
            fullscreen,
            monitor,
        }
    }

    #[test]
    fn a_window_shot_crops_its_own_monitor_at_its_scale() -> Result<()> {
        let laptop = monitor(0, 0, 0, 2880, 1800, 1.5);
        let desk = monitor(1, 1920, 0, 2560, 1440, 1.0);
        let monitors = [laptop.clone(), desk.clone()];
        let win = client([2000, 100], [800, 600], 1, 0);
        assert_eq!(window_monitor(&monitors, &win).map(|m| m.id), Some(1));
        let stray = client([100, 100], [200, 200], 7, 0);
        assert_eq!(
            window_monitor(&monitors, &stray).map(|m| m.id),
            Some(0),
            "an unknown monitor id falls back to the one under the window's centre"
        );
        let (crop, corners, scale) = window_crop(&desk, &win, (2560, 1440)).context("crop")?;
        assert_eq!(crop, [80, 100, 800, 600]);
        assert_eq!(corners, [true; 4]);
        assert_eq!(scale, 1.0);

        let on_laptop = client([10, 20], [400, 300], 0, 0);
        let (crop, _, scale) = window_crop(&laptop, &on_laptop, (2880, 1800)).context("crop")?;
        assert_eq!(crop, [15, 30, 600, 450], "logical px times 1.5");
        assert_eq!(scale, 1.5);

        let full = client([1920, 0], [2560, 1440], 1, 1);
        let (_, corners, _) = window_crop(&desk, &full, (2560, 1440)).context("crop")?;
        assert_eq!(
            corners, [false; 4],
            "a fullscreen window has no rounded corners"
        );

        let hanging = client([4300, 1000], [400, 600], 1, 0);
        let (crop, corners, _) = window_crop(&desk, &hanging, (2560, 1440)).context("crop")?;
        assert_eq!(crop, [2380, 1000, 180, 440]);
        assert_eq!(
            corners,
            [true, false, false, false],
            "only the corner the monitor edge didn't cut is rounded"
        );
        assert!(window_crop(&desk, &client([9000, 0], [10, 10], 1, 0), (2560, 1440)).is_none());
        Ok(())
    }

    #[test]
    fn a_stalled_helper_is_killed_at_its_deadline() -> Result<()> {
        let started = Instant::now();
        let stalled = status_within(
            Command::new("sleep").arg("30").stdin(Stdio::null()),
            Duration::from_millis(150),
        );
        assert!(stalled.is_err(), "a helper past its budget is an error");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "and is not waited for"
        );
        let done = status_within(Command::new("true").stdin(Stdio::null()), GRIM_BUDGET)?;
        assert!(done.success());
        let failed = status_within(Command::new("false").stdin(Stdio::null()), GRIM_BUDGET)?;
        assert!(!failed.success());
        Ok(())
    }
    fn full(width: f64, height: f64) -> Rect {
        Rect::between((0.0, 0.0), (width, height))
    }

    #[test]
    fn pixel_crop_at_native_scale() {
        let bounds = full(2560.0, 1440.0);
        let size = (2560, 1440);
        assert_eq!(bounds.pixel_crop(bounds, size), Some([0, 0, 2560, 1440]));
        let selection = Rect::between((945.0, 637.0), (103.0, 123.0));
        assert_eq!(
            selection.pixel_crop(bounds, size),
            Some([103, 123, 842, 514])
        );
    }

    #[test]
    fn pixel_crop_at_fractional_scale() {
        let bounds = full(1920.0, 1080.0);
        let size = (2560, 1440);
        assert_eq!(bounds.pixel_crop(bounds, size), Some([0, 0, 2560, 1440]));
        let selection = Rect::between((101.0, 201.0), (733.0, 587.0));
        assert_eq!(
            selection.pixel_crop(bounds, size),
            Some([134, 268, 844, 515])
        );
        let clipped = Rect::between((1900.0, -4.0), (2000.0, 5.0));
        assert_eq!(clipped.pixel_crop(bounds, size), Some([2533, 0, 27, 7]));
        let line = Rect::between((400.0, 300.0), (400.0, 500.0));
        assert_eq!(line.pixel_crop(bounds, size), None);
    }

    #[test]
    fn hit_testing_uses_frontmost_visible_window_and_half_open_edges() {
        let window = |a, b, title: &str| SnapWindow {
            rect: Rect::between(a, b),
            full: Rect::between(a, b),
            fullscreen: false,
            title: title.into(),
            address: None,
        };
        let windows = [
            window((30.0, 30.0), (150.0, 100.0), "front"),
            window((10.0, 10.0), (200.0, 200.0), "back"),
        ];
        let hit = |point| hit_window(&windows, point).map(|w| w.title.as_str());
        assert_eq!(hit((30.0, 30.0)), Some("front"));
        assert_eq!(hit((150.0, 100.0)), Some("back"));
        assert_eq!(hit((200.0, 100.0)), None);
    }

    #[test]
    fn rounded_window_crop_masks_corners_to_transparent() -> Result<()> {
        let mut pixels = vec![240u8; 64 * 64 * 4];
        for px in pixels.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let pb = Pixbuf::from_bytes(
            &glib::Bytes::from(&pixels),
            Colorspace::Rgb,
            true,
            8,
            64,
            64,
            64 * 4,
        );
        let round = Rounding {
            px: 16.0,
            power: 2.0,
        };
        let png = encode_crop_png(&pb, [0, 0, 64, 64], round, [true; 4])?;
        let mut cursor = std::io::Cursor::new(png);
        let mut surface = cairo::ImageSurface::create_from_png(&mut cursor)?;
        let stride = surface.stride() as usize;
        let data = surface.data()?;
        assert_eq!(data[3], 0, "top-left corner must be transparent");
        let mid = 32 * stride + 32 * 4;
        assert_eq!(data[mid + 3], 255, "center pixel must remain opaque");
        Ok(())
    }

    fn corner_alphas(png: Vec<u8>) -> Result<[u8; 4]> {
        let mut surface = cairo::ImageSurface::create_from_png(&mut std::io::Cursor::new(png))?;
        let (w, h) = (surface.width() as usize, surface.height() as usize);
        let stride = surface.stride() as usize;
        let data = surface.data()?;
        let a = |x: usize, y: usize| data[y * stride + x * 4 + 3];
        Ok([a(0, 0), a(w - 1, 0), a(w - 1, h - 1), a(0, h - 1)])
    }

    #[test]
    fn only_real_unclipped_window_corners_are_rounded() -> Result<()> {
        let mut pixels = vec![200u8; 64 * 48 * 4];
        for px in pixels.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let pb = Pixbuf::from_bytes(
            &glib::Bytes::from(&pixels),
            Colorspace::Rgb,
            true,
            8,
            64,
            48,
            64 * 4,
        );
        let round = Rounding {
            px: 12.0,
            power: 4.0,
        };
        let full = Rect::between((100.0, -40.0), (300.0, 200.0));
        let win = SnapWindow {
            rect: full
                .within(Rect::between((0.0, 0.0), (250.0, 400.0)))
                .context("visible")?,
            full,
            fullscreen: false,
            title: "clipped".into(),
            address: Some(0xabc),
        };
        let corners = win.rounded_corners(win.rect);
        assert_eq!(
            corners,
            [false, false, false, true],
            "top edge and right edge are cut by the output; only bottom-left is the window's"
        );
        let png = encode_crop_png(&pb, [0, 0, 64, 48], round, corners)?;
        assert_eq!(corner_alphas(png)?, [255, 255, 255, 0]);

        let fullscreen = SnapWindow {
            fullscreen: true,
            rect: full,
            ..win
        };
        assert_eq!(fullscreen.rounded_corners(full), [false; 4]);
        let png = encode_crop_png(&pb, [0, 0, 64, 48], round, [false; 4])?;
        assert_eq!(corner_alphas(png)?, [255; 4], "square crops stay square");
        Ok(())
    }

    #[test]
    fn png_size_reads_the_ihdr() -> Result<()> {
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 37, 21)?;
        let mut png = Vec::new();
        surface.write_to_png(&mut png)?;
        assert_eq!(png_size(&png), Some((37, 21)));
        assert_eq!(png_size(b"nope"), None);
        Ok(())
    }

    #[test]
    fn scroll_region_maps_pixel_crops_to_logical_grim_geometry_at_any_scale() {
        let bounds = Rect::between((0.0, 0.0), (1280.0, 800.0));
        let r = ScrollRegion::for_pick((1920, 0), bounds, (1920, 1200), [150, 300, 901, 451]);
        assert_eq!((r.x, r.y, r.w, r.h), (2020, 200, 601, 301));
        assert!((r.scale - 1.5).abs() < 1e-9);
        assert_eq!(r.geometry(), "2020,200 601x301");

        let flat = Rect::between((0.0, 0.0), (2560.0, 1440.0));
        let r = ScrollRegion::for_pick((-2560, 0), flat, (2560, 1440), [0, 0, 1, 1]);
        assert_eq!((r.x, r.y, r.w, r.h), (-2560, 0, 2, 2));
        assert!((r.scale - 1.0).abs() < 1e-9);
    }

    #[test]
    fn scroll_hud_avoids_the_region_it_captures() {
        let mon = (0, 0, 1280, 800);
        let region = |y: i32, h: i32| ScrollRegion {
            x: 100,
            y,
            w: 400,
            h,
            scale: 1.0,
        };
        assert_eq!(
            scroll_hud_placement(region(50, 300), mon),
            (Edge::Bottom, false)
        );
        assert_eq!(
            scroll_hud_placement(region(400, 400), mon),
            (Edge::Top, false)
        );
        assert_eq!(
            scroll_hud_placement(region(0, 800), mon),
            (Edge::Bottom, true)
        );
        assert_eq!(
            scroll_hud_placement(region(1440 + 50, 300), (0, 1440, 1280, 800)),
            (Edge::Bottom, false)
        );
    }

    #[test]
    fn ppm_parser_decodes_binary_p6_and_rejects_malformed_input() -> Result<()> {
        let mut raw = b"P6\n# grim capture\n2 1\n255\n".to_vec();
        raw.extend_from_slice(&[10, 20, 30, 40, 50, 60]);
        let pixels = Pixels::from_ppm(&raw)?;
        assert_eq!((pixels.width, pixels.height, pixels.rowstride), (2, 1, 6));
        assert!(!pixels.alpha);
        assert_eq!(pixels.bytes.as_ref(), &[10, 20, 30, 40, 50, 60]);

        assert!(Pixels::from_ppm(b"P3\n1 1\n255\n0 0 0").is_err());
        assert!(Pixels::from_ppm(b"P6\n2 1\n255\n123").is_err());
        assert!(Pixels::from_ppm(b"P6\n1 1\n65535\n123456").is_err());
        Ok(())
    }

    #[test]
    fn native_capture_block_cache_is_scoped_to_hyprland_session_and_exe() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("reaper-perm-cache-{}", glib::uuid_string_random()));
        fs::create_dir_all(&dir)?;
        let path = dir.join("native-capture-blocked");

        let sig_old = "abc_100";
        let sig_new = "def_200";
        let key_old = format!("{sig_old}\t/home/u/.local/bin/reaper-overlay");
        let key_dev = format!("{sig_old}\t/home/u/reaper/target/release/reaper-overlay");
        let key_new = format!("{sig_new}\t/home/u/.local/bin/reaper-overlay");

        assert!(!is_native_capture_blocked_in(&path, &key_old));
        record_native_capture_blocked_in(&path, sig_old, &key_old);
        assert!(is_native_capture_blocked_in(&path, &key_old));
        assert!(!is_native_capture_blocked_in(&path, &key_dev));
        assert!(!is_native_capture_blocked_in(&path, &key_new));

        // Same session, second executable preserves the first entry.
        record_native_capture_blocked_in(&path, sig_old, &key_dev);
        assert!(is_native_capture_blocked_in(&path, &key_old));
        assert!(is_native_capture_blocked_in(&path, &key_dev));

        // New Hyprland session (relogin) prunes stale session entries.
        record_native_capture_blocked_in(&path, sig_new, &key_new);
        assert!(is_native_capture_blocked_in(&path, &key_new));
        assert!(!is_native_capture_blocked_in(&path, &key_old));
        assert!(!is_native_capture_blocked_in(&path, &key_dev));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn permission_timeout_classifier_matches_only_frame_wait_timeouts() {
        assert!(looks_like_permission_timeout(&anyhow!(
            "Wayland capture timed out waiting for the frame"
        )));
        assert!(!looks_like_permission_timeout(&anyhow!(
            "Wayland output 'DP-1' not found"
        )));
        assert!(!looks_like_permission_timeout(&anyhow!(
            "compositor has no ext_image_copy_capture_manager_v1"
        )));
    }
}
