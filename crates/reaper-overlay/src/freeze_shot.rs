use crate::bridge_client::RegionRect;
use crate::provenance::{self, Source};
use crate::sfx::{self, Sound};
use crate::{quick_annotate, show_corner_screenshot_toast, show_shot_status, BridgeClient};
use anyhow::{anyhow, bail, Context, Result};
use gtk4::gdk_pixbuf::{Colorspace, Pixbuf};
use gtk4::prelude::*;
use gtk4::{
    cairo, gdk, gio, glib, pango, Align, Application, ApplicationWindow, Box as GtkBox,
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
use std::sync::{Arc, Mutex};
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

    /// Whether all of `self` lies on `bounds`.
    fn inside(self, bounds: Self) -> bool {
        self.left >= bounds.left - EDGE_SLACK
            && self.top >= bounds.top - EDGE_SLACK
            && self.right <= bounds.right + EDGE_SLACK
            && self.bottom <= bounds.bottom + EDGE_SLACK
    }

    fn pixel_crop(self, bounds: Self, (width, height): (i32, i32)) -> Option<[i32; 4]> {
        let rect = self.within(bounds)?;
        let sx = f64::from(width) / bounds.width();
        let sy = f64::from(height) / bounds.height();
        let left = snap((rect.left - bounds.left) * sx).floor() as i32;
        let top = snap((rect.top - bounds.top) * sy).floor() as i32;
        let right = (snap((rect.right - bounds.left) * sx).ceil() as i32).min(width);
        let bottom = (snap((rect.bottom - bounds.top) * sy).ceil() as i32).min(height);
        Some([left, top, right - left, bottom - top])
    }
}

/// How far apart two layout edges may be and still be the same edge.
const EDGE_SLACK: f64 = 1e-6;

/// `value`, or the whole number it is within float noise of, so a point moved into layout
/// coordinates and back floors and ceils as it did before the move.
fn snap(value: f64) -> f64 {
    let whole = value.round();
    if (value - whole).abs() < EDGE_SLACK {
        whole
    } else {
        value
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
    active_workspace: Workspace,
    special_workspace: Workspace,
    /// The output this one mirrors, or `none`.
    #[serde(default, rename = "mirrorOf")]
    mirror_of: String,
}

impl Monitor {
    fn mirrors(&self) -> bool {
        !self.mirror_of.is_empty() && self.mirror_of != "none"
    }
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
    /// The desk output the window belongs to.
    home: usize,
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

/// The windows showing on `monitor`, frontmost first, in layout coordinates and clipped to
/// `clip`. Each is tagged with `home`, the monitor's place on the desk.
fn visible_windows(
    monitor: &Monitor,
    home: usize,
    clip: Rect,
    clients: &[Client],
) -> Vec<SnapWindow> {
    let special = monitor.special_workspace.id;
    let mut clients: Vec<&Client> = clients.iter().collect();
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
            let left = f64::from(client.at[0]);
            let top = f64::from(client.at[1]);
            let full = Rect {
                left,
                top,
                right: left + f64::from(client.size[0]),
                bottom: top + f64::from(client.size[1]),
            };
            let rect = full.within(clip)?;
            let title = if client.title.is_empty() {
                &client.class
            } else {
                &client.title
            };
            Some(SnapWindow {
                rect,
                full,
                fullscreen: client.fullscreen != 0,
                title: title.clone(),
                address: parse_address(&client.address),
                home,
            })
        })
        .collect()
}

/// `0x55d4c2a3b120` as a number, so a pick can carry it by value.
fn parse_address(raw: &str) -> Option<u64> {
    u64::from_str_radix(raw.strip_prefix("0x")?, 16).ok()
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

/// One output on the desk: its name, where it sits in Hyprland's layout (logical px), and
/// the size its pixels come in (from Hyprland until they arrive, then their own).
struct DeskOutput {
    name: String,
    bounds: Rect,
    pixel_size: Cell<(i32, i32)>,
}

/// Every output the picker froze, in layout coordinates. Output 0 is the one under the
/// pointer; with one monitor the desk is that monitor.
struct Desk {
    outputs: Vec<DeskOutput>,
    windows: Vec<SnapWindow>,
    /// The box around every output.
    extent: Rect,
}

impl Desk {
    fn new(monitors: &[(Monitor, crate::hypr::MonitorInfo)], clients: &[Client]) -> Self {
        let outputs: Vec<DeskOutput> = monitors
            .iter()
            .map(|(_, info)| {
                let (x, y, w, h) = info.logical_rect();
                let (pw, ph) = if info.transform % 2 == 0 {
                    (info.width, info.height)
                } else {
                    (info.height, info.width)
                };
                DeskOutput {
                    name: info.name.clone(),
                    bounds: Rect::between(
                        (f64::from(x), f64::from(y)),
                        (f64::from(x + w), f64::from(y + h)),
                    ),
                    pixel_size: Cell::new((pw.max(1), ph.max(1))),
                }
            })
            .collect();
        let windows = monitors
            .iter()
            .enumerate()
            .flat_map(|(home, (monitor, _))| {
                visible_windows(monitor, home, Self::extent_of(&outputs), clients)
            })
            .collect();
        Self::laid_out(outputs, windows)
    }

    fn laid_out(outputs: Vec<DeskOutput>, windows: Vec<SnapWindow>) -> Self {
        Self {
            extent: Self::extent_of(&outputs),
            outputs,
            windows,
        }
    }

    fn extent_of(outputs: &[DeskOutput]) -> Rect {
        outputs
            .iter()
            .map(|o| o.bounds)
            .reduce(|a, b| Rect {
                left: a.left.min(b.left),
                top: a.top.min(b.top),
                right: a.right.max(b.right),
                bottom: a.bottom.max(b.bottom),
            })
            .unwrap_or(Rect::between((0.0, 0.0), (1.0, 1.0)))
    }

    /// The output under `point`.
    fn output_at(&self, point: Point) -> Option<usize> {
        self.outputs.iter().position(|o| o.bounds.contains(point))
    }

    /// The frontmost window under `point`: the windows of the output under it first, then
    /// any floating over from a neighbour.
    fn hit(&self, point: Point) -> Option<&SnapWindow> {
        let home = self.output_at(point);
        self.windows
            .iter()
            .filter(|w| Some(w.home) == home)
            .chain(self.windows.iter().filter(|w| Some(w.home) != home))
            .find(|w| w.rect.contains(point))
    }

    /// Each output's place and pixel size, for [`plan_canvas`].
    fn geometry(&self) -> Vec<(Rect, (i32, i32))> {
        self.outputs
            .iter()
            .map(|o| (o.bounds, o.pixel_size.get()))
            .collect()
    }

    /// The pixel size `rect` comes out at.
    fn picked_size(&self, rect: Rect) -> Option<(i32, i32)> {
        if let Some(out) = self.outputs.iter().find(|o| rect.inside(o.bounds)) {
            let [_, _, w, h] = rect.pixel_crop(out.bounds, out.pixel_size.get())?;
            return Some((w, h));
        }
        plan_canvas(rect, &self.geometry()).map(|c| (c.width, c.height))
    }
}

/// Where one output's pixels go on a composed canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
struct CanvasPart {
    /// The output's place in the list given to [`plan_canvas`].
    index: usize,
    /// The canvas pixels it owns: `[x, y, width, height]`. Neighbours share edges exactly.
    dest: [i32; 4],
    /// Canvas pixels per captured pixel, across and down.
    zoom: (f64, f64),
    /// Where the output's top-left captured pixel lands on the canvas.
    origin: (f64, f64),
}

/// A selection that crosses outputs, composed at the sharpest scale it touches.
#[derive(Clone, Debug, PartialEq)]
struct Canvas {
    width: i32,
    height: i32,
    /// Canvas pixels per logical pixel.
    scale: f64,
    parts: Vec<CanvasPart>,
}

/// Lays `rect` (layout px) out on a canvas at the largest scale among the outputs it
/// touches. Each output owns the canvas pixels between its rounded edges, so two outputs
/// meet without a seam or a gap; whatever no output covers stays transparent.
fn plan_canvas(rect: Rect, outputs: &[(Rect, (i32, i32))]) -> Option<Canvas> {
    let touched: Vec<(usize, Rect)> = outputs
        .iter()
        .enumerate()
        .filter_map(|(i, (bounds, _))| rect.within(*bounds).map(|part| (i, part)))
        .collect();
    let scale = touched
        .iter()
        .map(|&(i, _)| {
            let (bounds, (w, _)) = outputs[i];
            f64::from(w) / bounds.width().max(1.0)
        })
        .fold(0.0_f64, f64::max);
    if touched.is_empty() || scale <= 0.0 {
        return None;
    }
    let width = (snap(rect.width() * scale).round() as i32).max(1);
    let height = (snap(rect.height() * scale).round() as i32).max(1);
    let edge =
        |v: f64, from: f64, limit: i32| (snap((v - from) * scale).round() as i32).clamp(0, limit);
    let parts = touched
        .into_iter()
        .filter_map(|(index, part)| {
            let (bounds, (w, h)) = outputs[index];
            let x0 = edge(part.left, rect.left, width);
            let y0 = edge(part.top, rect.top, height);
            let x1 = edge(part.right, rect.left, width);
            let y1 = edge(part.bottom, rect.top, height);
            (x1 > x0 && y1 > y0).then(|| CanvasPart {
                index,
                dest: [x0, y0, x1 - x0, y1 - y0],
                zoom: (
                    scale * bounds.width() / f64::from(w.max(1)),
                    scale * bounds.height() / f64::from(h.max(1)),
                ),
                origin: (
                    (bounds.left - rect.left) * scale,
                    (bounds.top - rect.top) * scale,
                ),
            })
        })
        .collect();
    Some(Canvas {
        width,
        height,
        scale,
        parts,
    })
}

/// Paints `canvas` from each part's frozen pixels (`None` leaves that part transparent),
/// clipped to the window's outline when `rounding` applies to some corner.
fn compose_canvas(
    canvas: &Canvas,
    pixels: &[Option<&Pixels>],
    rounding: Rounding,
    corners: [bool; 4],
) -> Result<cairo::ImageSurface> {
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, canvas.width, canvas.height)
        .context("create the composed canvas")?;
    let cr = cairo::Context::new(&surface).context("draw the composed canvas")?;
    if rounding.px > 0.5 && corners.contains(&true) {
        window_outline(
            &cr,
            f64::from(canvas.width),
            f64::from(canvas.height),
            rounding.px,
            rounding.power,
            corners,
        );
        cr.clip();
    }
    for part in &canvas.parts {
        let Some(px) = pixels.get(part.index).copied().flatten() else {
            continue;
        };
        let [x, y, w, h] = part.dest;
        let (zx, zy) = part.zoom;
        // Only the captured pixels this part reads, one more on each side to filter from.
        let src_left = ((f64::from(x) - part.origin.0) / zx - 1.0).floor().max(0.0) as i32;
        let src_top = ((f64::from(y) - part.origin.1) / zy - 1.0).floor().max(0.0) as i32;
        let src_right =
            (((f64::from(x + w) - part.origin.0) / zx + 1.0).ceil() as i32).min(px.width);
        let src_bottom =
            (((f64::from(y + h) - part.origin.1) / zy + 1.0).ceil() as i32).min(px.height);
        if src_right <= src_left || src_bottom <= src_top {
            continue;
        }
        let sub = px.pixbuf().new_subpixbuf(
            src_left,
            src_top,
            src_right - src_left,
            src_bottom - src_top,
        );
        cr.save()?;
        cr.rectangle(f64::from(x), f64::from(y), f64::from(w), f64::from(h));
        cr.clip();
        cr.translate(
            part.origin.0 + f64::from(src_left) * zx,
            part.origin.1 + f64::from(src_top) * zy,
        );
        cr.scale(zx, zy);
        cr.set_source_pixbuf(&sub, 0.0, 0.0);
        let source = cr.source();
        source.set_extend(cairo::Extend::Pad);
        let exact = (zx - 1.0).abs() < EDGE_SLACK
            && (zy - 1.0).abs() < EDGE_SLACK
            && (part.origin.0 - part.origin.0.round()).abs() < EDGE_SLACK
            && (part.origin.1 - part.origin.1.round()).abs() < EDGE_SLACK;
        source.set_filter(if exact {
            cairo::Filter::Nearest
        } else {
            cairo::Filter::Best
        });
        cr.paint()?;
        cr.restore()?;
    }
    drop(cr);
    surface.flush();
    Ok(surface)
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
        let _ = fs::remove_file(self.0.join("clip.bin"));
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

/// What the selector hands back: the selected rect in layout px, and which of its corners
/// are a window's own.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pick {
    rect: Rect,
    corners: [bool; 4],
    /// The window picked whole, whose own corners the crop keeps.
    window: Option<u64>,
}

impl Pick {
    fn whole(rect: Rect) -> Self {
        Self {
            rect,
            corners: [false; 4],
            window: None,
        }
    }
}

/// The pointer, a drag or a keyboard rect, in layout coordinates, shared by every output's
/// surface.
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

    /// The output a keyboard move or Space starts from: the one under the pointer, else
    /// the one that has the keyboard.
    fn home(&self, desk: &Desk) -> usize {
        self.point.and_then(|p| desk.output_at(p)).unwrap_or(0)
    }

    fn keyboard_move(&mut self, desk: &Desk, dx: f64, dy: f64, resize: bool) {
        let bounds = desk.extent;
        let home = desk
            .outputs
            .get(self.home(desk))
            .map_or(bounds, |o| o.bounds);
        let crop = self.preview(desk).map(|(rect, _)| rect).unwrap_or(Rect {
            left: home.left + home.width() / 3.0,
            top: home.top + home.height() / 3.0,
            right: home.right - home.width() / 3.0,
            bottom: home.bottom - home.height() / 3.0,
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

    fn preview<'a>(&self, desk: &'a Desk) -> Option<(Rect, Option<&'a SnapWindow>)> {
        if let Some(rect) = self.keyboard {
            return Some((rect, None));
        }
        let mut point = self.point?;
        if let Some(drag) = &self.drag {
            if drag.crossed_threshold {
                return Rect::between(drag.start, point)
                    .within(desk.extent)
                    .map(|rect| (rect, None));
            }
            point = drag.start;
        }
        desk.hit(point).map(|window| (window.rect, Some(window)))
    }

    fn pick(&self, desk: &Desk) -> Option<Pick> {
        let (rect, window) = self.preview(desk)?;
        desk.picked_size(rect)?;
        let corners = window.map_or([false; 4], |w| w.rounded_corners(rect));
        Some(Pick {
            rect,
            corners,
            window: window
                .filter(|_| corners.contains(&true))
                .and_then(|w| w.address),
        })
    }

    fn dragging(&self) -> bool {
        self.drag
            .as_ref()
            .is_some_and(|drag| drag.crossed_threshold)
    }
}

/// Draws one output's frozen pixels (`bounds` in layout px, `pixel_size` captured) and the
/// part of the shared selection that falls on it. `cr` is in the output's logical px.
fn draw_selection(
    cr: &cairo::Context,
    background: &cairo::Pattern,
    bounds: Rect,
    pixel_size: (i32, i32),
    desk: &Desk,
    selection: &Selection,
) -> Result<()> {
    cr.save()?;
    cr.scale(
        bounds.width() / f64::from(pixel_size.0),
        bounds.height() / f64::from(pixel_size.1),
    );
    cr.set_source(background)?;
    cr.paint()?;
    cr.restore()?;

    cr.save()?;
    cr.translate(-bounds.left, -bounds.top);
    let preview = selection.preview(desk);
    cr.save()?;
    cr.rectangle(bounds.left, bounds.top, bounds.width(), bounds.height());
    if let Some((rect, _)) = preview {
        cr.rectangle(rect.left, rect.top, rect.width(), rect.height());
    }
    cr.set_fill_rule(cairo::FillRule::EvenOdd);
    cr.clip();
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.42);
    cr.paint()?;
    let dragging = selection.dragging();
    if dragging {
        if let Some((x, y)) = selection.point {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.30);
            cr.set_line_width(1.0);
            cr.set_dash(&[4.0, 5.0], 0.0);
            cr.move_to(x, bounds.top);
            cr.line_to(x, bounds.bottom);
            cr.move_to(bounds.left, y);
            cr.line_to(bounds.right, y);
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
    cr.restore()?;
    Ok(())
}

/// The output whose surface carries the size badge: the one under the selection's top-left
/// corner, else the first it touches.
fn badge_output(desk: &Desk, rect: Rect) -> Option<usize> {
    desk.output_at((rect.left, rect.top)).or_else(|| {
        desk.outputs
            .iter()
            .position(|o| rect.within(o.bounds).is_some())
    })
}

fn badge_text(desk: &Desk, rect: Rect, window: Option<&SnapWindow>) -> Option<String> {
    match window.map(|w| w.title.as_str()) {
        Some(title) => {
            let dimensions = format!("{:.0} × {:.0}", rect.width(), rect.height());
            if title.is_empty() {
                Some(dimensions)
            } else {
                let mut title = title.split_whitespace().collect::<Vec<_>>().join(" ");
                if let Some((end, _)) = title.char_indices().nth(40) {
                    title.truncate(end);
                    title.push('…');
                }
                Some(format!("{title} · {dimensions}"))
            }
        }
        None => {
            let (width, height) = desk.picked_size(rect)?;
            Some(format!("{width} × {height}"))
        }
    }
}

/// One output's layer surface in the picker.
struct SelectorSurface {
    index: usize,
    win: ApplicationWindow,
    area: DrawingArea,
    badges: Fixed,
    badge: Label,
}

impl SelectorSurface {
    fn update(&self, bounds: Rect, badge: Option<(Rect, &str)>, dirty: bool) {
        if dirty {
            self.area.queue_draw();
        }
        let Some((rect, label)) = badge else {
            self.badge.set_visible(false);
            return;
        };
        self.badge.set_text(label);
        self.badge.set_visible(true);
        self.badge.set_size_request(-1, -1);
        let (_, badge_width, _, _) = self.badge.measure(gtk4::Orientation::Horizontal, -1);
        let badge_width = badge_width.min(self.area.width());
        // `Fixed` gives a child its minimum width, which for an ellipsized label is "…".
        self.badge.set_size_request(badge_width, -1);
        let (_, badge_height, _, _) = self.badge.measure(gtk4::Orientation::Vertical, badge_width);
        let width = f64::from(self.area.width());
        let height = f64::from(self.area.height());
        let left = (rect.left - bounds.left) * width / bounds.width();
        let top = (rect.top - bounds.top) * height / bounds.height();
        let x = (left + 8.0).min((width - f64::from(badge_width) - 8.0).max(0.0));
        let above = top - f64::from(badge_height) - 8.0;
        let y = if above >= 8.0 { above } else { top + 8.0 };
        self.badges.move_(
            &self.badge,
            x.max(0.0).round(),
            y.min((height - f64::from(badge_height)).max(0.0)).round(),
        );
    }
}

/// An output as a finished pick reads it: its place, its pixel size, and its pixels unless
/// its capture failed.
#[derive(Clone)]
struct FrozenOutput {
    bounds: Rect,
    pixel_size: (i32, i32),
    pixels: Option<Pixels>,
}

/// What the picker knows of an output's pixels.
#[derive(Clone)]
enum Frozen {
    Pending,
    Ready(Pixels),
    Failed,
}

type Complete = Box<dyn FnOnce(Option<Pick>)>;

/// The freeze picker across every output: one layer surface per output as its pixels
/// arrive, one shared selection, one ending.
struct Picker {
    app: Application,
    desk: Desk,
    monitors: Vec<gdk::Monitor>,
    frozen: RefCell<Vec<Frozen>>,
    selection: RefCell<Selection>,
    surfaces: RefCell<Vec<SelectorSurface>>,
    complete: RefCell<Option<Complete>>,
    closed: Cell<bool>,
    /// The selection rect and drag guides last drawn, so a change repaints only the
    /// surfaces it touches.
    drawn: Cell<(Option<Rect>, Option<Point>)>,
    /// The other outputs, until the pointer's surface first paints. Only then are they
    /// captured, so their reads and surfaces never delay the first pixel.
    others: RefCell<Option<Vec<usize>>>,
}

/// How long the other outputs wait for the pointer's surface to paint before being
/// captured anyway.
const FIRST_PAINT_WAIT: Duration = Duration::from_millis(250);

/// How far a selection's frame and handles reach past its rect, in logical px.
const FRAME_REACH: f64 = 4.0;

/// Whether `bounds` shows any of `rect` (with its frame) or of the guides through `lines`.
fn shows(bounds: Rect, (rect, lines): (Option<Rect>, Option<Point>)) -> bool {
    let rect = rect.is_some_and(|r| {
        Rect {
            left: r.left - FRAME_REACH,
            top: r.top - FRAME_REACH,
            right: r.right + FRAME_REACH,
            bottom: r.bottom + FRAME_REACH,
        }
        .within(bounds)
        .is_some()
    });
    rect || lines.is_some_and(|(x, y)| {
        (bounds.left..=bounds.right).contains(&x) || (bounds.top..=bounds.bottom).contains(&y)
    })
}

/// The longest one output's capture can take: the native budget, then `grim`'s.
const CAPTURE_WAIT: Duration = NATIVE_CAPTURE_BUDGET
    .saturating_add(GRIM_BUDGET)
    .saturating_add(Duration::from_millis(500));
const CAPTURE_POLL: Duration = Duration::from_millis(10);

impl Picker {
    fn new(app: &Application, desk: Desk, monitors: Vec<gdk::Monitor>) -> Rc<Self> {
        let count = desk.outputs.len();
        let pending = vec![Frozen::Pending; count];
        Rc::new(Self {
            app: app.clone(),
            desk,
            monitors,
            frozen: RefCell::new(pending),
            selection: RefCell::new(Selection::default()),
            surfaces: RefCell::new(Vec::new()),
            complete: RefCell::new(None),
            closed: Cell::new(false),
            drawn: Cell::new((None, None)),
            others: RefCell::new(Some((1..count).collect())),
        })
    }

    /// Records output `index`'s capture and, while the picker is open, shows its surface.
    fn arrive(self: &Rc<Self>, index: usize, pixels: Result<Pixels>) -> Result<()> {
        let pixels = match pixels {
            Ok(pixels) => pixels,
            Err(error) => {
                if let Some(slot) = self.frozen.borrow_mut().get_mut(index) {
                    *slot = Frozen::Failed;
                }
                return Err(error);
            }
        };
        if let Some(out) = self.desk.outputs.get(index) {
            out.pixel_size
                .set((pixels.width.max(1), pixels.height.max(1)));
        }
        if let Some(slot) = self.frozen.borrow_mut().get_mut(index) {
            *slot = Frozen::Ready(pixels.clone());
        }
        if self.closed.get() {
            return Ok(());
        }
        self.show_surface(index, &pixels)?;
        if index == 0 {
            let picker = Rc::clone(self);
            glib::timeout_add_local_once(FIRST_PAINT_WAIT, move || picker.capture_others());
        }
        Ok(())
    }

    /// Captures every other output side by side, each surface showing as its pixels
    /// arrive. Runs once.
    fn capture_others(self: &Rc<Self>) {
        let Some(others) = self.others.borrow_mut().take() else {
            return;
        };
        for index in others {
            let name = self.desk.outputs[index].name.clone();
            let pending = gio::spawn_blocking(move || capture_output(&name));
            let picker = Rc::clone(self);
            glib::spawn_future_local(async move {
                let pixels = pending
                    .await
                    .map_err(|_| anyhow!("capture worker stopped"))
                    .and_then(|r| r);
                if let Err(error) = picker.arrive(index, pixels) {
                    eprintln!(
                        "reaper-overlay: couldn't freeze {}: {error:#}",
                        picker.desk.outputs[index].name
                    );
                }
            });
        }
    }

    fn refresh(&self) {
        let selection = self.selection.borrow();
        let preview = selection.preview(&self.desk);
        let badge = preview.and_then(|(rect, window)| {
            let on = badge_output(&self.desk, rect)?;
            Some((on, rect, badge_text(&self.desk, rect, window)?))
        });
        let now = (
            preview.map(|(rect, _)| rect),
            selection.point.filter(|_| selection.dragging()),
        );
        let before = self.drawn.replace(now);
        for surface in self.surfaces.borrow().iter() {
            let bounds = self.desk.outputs[surface.index].bounds;
            let here = badge
                .as_ref()
                .filter(|(on, _, _)| *on == surface.index)
                .map(|(_, rect, label)| (*rect, label.as_str()));
            let dirty = shows(bounds, before) || shows(bounds, now);
            surface.update(bounds, here, dirty);
        }
    }

    /// Hides every surface, hands `pick` on, then destroys the surfaces. `closing` is the
    /// surface whose own close request led here; GTK destroys that one itself.
    fn close(&self, pick: Option<Pick>, closing: Option<usize>) {
        if self.closed.replace(true) {
            return;
        }
        let surfaces = std::mem::take(&mut *self.surfaces.borrow_mut());
        for surface in &surfaces {
            surface.win.set_visible(false);
        }
        if let Some(complete) = self.complete.borrow_mut().take() {
            complete(pick);
        }
        for surface in surfaces {
            if Some(surface.index) != closing {
                surface.win.destroy();
            }
        }
    }

    /// The desk's outputs with whatever pixels each has once every output under `rect` has
    /// answered (each capture is bounded, so this is too).
    async fn frozen_under(&self, rect: Rect) -> Vec<FrozenOutput> {
        let deadline = Instant::now() + CAPTURE_WAIT;
        loop {
            let waiting = self
                .desk
                .outputs
                .iter()
                .zip(self.frozen.borrow().iter())
                .any(|(out, f)| matches!(f, Frozen::Pending) && rect.within(out.bounds).is_some());
            if !waiting || Instant::now() >= deadline {
                break;
            }
            glib::timeout_future(CAPTURE_POLL).await;
        }
        self.desk
            .outputs
            .iter()
            .zip(self.frozen.borrow().iter())
            .map(|(out, frozen)| {
                let pixels = match frozen {
                    Frozen::Ready(pixels) => Some(pixels.clone()),
                    Frozen::Pending | Frozen::Failed => None,
                };
                FrozenOutput {
                    bounds: out.bounds,
                    pixel_size: out.pixel_size.get(),
                    pixels,
                }
            })
            .collect()
    }

    fn show_surface(self: &Rc<Self>, index: usize, pixels: &Pixels) -> Result<()> {
        let out = &self.desk.outputs[index];
        let bounds = out.bounds;
        let pixel_size = (pixels.width, pixels.height);
        let monitor = self
            .monitors
            .get(index)
            .with_context(|| format!("output {} isn't available in GTK", out.name))?;
        let surface = cairo::RecordingSurface::create(cairo::Content::Color, None)?;
        let cr = cairo::Context::new(&surface)?;
        cr.set_source_pixbuf(&pixels.pixbuf(), 0.0, 0.0);
        let background = cr.source();
        background.set_extend(cairo::Extend::Pad);
        let one_to_one = (bounds.width().round() as i32 - pixels.width).abs() <= 1
            && (bounds.height().round() as i32 - pixels.height).abs() <= 1;
        background.set_filter(if one_to_one {
            cairo::Filter::Nearest
        } else {
            cairo::Filter::Best
        });

        let win = ApplicationWindow::builder()
            .application(&self.app)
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
        let keyboard = index == 0;
        win.set_keyboard_mode(if keyboard {
            KeyboardMode::Exclusive
        } else {
            KeyboardMode::None
        });

        let area = DrawingArea::new();
        area.set_focusable(keyboard);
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

        {
            let picker = Rc::clone(self);
            area.set_draw_func(move |_, cr, width, height| {
                if index == 0 && picker.others.borrow().is_some() {
                    let picker = Rc::clone(&picker);
                    glib::idle_add_local_once(move || picker.capture_others());
                }
                cr.scale(
                    f64::from(width) / bounds.width(),
                    f64::from(height) / bounds.height(),
                );
                let _ = draw_selection(
                    cr,
                    &background,
                    bounds,
                    pixel_size,
                    &picker.desk,
                    &picker.selection.borrow(),
                );
            });
        }

        {
            let picker = Rc::clone(self);
            win.connect_close_request(move |_| {
                picker.close(None, Some(index));
                glib::Propagation::Proceed
            });
        }

        let to_layout = {
            let area = area.downgrade();
            move |x: f64, y: f64| {
                let (w, h) = area
                    .upgrade()
                    .map_or((bounds.width(), bounds.height()), |area| {
                        (
                            f64::from(area.width().max(1)),
                            f64::from(area.height().max(1)),
                        )
                    });
                (x * bounds.width() / w, y * bounds.height() / h)
            }
        };
        let to_global = {
            let to_layout = to_layout.clone();
            move |x: f64, y: f64| {
                let (x, y) = to_layout(x, y);
                (bounds.left + x, bounds.top + y)
            }
        };

        let motion = EventControllerMotion::new();
        {
            let picker = Rc::clone(self);
            let to_global = to_global.clone();
            motion.connect_motion(move |_, x, y| {
                if picker.selection.borrow().drag.is_none() {
                    picker.selection.borrow_mut().update(to_global(x, y));
                    picker.refresh();
                }
            });
        }
        {
            let picker = Rc::clone(self);
            motion.connect_leave(move |_| {
                let mut selection = picker.selection.borrow_mut();
                if selection.drag.is_none() && selection.point.is_some_and(|p| bounds.contains(p)) {
                    selection.point = None;
                    drop(selection);
                    picker.refresh();
                }
            });
        }
        area.add_controller(motion);

        let drag = GestureDrag::new();
        drag.set_button(gdk::BUTTON_PRIMARY);
        {
            let picker = Rc::clone(self);
            drag.connect_drag_begin(move |_, x, y| {
                let start = to_global(x, y);
                let mut selection = picker.selection.borrow_mut();
                selection.point = Some(start);
                selection.keyboard = None;
                selection.drag = Some(Drag {
                    start,
                    crossed_threshold: false,
                });
                drop(selection);
                picker.refresh();
            });
        }
        let translate_offset = move |selection: &mut Selection, dx, dy| {
            if let Some((x, y)) = selection.drag.as_ref().map(|drag| drag.start) {
                let (dx, dy) = to_layout(dx, dy);
                selection.update((x + dx, y + dy));
            }
        };
        {
            let picker = Rc::clone(self);
            let translate_offset = translate_offset.clone();
            drag.connect_drag_update(move |_, dx, dy| {
                translate_offset(&mut picker.selection.borrow_mut(), dx, dy);
                picker.refresh();
            });
        }
        {
            let picker = Rc::clone(self);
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
                let mut selection = picker.selection.borrow_mut();
                translate_offset(&mut selection, dx, dy);
                let pick = selection.pick(&picker.desk);
                selection.drag = None;
                drop(selection);
                if pick.is_some() {
                    picker.close(pick, None);
                } else {
                    picker.refresh();
                }
            });
        }
        {
            let picker = Rc::clone(self);
            drag.connect_cancel(move |_, _| {
                picker.selection.borrow_mut().drag = None;
                picker.refresh();
            });
        }
        area.add_controller(drag);

        if keyboard {
            let keys = EventControllerKey::new();
            keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let picker = Rc::clone(self);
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
                    picker
                        .selection
                        .borrow_mut()
                        .keyboard_move(&picker.desk, dx, dy, resize);
                    picker.refresh();
                    return glib::Propagation::Stop;
                }
                let pick = match key {
                    gdk::Key::Return | gdk::Key::KP_Enter => {
                        let pick = picker.selection.borrow().pick(&picker.desk);
                        if pick.is_none() {
                            return glib::Propagation::Stop;
                        }
                        pick
                    }
                    gdk::Key::space => {
                        let home = picker.selection.borrow().home(&picker.desk);
                        picker
                            .desk
                            .outputs
                            .get(home)
                            .map(|out| Pick::whole(out.bounds))
                    }
                    gdk::Key::Escape => None,
                    _ => return glib::Propagation::Proceed,
                };
                picker.close(pick, None);
                glib::Propagation::Stop
            });
            win.add_controller(keys);
            let area = area.downgrade();
            win.connect_map(move |_| {
                if let Some(area) = area.upgrade() {
                    area.grab_focus();
                }
            });
        }
        self.surfaces.borrow_mut().push(SelectorSurface {
            index,
            win: win.clone(),
            area,
            badges,
            badge,
        });
        win.present();
        Ok(())
    }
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
    // Write to an unlinked temp fd instead of a 64 KB pipe so a slow or hung
    // `wl-copy` can never block `write_all` before `wait_within` enforces the budget.
    let mut temp = TempCapture::new()?;
    let tmp_file = temp.0.join("clip.bin");
    {
        let mut f = fs::File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp_file)
            .context("create wl-copy staging file")?;
        f.write_all(bytes).context("stage wl-copy input")?;
    }
    let reader = fs::File::open(&tmp_file).context("open wl-copy staging file")?;
    let mut child = Command::new("wl-copy")
        .args(["--type", mime])
        .stdin(Stdio::from(reader))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("start wl-copy")?;
    let status = wait_within(&mut child, CLIPBOARD_BUDGET);
    let _ = &mut temp;
    if !status?.success() {
        bail!("wl-copy failed");
    }
    Ok(())
}

/// Reads the words in `png` from a private temporary file that is gone when this returns.
fn ocr_png(png: &[u8], lang: &str) -> Result<&'static str> {
    let temp = TempCapture::new()?;
    let path = temp.0.join("frame.png");
    write_new_png(&path, png)?;
    let text = crate::ocr::read_text(&path, lang);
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
    Draft(PathBuf, Option<Arc<quick_annotate::Image>>),
    /// The raw shot is saved and copied; Quick Annotate opens on it.
    Annotate(Source, Option<Arc<quick_annotate::Image>>),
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
    encode_crop(pixbuf, [x, y, width, height], rounding, corners, false).map(|(png, _)| png)
}

fn encode_crop(
    pixbuf: &Pixbuf,
    [x, y, width, height]: [i32; 4],
    rounding: Rounding,
    corners: [bool; 4],
    keep_image: bool,
) -> Result<(Vec<u8>, Option<Arc<quick_annotate::Image>>)> {
    let sub = pixbuf.new_subpixbuf(x, y, width, height);
    if rounding.px <= 0.5 || width <= 2 || height <= 2 || !corners.contains(&true) {
        let image = keep_image
            .then(|| quick_annotate::Image::from_pixbuf(&sub).ok().map(Arc::new))
            .flatten();
        let png = sub
            .save_to_bufferv("png", &[("compression", "1")])
            .context("encode selected PNG")?;
        return Ok((png, image));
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
    let image = keep_image
        .then(|| {
            quick_annotate::Image::from_surface(&surface)
                .ok()
                .map(Arc::new)
        })
        .flatten();
    let mut png = Vec::new();
    surface
        .write_to_png(&mut png)
        .context("encode rounded PNG")?;
    Ok((png, image))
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
    frozen: Vec<FrozenOutput>,
    pick: Pick,
    prefs: ShotPrefs,
) -> Result<ShotResult> {
    let keep_image = mode == Mode::Annotate;
    let (png, image) = render_pick_with_image(
        &frozen,
        pick,
        |scale| window_rounding_logical(pick.window).scaled(scale),
        keep_image,
    )?;
    drop(frozen);
    finish_png(&bridge, mode, &png, prefs, image)
}

/// The picked rect as a PNG. On one output it is that output's pixels, cropped exactly;
/// across outputs it is composed at the sharpest scale it touches ([`plan_canvas`]).
/// `rounding` gives the window's corner at a scale, asked only when a corner is the
/// window's own.
#[cfg(test)]
fn render_pick(
    frozen: &[FrozenOutput],
    pick: Pick,
    rounding: impl Fn(f64) -> Rounding,
) -> Result<Vec<u8>> {
    render_pick_with_image(frozen, pick, rounding, false).map(|(png, _)| png)
}

fn render_pick_with_image(
    frozen: &[FrozenOutput],
    pick: Pick,
    rounding: impl Fn(f64) -> Rounding,
    keep_image: bool,
) -> Result<(Vec<u8>, Option<Arc<quick_annotate::Image>>)> {
    let corner = |scale: f64| {
        if pick.corners.contains(&true) {
            rounding(scale)
        } else {
            Rounding::NONE
        }
    };
    let whole = frozen
        .iter()
        .find(|out| pick.rect.inside(out.bounds))
        .and_then(|out| Some((out.bounds, out.pixels.as_ref()?)));
    if let Some((bounds, pixels)) = whole {
        let crop = pick
            .rect
            .pixel_crop(bounds, (pixels.width, pixels.height))
            .context("The selection is empty")?;
        let scale = f64::from(pixels.width) / bounds.width().max(1.0);
        return encode_crop(
            &pixels.pixbuf(),
            crop,
            corner(scale),
            pick.corners,
            keep_image,
        );
    }
    let geometry: Vec<(Rect, (i32, i32))> = frozen
        .iter()
        .map(|out| {
            let size = out
                .pixels
                .as_ref()
                .map_or(out.pixel_size, |p| (p.width, p.height));
            (out.bounds, size)
        })
        .collect();
    let canvas = plan_canvas(pick.rect, &geometry).context("The selection is off every screen")?;
    let sources: Vec<Option<&Pixels>> = frozen.iter().map(|out| out.pixels.as_ref()).collect();
    if !canvas
        .parts
        .iter()
        .any(|part| sources[part.index].is_some())
    {
        bail!("no output under the selection was captured");
    }
    let surface = compose_canvas(&canvas, &sources, corner(canvas.scale), pick.corners)?;
    let image = keep_image
        .then(|| {
            quick_annotate::Image::from_surface(&surface)
                .ok()
                .map(Arc::new)
        })
        .flatten();
    let mut png = Vec::new();
    surface
        .write_to_png(&mut png)
        .context("encode the composed PNG")?;
    Ok((png, image))
}

/// What one capture request adds to the preferences: the `tesseract -l` languages for this
/// shot, and whether a saved shot's text is read and kept as its `.ocr.json` sidecar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShotOptions {
    pub lang: Option<String>,
    pub ocr_json: bool,
}

impl ShotOptions {
    /// The words an IPC line carries after the capture: `lang=<codes>` and `ocr-json`.
    pub fn words(&self) -> Vec<String> {
        let mut words = Vec::new();
        if let Some(lang) = &self.lang {
            words.push(format!("lang={lang}"));
        }
        if self.ocr_json {
            words.push("ocr-json".to_owned());
        }
        words
    }

    /// Reads one of [`words`](Self::words) into `self`; `None` for anything else, a
    /// language that isn't language codes included.
    pub fn take_word(&mut self, word: &str) -> Option<()> {
        if word == "ocr-json" && !self.ocr_json {
            self.ocr_json = true;
            return Some(());
        }
        let lang = word.strip_prefix("lang=")?;
        if self.lang.is_some() {
            return None;
        }
        self.lang = Some(reaper_core::ocr::parse_language(lang).ok()?);
        Some(())
    }
}

thread_local! {
    static NEXT_OPTIONS: RefCell<ShotOptions> = RefCell::new(ShotOptions::default());
}

/// Hands `options` to the capture about to start on this thread.
pub(crate) fn set_next_options(options: ShotOptions) {
    NEXT_OPTIONS.with(|next| *next.borrow_mut() = options);
}

/// The options [`set_next_options`] left, leaving none for the capture after.
pub(crate) fn take_next_options() -> ShotOptions {
    NEXT_OPTIONS.with(|next| std::mem::take(&mut *next.borrow_mut()))
}

/// The preferences a capture reads, taken on the main thread when it starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShotPrefs {
    /// Annotate saves and copies the raw shot the moment the editor opens.
    pub annotate_keeps_raw: bool,
    /// The `tesseract -l` languages text is read in.
    pub ocr_lang: String,
    /// Read a saved shot's text and keep it beside the picture.
    pub index_text: bool,
}

impl ShotPrefs {
    /// The preferences with this request's [`ShotOptions`] over them.
    pub fn current() -> Self {
        let options = take_next_options();
        let (keeps_raw, lang) = crate::ui().map_or_else(
            || {
                let prefs = crate::pins_tray::Prefs::load();
                (prefs.annotate_keeps_raw, prefs.ocr_lang)
            },
            |ui| {
                let prefs = ui.prefs.borrow();
                (prefs.annotate_keeps_raw, prefs.ocr_lang.clone())
            },
        );
        Self {
            annotate_keeps_raw: keeps_raw,
            ocr_lang: options.lang.unwrap_or_else(|| crate::ocr::language(&lang)),
            index_text: options.ocr_json,
        }
    }
}

/// Reads a saved shot's text into its sidecar in the background when the request asked.
fn index_saved(result: &Result<ShotResult>, prefs: &ShotPrefs) {
    if !prefs.index_text {
        return;
    }
    if let Ok(ShotResult::Screenshot { source, .. }) = result {
        let picture = source
            .picture
            .clone()
            .unwrap_or_else(|| source.path.clone());
        crate::ocr::index_in_background(picture, prefs.ocr_lang.clone());
    }
}

/// Does what `mode` asks with a finished capture.
fn finish_png(
    bridge: &BridgeClient,
    mode: Mode,
    png: &[u8],
    prefs: ShotPrefs,
    preloaded: Option<Arc<quick_annotate::Image>>,
) -> Result<ShotResult> {
    match mode {
        Mode::Quick => {
            store_screenshot(bridge, png, true, Keep { studio: false })?;
            Ok(ShotResult::Copied)
        }
        Mode::Ocr => ocr_png(png, &prefs.ocr_lang).map(ShotResult::Ocr),
        Mode::Annotate if prefs.annotate_keeps_raw => {
            store_screenshot(bridge, png, true, Keep { studio: true })
                .map(|(source, _)| ShotResult::Annotate(source, preloaded))
        }
        Mode::Annotate => {
            let dir = crate::bridge_client::runtime_dir();
            let draft = provenance::write_draft(&dir, &draft_id(), png)
                .context("write the private annotate draft")?;
            Ok(ShotResult::Draft(draft, preloaded))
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
        let max_w = (bounds.width().round() as i32).max(2);
        let max_h = (bounds.height().round() as i32).max(2);
        let scale = (f64::from(pixel_size.0.max(1)) / bounds.width().max(1.0)).max(0.1);
        let x0 = ((f64::from(crop[0]) / scale).round() as i32).clamp(0, max_w - 2);
        let y0 = ((f64::from(crop[1]) / scale).round() as i32).clamp(0, max_h - 2);
        let x1 = ((f64::from(crop[0] + crop[2]) / scale).round() as i32).clamp(x0 + 2, max_w);
        let y1 = ((f64::from(crop[1] + crop[3]) / scale).round() as i32).clamp(y0 + 2, max_h);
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

    fn scroll_point(self) -> (i32, i32) {
        (self.x + (self.w * 52) / 100, self.y + (self.h * 48) / 100)
    }

    fn wheel_steps(self) -> u32 {
        ((self.h / 200).clamp(2, 6)) as u32
    }
}

const SCROLL_HUD_BAND: i32 = 96;
const SCROLL_SETTLE: Duration = Duration::from_millis(120);
const SCROLL_HUD_HIDE_SETTLE: Duration = Duration::from_millis(80);
const SCROLL_AUTO_SETTLE: Duration = Duration::from_millis(420);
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
    let mut child = Command::new("grim")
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
        .stderr(Stdio::piped())
        .spawn()
        .context("start grim for scroll capture")?;
    let mut stderr = child.stderr.take();
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stderr {
            let _ = io::Read::read_to_end(pipe, &mut buf);
        }
        String::from_utf8_lossy(&buf).trim().to_owned()
    });
    let status = wait_within(&mut child, GRIM_BUDGET)?;
    let err_msg = err_reader.join().unwrap_or_default();
    if !status.success() {
        if err_msg.is_empty() {
            bail!("grim failed for {}", region.geometry());
        }
        bail!("grim failed for {}: {err_msg}", region.geometry());
    }
    Ok(())
}

fn desktop_logical_extent() -> (i32, i32, i32, i32) {
    let mons = crate::hypr::monitors();
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    for m in &mons {
        let (x, y, w, h) = m.logical_rect();
        if w > 0 && h > 0 {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x + w);
            max_y = max_y.max(y + h);
        }
    }
    if min_x < max_x && min_y < max_y {
        (min_x, min_y, max_x - min_x, max_y - min_y)
    } else {
        (0, 0, 0, 0)
    }
}

struct ScrollStepCmd {
    region: ScrollRegion,
    down: bool,
    reply: std::sync::mpsc::SyncSender<Result<()>>,
}

/// Persistent background thread holding one `VirtualScroll` pointer for an entire
/// auto-scroll run so the compositor seat never drops `wl_pointer` between steps.
struct ScrollDriver {
    tx: Option<std::sync::mpsc::SyncSender<ScrollStepCmd>>,
}

impl ScrollDriver {
    fn spawn() -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel::<ScrollStepCmd>(1);
        let _ = std::thread::spawn(move || {
            let extent = desktop_logical_extent();
            let mut session = reaper_capture::virtual_scroll::VirtualScroll::open();
            while let Ok(cmd) = rx.recv() {
                let res = (|| -> Result<()> {
                    let (cx, cy) = cmd.region.scroll_point();
                    let moved_hypr = crate::hypr::move_cursor(cx, cy);
                    if session.is_err() {
                        session = reaper_capture::virtual_scroll::VirtualScroll::open();
                    }
                    let vscroll = match session.as_mut() {
                        Ok(vs) => vs,
                        Err(e) => bail!("{e:#}"),
                    };
                    if moved_hypr {
                        let _ = vscroll.nudge();
                    } else {
                        vscroll.move_abs(cx, cy, extent)?;
                    }
                    std::thread::sleep(Duration::from_millis(40));
                    vscroll.scroll_vertical(cmd.down, cmd.region.wheel_steps())
                })();
                let _ = cmd.reply.send(res);
            }
        });
        Self { tx: Some(tx) }
    }

    fn step(&self, region: ScrollRegion, down: bool) -> Result<()> {
        let tx = self
            .tx
            .as_ref()
            .ok_or_else(|| anyhow!("scroll driver closed"))?;
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        tx.send(ScrollStepCmd {
            region,
            down,
            reply: reply_tx,
        })
        .map_err(|_| anyhow!("scroll driver stopped"))?;
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| anyhow!("scroll step timed out"))?
    }
}

impl Drop for ScrollDriver {
    fn drop(&mut self) {
        // Close the command channel without joining on the GTK main thread so a
        // slow Wayland roundtrip can never freeze the scroll HUD.
        self.tx.take();
    }
}

/// Fast pixel check on two captured PNGs to detect when auto-scroll reaches
/// the true top or bottom of a page/thread — tight enough that scrolling sparse
/// dark UIs (e.g. T3 Code) never false-positives as stationary, while ignoring
/// a single blinking caret.
fn scroll_frames_same(prev: &Path, curr: &Path) -> bool {
    let (Ok(a), Ok(b)) = (fs::read(prev), fs::read(curr)) else {
        return false;
    };
    if a == b {
        return true;
    }
    let (Ok(mut sa), Ok(mut sb)) = (
        fs::File::open(prev).and_then(|mut f| {
            cairo::ImageSurface::create_from_png(&mut f).map_err(std::io::Error::other)
        }),
        fs::File::open(curr).and_then(|mut f| {
            cairo::ImageSurface::create_from_png(&mut f).map_err(std::io::Error::other)
        }),
    ) else {
        return false;
    };
    if sa.width() != sb.width() || sa.height() != sb.height() {
        return false;
    }
    let w = sa.width() as usize;
    let h = sa.height() as usize;
    let stride_a = sa.stride() as usize;
    let stride_b = sb.stride() as usize;
    let (Ok(bytes_a), Ok(bytes_b)) = (sa.data(), sb.data()) else {
        return false;
    };
    let x0 = (w * 18) / 100;
    let x1 = (w - x0).max(x0 + 1);
    let y0 = (h * 18) / 100;
    let y1 = (h - y0).max(y0 + 1);
    let xs = ((x1 - x0) / 96).max(1);
    let ys = ((y1 - y0) / 96).max(1);
    let mut sum = 0u64;
    let mut chan_count = 0u64;
    let mut pixels_total = 0u64;
    let mut pixels_changed = 0u64;
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let ia = y * stride_a + x * 4;
            let ib = y * stride_b + x * 4;
            if ia + 2 < bytes_a.len() && ib + 2 < bytes_b.len() {
                let dr = bytes_a[ia].abs_diff(bytes_b[ib]);
                let dg = bytes_a[ia + 1].abs_diff(bytes_b[ib + 1]);
                let db = bytes_a[ia + 2].abs_diff(bytes_b[ib + 2]);
                sum += u64::from(dr) + u64::from(dg) + u64::from(db);
                chan_count += 3;
                pixels_total += 1;
                if dr.max(dg).max(db) > 8 {
                    pixels_changed += 1;
                }
            }
            x += xs;
        }
        y += ys;
    }
    if chan_count == 0 || pixels_total == 0 {
        return false;
    }
    let mean_diff = sum as f64 / chan_count as f64;
    let changed_ratio = pixels_changed as f64 / pixels_total as f64;
    changed_ratio < 0.008 && mean_diff < 0.9
}

async fn capture_scroll_frame(
    win: &ApplicationWindow,
    hide_hud: bool,
    region: ScrollRegion,
    dest: PathBuf,
) -> Result<PathBuf> {
    if hide_hud {
        win.set_visible(false);
        glib::timeout_future(SCROLL_HUD_HIDE_SETTLE).await;
    }
    let out = dest.clone();
    let res = gio::spawn_blocking(move || grim_scroll_frame(region, &out))
        .await
        .map_err(|_| anyhow!("scroll capture worker stopped"))
        .and_then(|r| r);
    if hide_hud {
        win.set_visible(true);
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
    win.add_css_class("reaper-scroll-window");
    crate::current_theme().apply_class(&win);
    win.init_layer_shell();
    win.set_monitor(Some(monitor));
    win.set_layer(Layer::Overlay);
    win.set_namespace(Some("reaper-scroll"));
    win.set_anchor(edge, true);
    win.set_margin(edge, 28);
    win.set_exclusive_zone(-1);
    win.set_keyboard_mode(KeyboardMode::None);

    let bar = GtkBox::new(Orientation::Horizontal, 2);
    bar.add_css_class("pill-body");
    bar.set_valign(Align::Center);

    let live = GtkBox::new(Orientation::Horizontal, 7);
    live.add_css_class("pill-live");
    let live_dot = GtkBox::new(Orientation::Horizontal, 0);
    live_dot.add_css_class("pill-live-dot");
    live_dot.add_css_class("is-paused");
    live_dot.set_valign(Align::Center);
    let status_lbl = Label::new(Some("1 frame"));
    status_lbl.add_css_class("pill-timer");
    live.append(&live_dot);
    live.append(&status_lbl);

    let (auto_down_btn, _) = crate::pill_button(
        crate::icons::Icon::ScrollDown,
        "Auto-scroll down",
        "Scrolls to the bottom automatically and captures each screen",
    );
    let (auto_up_btn, _) = crate::pill_button(
        crate::icons::Icon::ScrollUp,
        "Auto-scroll up",
        "Scrolls to the top automatically (stitched top-to-bottom)",
    );
    let (pause_btn, _) = crate::pill_button(
        crate::icons::Icon::Pause,
        "Pause auto-scroll",
        "Stop scrolling here so you can review or click Done",
    );
    pause_btn.set_visible(false);
    let (capture_btn, _) = crate::pill_button(
        crate::icons::Icon::Screenshot,
        "Capture frame",
        "Manually add the current view (+1 frame)",
    );
    let (cancel_btn, _) = crate::pill_button(
        crate::icons::Icon::Close,
        "Cancel",
        "Discard this scroll capture",
    );
    cancel_btn.add_css_class("pill-fold");

    let done_icon = crate::icons::IconView::new(crate::icons::Icon::Check);
    let done_lbl = Label::new(Some("Done"));
    done_lbl.add_css_class("pill-cta-label");
    let done_btn = crate::cta_button(&crate::theme_cell(), done_icon.widget(), &done_lbl);
    done_btn.update_property(&[gtk4::accessible::Property::Label("Done")]);
    crate::attach_custom_tooltip(
        &done_btn,
        "Stitch & copy",
        "Stitches all captured frames, copies to clipboard, and saves",
    );

    bar.append(&live);
    bar.append(&crate::divider());
    bar.append(&auto_down_btn);
    bar.append(&auto_up_btn);
    bar.append(&pause_btn);
    bar.append(&capture_btn);
    bar.append(&crate::divider());
    bar.append(&done_btn);
    bar.append(&cancel_btn);

    let surface =
        crate::glass::glass_surface(&bar, crate::glass::PILL_HEIGHT / 2.0, &crate::theme_cell());
    win.set_child(Some(&surface));

    let frames: Rc<RefCell<std::collections::VecDeque<PathBuf>>> =
        Rc::new(RefCell::new(std::collections::VecDeque::new()));
    let working = Rc::new(Cell::new(true));
    let auto_running = Rc::new(Cell::new(false));
    let stitching = Rc::new(Cell::new(false));
    let temp_dir = Rc::new(dir);
    let cleanup: Rc<dyn Fn()> = {
        let busy = RefCell::new(Some(crate::BusyGuard::new()));
        let pending = Rc::clone(pending);
        let temp_dir = Rc::clone(&temp_dir);
        let auto_running = Rc::clone(&auto_running);
        Rc::new(move || {
            auto_running.set(false);
            if busy.borrow_mut().take().is_some() {
                let _ = fs::remove_dir_all(temp_dir.as_ref());
                pending.set(false);
            }
        })
    };

    let set_auto_ui: Rc<dyn Fn(bool)> = {
        let live_dot = live_dot.clone();
        let auto_down_btn = auto_down_btn.clone();
        let auto_up_btn = auto_up_btn.clone();
        let pause_btn = pause_btn.clone();
        let capture_btn = capture_btn.clone();
        let done_btn = done_btn.clone();
        let frames = Rc::clone(&frames);
        Rc::new(move |running| {
            if running {
                live_dot.remove_css_class("is-paused");
            } else {
                live_dot.add_css_class("is-paused");
            }
            auto_down_btn.set_visible(!running);
            auto_up_btn.set_visible(!running);
            pause_btn.set_visible(running);
            let under_cap = frames.borrow().len() < SCROLL_MAX_FRAMES;
            auto_down_btn.set_sensitive(!running && under_cap);
            auto_up_btn.set_sensitive(!running && under_cap);
            capture_btn.set_sensitive(!running && under_cap);
            done_btn.set_sensitive(!running);
        })
    };

    {
        let auto_running = Rc::clone(&auto_running);
        let status_lbl = status_lbl.clone();
        let frames = Rc::clone(&frames);
        pause_btn.connect_clicked(move |_| {
            auto_running.set(false);
            let n = frames.borrow().len();
            status_lbl.set_text(&format!("{n} frames · paused"));
        });
    }

    for (btn, down) in [(&auto_down_btn, true), (&auto_up_btn, false)] {
        let frames = Rc::clone(&frames);
        let working = Rc::clone(&working);
        let auto_running = Rc::clone(&auto_running);
        let temp_dir = Rc::clone(&temp_dir);
        let status_lbl = status_lbl.clone();
        let set_auto_ui = Rc::clone(&set_auto_ui);
        let win_w = win.downgrade();
        btn.connect_clicked(move |_| {
            if working.get() || auto_running.get() || frames.borrow().len() >= SCROLL_MAX_FRAMES {
                return;
            }
            auto_running.set(true);
            working.set(true);
            set_auto_ui(true);
            let arrow = if down { "↓" } else { "↑" };
            let frames = Rc::clone(&frames);
            let working = Rc::clone(&working);
            let auto_running = Rc::clone(&auto_running);
            let temp_dir = Rc::clone(&temp_dir);
            let status_lbl = status_lbl.clone();
            let set_auto_ui = Rc::clone(&set_auto_ui);
            let win_w = win_w.clone();
            glib::spawn_future_local(async move {
                let saved_cursor = crate::hypr::cursor_pos();
                let driver = std::sync::Arc::new(ScrollDriver::spawn());
                let mut same_streak = 0u8;
                while auto_running.get() && frames.borrow().len() < SCROLL_MAX_FRAMES {
                    let Some(win) = win_w.upgrade() else {
                        break;
                    };
                    let n = frames.borrow().len();
                    status_lbl.set_text(&format!("{n} · auto {arrow}"));
                    let drv = std::sync::Arc::clone(&driver);
                    let scrolled = gio::spawn_blocking(move || drv.step(region, down))
                        .await
                        .map_err(|_| anyhow!("scroll injector stopped"))
                        .and_then(|r| r);
                    if let Err(err) = scrolled {
                        eprintln!("reaper-overlay: auto-scroll failed: {err:#}");
                        status_lbl.set_text("Scroll manually, then +1");
                        break;
                    }
                    glib::timeout_future(SCROLL_AUTO_SETTLE).await;
                    if !auto_running.get() {
                        break;
                    }
                    let next_idx = frames.borrow().len() + 1;
                    let dest = temp_dir.join(format!("frame-{next_idx:02}.png"));
                    let cap = capture_scroll_frame(&win, hide_hud, region, dest).await;
                    match cap {
                        Ok(path) => {
                            let edge = if down {
                                frames.borrow().back().cloned()
                            } else {
                                frames.borrow().front().cloned()
                            };
                            let same = match edge {
                                Some(prev_path) => {
                                    let curr_path = path.clone();
                                    gio::spawn_blocking(move || {
                                        scroll_frames_same(&prev_path, &curr_path)
                                    })
                                    .await
                                    .unwrap_or(false)
                                }
                                None => false,
                            };
                            if same {
                                let _ = fs::remove_file(&path);
                                same_streak = same_streak.saturating_add(1);
                                if same_streak >= 2 {
                                    let total = frames.borrow().len();
                                    status_lbl.set_text(&format!(
                                        "{total} frames · reached {}",
                                        if down { "bottom" } else { "top" }
                                    ));
                                    break;
                                }
                            } else {
                                same_streak = 0;
                                sfx::play(Sound::Shutter);
                                if down {
                                    frames.borrow_mut().push_back(path);
                                } else {
                                    frames.borrow_mut().push_front(path);
                                }
                                let total = frames.borrow().len();
                                status_lbl.set_text(&format!("{total} · auto {arrow}"));
                            }
                        }
                        Err(err) => {
                            eprintln!("reaper-overlay: scroll frame capture failed: {err:#}");
                            status_lbl.set_text("Capture failed · stopped");
                            break;
                        }
                    }
                }
                drop(driver);
                if let Some(pos) = saved_cursor {
                    let _ = gio::spawn_blocking(move || {
                        crate::hypr::move_cursor(pos.x.round() as i32, pos.y.round() as i32)
                    })
                    .await;
                }
                auto_running.set(false);
                working.set(false);
                set_auto_ui(false);
            });
        });
    }

    {
        let frames = Rc::clone(&frames);
        let working = Rc::clone(&working);
        let temp_dir = Rc::clone(&temp_dir);
        let status_lbl = status_lbl.clone();
        let set_auto_ui = Rc::clone(&set_auto_ui);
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
            let set_auto_ui = Rc::clone(&set_auto_ui);
            glib::spawn_future_local(async move {
                let res = capture_scroll_frame(&win, hide_hud, region, dest).await;
                working.set(false);
                match res {
                    Ok(path) => {
                        sfx::play(Sound::Shutter);
                        frames.borrow_mut().push_back(path);
                        let n = frames.borrow().len();
                        status_lbl.set_text(&format!("{n} frames"));
                    }
                    Err(_) => {
                        status_lbl.set_text("Capture failed · try again");
                    }
                }
                set_auto_ui(false);
            });
        });
    }

    {
        let app = app.clone();
        let client = Rc::clone(client);
        let frames = Rc::clone(&frames);
        let working = Rc::clone(&working);
        let auto_running = Rc::clone(&auto_running);
        let stitching = Rc::clone(&stitching);
        let status_lbl = status_lbl.clone();
        let set_auto_ui = Rc::clone(&set_auto_ui);
        let cancel_btn_c = cancel_btn.clone();
        let done_btn_c = done_btn.clone();
        let capture_btn_c = capture_btn.clone();
        let temp_dir = Rc::clone(&temp_dir);
        let cleanup = Rc::clone(&cleanup);
        let win_w = win.downgrade();
        done_btn.connect_clicked(move |_| {
            if working.get() || auto_running.get() {
                return;
            }
            working.set(true);
            stitching.set(true);
            capture_btn_c.set_sensitive(false);
            done_btn_c.set_sensitive(false);
            cancel_btn_c.set_sensitive(false);
            status_lbl.set_text("Stitching…");
            let list: Vec<PathBuf> = frames.borrow().iter().cloned().collect();
            let stitched_tmp = temp_dir.join("stitched.png");
            let mut bridge = client.borrow().clone();
            let app = app.clone();
            let client = Rc::clone(&client);
            let cleanup = Rc::clone(&cleanup);
            let win_w = win_w.clone();
            let working_done = Rc::clone(&working);
            let stitching_done = Rc::clone(&stitching);
            let set_auto_ui = Rc::clone(&set_auto_ui);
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
                    reaper_core::scroll::stitch_png_files(&list, &stitched_tmp)
                        .map_err(|e| anyhow!(e))?;
                    let bytes = fs::read(&stitched_tmp).context("read stitched scroll PNG")?;
                    store_screenshot(&bridge, &bytes, true, Keep { studio: true }).map(
                        |(source, status)| ShotResult::Screenshot {
                            source,
                            status: if status == "Copied to clipboard" {
                                "Scroll capture stitched & copied"
                            } else {
                                "Scroll capture stitched"
                            },
                        },
                    )
                })
                .await
                .map_err(|_| anyhow!("stitch worker stopped"))
                .and_then(|r| r);
                stitching_done.set(false);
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
                        cancel_btn_done.set_sensitive(true);
                        set_auto_ui(false);
                        status_done.set_text(&format!("Stitch failed: {err}"));
                    }
                }
            });
        });
    }

    {
        let win_w = win.downgrade();
        let stitching = Rc::clone(&stitching);
        let auto_running = Rc::clone(&auto_running);
        cancel_btn.connect_clicked(move |_| {
            if stitching.get() {
                return;
            }
            auto_running.set(false);
            if let Some(w) = win_w.upgrade() {
                w.close();
            }
        });
    }

    {
        let cleanup = Rc::clone(&cleanup);
        let stitching = Rc::clone(&stitching);
        win.connect_close_request(move |_| {
            if stitching.get() {
                return glib::Propagation::Stop;
            }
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
                frames.borrow_mut().push_back(first);
                working.set(false);
                set_auto_ui(false);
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

/// Hyprland's monitors with their workspaces and layout, the one under the pointer first.
fn desk_monitors() -> Result<Vec<(Monitor, crate::hypr::MonitorInfo)>> {
    let bytes = crate::hypr::json_bytes("monitors").context("hyprctl monitors failed")?;
    let monitors: Vec<Monitor> =
        serde_json::from_slice(&bytes).context("parse hyprctl monitors")?;
    let layout: Vec<crate::hypr::MonitorInfo> =
        serde_json::from_slice(&bytes).context("parse hyprctl monitors")?;
    let pointer = crate::pointer_hypr_monitor(&layout)
        .context("Hyprland has no capture monitor")?
        .name
        .clone();
    let mut pairs: Vec<_> = monitors
        .into_iter()
        .filter_map(|monitor| {
            if monitor.mirrors() {
                return None;
            }
            let info = layout
                .iter()
                .find(|info| info.name == monitor.name)?
                .clone();
            let (_, _, w, h) = info.logical_rect();
            (w > 0 && h > 0).then_some((monitor, info))
        })
        .collect();
    let at = pairs
        .iter()
        .position(|(monitor, _)| monitor.name == pointer)
        .context("The capture monitor was disconnected")?;
    let first = pairs.remove(at);
    pairs.insert(0, first);
    Ok(pairs)
}

/// Freezes every output and opens the picker over them. The pointer's output is captured
/// and shown first, exactly as a single monitor always was; once it has painted, the
/// others are captured side by side and each maps as its pixels arrive.
async fn freeze_desk(app: &Application) -> Result<Rc<Picker>> {
    let pairs = gio::spawn_blocking(desk_monitors)
        .await
        .map_err(|_| anyhow!("monitor query worker stopped"))??;
    let pointer = pairs
        .first()
        .map(|(m, _)| m.name.clone())
        .unwrap_or_default();
    let pairs: Vec<_> = pairs
        .into_iter()
        .filter_map(|(monitor, info)| {
            let Some(gdk) = crate::monitor_named(&monitor.name) else {
                eprintln!(
                    "reaper-overlay: output {} isn't available in GTK; not freezing it",
                    monitor.name
                );
                return None;
            };
            Some(((monitor, info), gdk))
        })
        .collect();
    if pairs.first().is_none_or(|((m, _), _)| m.name != pointer) {
        bail!("capture output {pointer} isn't available in GTK");
    }
    let name = pointer.clone();
    let first = gio::spawn_blocking(move || capture_output(&name));
    let clients = gio::spawn_blocking(|| hypr_json::<Vec<Client>>("clients"));
    let first = first
        .await
        .map_err(|_| anyhow!("capture worker stopped"))??;
    let clients = clients
        .await
        .map_err(|_| anyhow!("client query worker stopped"))??;
    let (monitors, gdk_monitors): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
    let picker = Picker::new(app, Desk::new(&monitors, &clients), gdk_monitors);
    picker.arrive(0, Ok(first))?;
    Ok(picker)
}

pub fn open(
    app: &Application,
    client: &Rc<RefCell<BridgeClient>>,
    pending: &Rc<Cell<bool>>,
    mode: Mode,
) {
    let prefs = ShotPrefs::current();
    if !pending.get()
        && app
            .windows()
            .iter()
            .any(|w| w.has_css_class("reaper-freeze-window"))
    {
        show_shot_status(app, "Finish picking the region to record first");
        return;
    }
    if pending.replace(true) {
        if let Some(scroll_win) = app
            .windows()
            .into_iter()
            .find(|w| w.has_css_class("reaper-scroll-window"))
        {
            scroll_win.present();
            show_shot_status(app, "A scroll capture is already open");
        }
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
            let picker = freeze_desk(&app).await?;
            let shot_app = app.clone();
            let done = Rc::clone(&pending);
            let held = Rc::clone(&picker);
            *picker.complete.borrow_mut() = Some(Box::new(move |selection: Option<Pick>| {
                let Some(pick) = selection else {
                    done.set(false);
                    return;
                };
                if mode != Mode::Ocr {
                    sfx::play(Sound::Shutter);
                }
                if mode == Mode::Scroll {
                    if let Some(target) = scroll_target(&held, pick) {
                        open_scroll_hud(
                            &shot_app,
                            &client,
                            &done,
                            &target.monitor,
                            target.region,
                            target.monitor_rect,
                        );
                    } else {
                        done.set(false);
                        show_shot_status(&shot_app, "Couldn't start scroll capture on that region");
                    }
                    return;
                }
                let bridge = client.borrow().clone();
                let prefs = prefs.clone();
                glib::spawn_future_local(async move {
                    let busy = crate::BusyGuard::new();
                    let frozen = held.frozen_under(pick.rect).await;
                    drop(held);
                    let worker_prefs = prefs.clone();
                    let result = gio::spawn_blocking(move || {
                        finish_capture(bridge, mode, frozen, pick, worker_prefs)
                    })
                    .await
                    .map_err(|_| anyhow!("screenshot worker stopped"))
                    .and_then(|result| result);
                    drop(busy);
                    done.set(false);
                    index_saved(&result, &prefs);
                    deliver(&shot_app, &client, mode, result);
                });
            }));
            Ok(())
        }
        .await;
        if let Err(error) = result {
            pending.set(false);
            report_error(&app, mode, &error);
        }
    });
}

/// The region to record for a selection `rect` (layout px), in the layout px `slurp`
/// prints: each edge moved out to a whole logical pixel, so nothing that was inside the
/// frame on screen is left out, and kept on the output it was picked on, so a selection
/// against a monitor's edge never takes a column of its neighbour. `None` when it is less
/// than 2 px either way.
fn record_region(desk: &Desk, rect: Rect) -> Option<RegionRect> {
    let bounds = desk
        .outputs
        .iter()
        .map(|o| o.bounds)
        .find(|b| rect.inside(*b))
        .unwrap_or(desk.extent);
    let rect = rect.within(bounds)?;
    let left = snap(rect.left).floor().max(snap(bounds.left).ceil());
    let top = snap(rect.top).floor().max(snap(bounds.top).ceil());
    let right = snap(rect.right).ceil().min(snap(bounds.right).floor());
    let bottom = snap(rect.bottom).ceil().min(snap(bounds.bottom).floor());
    let width = (right - left) as i32;
    let height = (bottom - top) as i32;
    (width >= 2 && height >= 2).then_some(RegionRect {
        x: left as i32,
        y: top as i32,
        width,
        height,
    })
}

/// Freezes every output and lets the person pick the region to record exactly as a region
/// screenshot is picked: the same frozen frame, frame, size badge, window snapping, arrow
/// keys, `Enter` to take it, `Space` for the whole monitor and `Esc` to cancel. `done` gets
/// the region once the picker is off screen, `None` when they cancel, or why the picker
/// couldn't open (the caller falls back to `slurp`).
pub(crate) fn pick_record_region(
    app: &Application,
    done: impl FnOnce(Result<Option<RegionRect>>) + 'static,
) {
    if app
        .windows()
        .iter()
        .any(|w| w.has_css_class("reaper-freeze-window") || w.has_css_class("reaper-scroll-window"))
    {
        done(Err(anyhow!("A selection is already open")));
        return;
    }
    let app = app.clone();
    glib::spawn_future_local(async move {
        let picker = async {
            if !gtk4_layer_shell::is_supported() {
                bail!("layer shell isn't available");
            }
            freeze_desk(&app).await
        }
        .await;
        let picker = match picker {
            Ok(picker) => picker,
            Err(error) => {
                done(Err(error));
                return;
            }
        };
        let weak = Rc::downgrade(&picker);
        *picker.complete.borrow_mut() = Some(Box::new(move |selection: Option<Pick>| {
            let region = selection
                .zip(weak.upgrade())
                .and_then(|(pick, picker)| record_region(&picker.desk, pick.rect));
            done(Ok(region));
        }));
    });
}

/// Where a scroll capture runs: the output for the HUD, the region in layout px for `grim`,
/// and that output's layout rect.
struct ScrollTarget {
    monitor: gdk::Monitor,
    region: ScrollRegion,
    monitor_rect: (i32, i32, i32, i32),
}

/// The scroll capture of `pick`, its HUD on the output holding it (or its centre).
fn scroll_target(picker: &Picker, pick: Pick) -> Option<ScrollTarget> {
    let desk = &picker.desk;
    let centre = (
        (pick.rect.left + pick.rect.right) / 2.0,
        (pick.rect.top + pick.rect.bottom) / 2.0,
    );
    let home = desk
        .outputs
        .iter()
        .position(|o| pick.rect.inside(o.bounds))
        .or_else(|| desk.output_at(centre))
        .unwrap_or(0);
    let out = desk.outputs.get(home)?;
    let monitor = picker.monitors.get(home)?.clone();
    let origin = (out.bounds.left as i32, out.bounds.top as i32);
    let local = Rect::between((0.0, 0.0), (out.bounds.width(), out.bounds.height()));
    let monitor_rect = (
        origin.0,
        origin.1,
        out.bounds.width().round() as i32,
        out.bounds.height().round() as i32,
    );
    let region = if pick.rect.inside(out.bounds) {
        let crop = pick.rect.pixel_crop(out.bounds, out.pixel_size.get())?;
        ScrollRegion::for_pick(origin, local, out.pixel_size.get(), crop)
    } else {
        let canvas = plan_canvas(pick.rect, &desk.geometry())?;
        ScrollRegion {
            x: pick.rect.left.round() as i32,
            y: pick.rect.top.round() as i32,
            w: (pick.rect.width().round() as i32).max(2),
            h: (pick.rect.height().round() as i32).max(2),
            scale: canvas.scale,
        }
    };
    Some(ScrollTarget {
        monitor,
        region,
        monitor_rect,
    })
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
        Ok(ShotResult::Draft(path, preloaded)) => {
            quick_annotate::open_with_preloaded(app, client, Source::draft(path), preloaded)
        }
        Ok(ShotResult::Annotate(source, preloaded)) => {
            crate::notify_captures_changed();
            quick_annotate::open_with_preloaded(app, client, source, preloaded);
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
    let prefs = ShotPrefs::current();
    if pending.replace(true) {
        if let Some(scroll_win) = app
            .windows()
            .into_iter()
            .find(|w| w.has_css_class("reaper-scroll-window"))
        {
            scroll_win.present();
            show_shot_status(app, "A scroll capture is already open");
        }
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
        index_saved(&result, &prefs);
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
        home: 0,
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
    let prefs = ShotPrefs::current();
    if pending.replace(true) {
        if let Some(scroll_win) = app
            .windows()
            .into_iter()
            .find(|w| w.has_css_class("reaper-scroll-window"))
        {
            scroll_win.present();
            show_shot_status(app, "A scroll capture is already open");
        }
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
        index_saved(&result, &prefs);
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

    fn snap_window(a: Point, b: Point, title: &str, home: usize) -> SnapWindow {
        SnapWindow {
            rect: Rect::between(a, b),
            full: Rect::between(a, b),
            fullscreen: false,
            title: title.into(),
            address: None,
            home,
        }
    }

    fn output(bounds: Rect, pixel_size: (i32, i32)) -> DeskOutput {
        DeskOutput {
            name: String::new(),
            bounds,
            pixel_size: Cell::new(pixel_size),
        }
    }

    /// kuwai's sandbox `dual`: 1920×1200 at 1.25 (1536×960 logical) with 2560×1440 at 1
    /// to its right.
    fn dual(windows: Vec<SnapWindow>) -> Desk {
        Desk::laid_out(
            vec![
                output(full(1536.0, 960.0), (1920, 1200)),
                output(Rect::between((1536.0, 0.0), (4096.0, 1440.0)), (2560, 1440)),
            ],
            windows,
        )
    }

    #[test]
    fn a_recording_region_is_the_frame_on_screen_in_whole_layout_pixels() {
        let desk = dual(Vec::new());
        let region = |l, t, r, b| record_region(&desk, Rect::between((l, t), (r, b)));
        assert_eq!(
            region(100.0, 50.0, 740.0, 410.0),
            Some(RegionRect {
                x: 100,
                y: 50,
                width: 640,
                height: 360
            }),
            "whole pixels stay as they are"
        );
        assert_eq!(
            region(100.4, 50.8, 739.2, 409.6),
            Some(RegionRect {
                x: 100,
                y: 50,
                width: 640,
                height: 360
            }),
            "fractional edges (1.25 scale) grow out to whole pixels"
        );
        assert_eq!(
            region(
                99.999_999_999_9,
                50.000_000_000_1,
                740.000_000_000_1,
                409.999_999_999_9
            ),
            Some(RegionRect {
                x: 100,
                y: 50,
                width: 640,
                height: 360
            }),
            "float noise from the scale round trip never adds a pixel"
        );
        assert_eq!(region(10.0, 10.0, 10.8, 40.0), None, "under 2 px wide");
    }

    #[test]
    fn a_recording_region_never_bleeds_onto_the_neighbouring_monitor() {
        let desk = dual(Vec::new());
        let edge = record_region(&desk, Rect::between((1200.3, 10.0), (1536.0, 300.0)));
        assert_eq!(
            edge,
            Some(RegionRect {
                x: 1200,
                y: 10,
                width: 336,
                height: 290
            }),
            "ends at the left monitor's edge"
        );
        let whole_right = record_region(&desk, Rect::between((1536.0, 0.0), (4096.0, 1440.0)));
        assert_eq!(
            whole_right,
            Some(RegionRect {
                x: 1536,
                y: 0,
                width: 2560,
                height: 1440
            }),
            "Space on the right monitor records exactly that monitor"
        );
        let across = record_region(&desk, Rect::between((1400.5, 100.0), (1700.2, 500.0)));
        assert_eq!(
            across,
            Some(RegionRect {
                x: 1400,
                y: 100,
                width: 301,
                height: 400
            }),
            "a selection across both keeps both parts"
        );
    }

    #[test]
    fn a_recording_region_on_a_monitor_left_of_and_above_the_origin() {
        let desk = Desk::laid_out(
            vec![
                output(Rect::between((-1280.0, -720.0), (0.0, 0.0)), (2560, 1440)),
                output(full(1920.0, 1080.0), (1920, 1080)),
            ],
            Vec::new(),
        );
        assert_eq!(
            record_region(&desk, Rect::between((-640.6, -360.2), (-0.4, -0.1))),
            Some(RegionRect {
                x: -641,
                y: -361,
                width: 641,
                height: 361
            })
        );
        assert_eq!(
            record_region(&desk, Rect::between((-5000.0, -5000.0), (-4000.0, -4000.0))),
            None,
            "off every monitor"
        );
    }

    #[test]
    fn shot_options_ride_the_ipc_line_and_refuse_anything_else() {
        let options = ShotOptions {
            lang: Some("eng+deu".into()),
            ocr_json: true,
        };
        assert_eq!(options.words(), ["lang=eng+deu", "ocr-json"]);
        let mut read = ShotOptions::default();
        for word in options.words() {
            assert_eq!(read.take_word(&word), Some(()));
        }
        assert_eq!(read, options);
        let mut fresh = ShotOptions::default();
        for bad in ["lang=eng;id", "lang=", "lang=../x", "ocr_json", "json", ""] {
            assert_eq!(fresh.take_word(bad), None, "{bad:?}");
        }
        assert_eq!(read.take_word("lang=fra"), None, "one language per request");
        assert_eq!(read.take_word("ocr-json"), None, "no repeats");
        set_next_options(options.clone());
        assert_eq!(take_next_options(), options);
        assert_eq!(take_next_options(), ShotOptions::default(), "taken once");
    }

    #[test]
    fn hit_testing_uses_frontmost_visible_window_and_half_open_edges() {
        let desk = Desk::laid_out(
            vec![output(full(400.0, 400.0), (400, 400))],
            vec![
                snap_window((30.0, 30.0), (150.0, 100.0), "front", 0),
                snap_window((10.0, 10.0), (200.0, 200.0), "back", 0),
            ],
        );
        let hit = |point| desk.hit(point).map(|w| w.title.as_str());
        assert_eq!(hit((30.0, 30.0)), Some("front"));
        assert_eq!(hit((150.0, 100.0)), Some("back"));
        assert_eq!(hit((200.0, 100.0)), None);
    }

    #[test]
    fn every_monitor_snaps_its_own_windows_before_a_neighbours_overhang() {
        let desk = dual(vec![
            snap_window((1200.0, 100.0), (1800.0, 500.0), "floating over", 0),
            snap_window((1536.0, 0.0), (2800.0, 1440.0), "tiled on the right", 1),
        ]);
        let hit = |point| desk.hit(point).map(|w| w.title.as_str());
        assert_eq!(hit((1300.0, 200.0)), Some("floating over"));
        assert_eq!(
            hit((1700.0, 200.0)),
            Some("tiled on the right"),
            "the right monitor's own window comes first on the right monitor"
        );
        assert_eq!(hit((3000.0, 1000.0)), None);
        assert_eq!(desk.output_at((1535.9, 10.0)), Some(0));
        assert_eq!(desk.output_at((1536.0, 10.0)), Some(1));
        assert_eq!(
            desk.output_at((100.0, 1000.0)),
            None,
            "below the short monitor"
        );
        assert_eq!(desk.extent, full(4096.0, 1440.0));
    }

    #[test]
    fn a_drag_crosses_monitors_in_layout_coordinates() -> Result<()> {
        let desk = dual(Vec::new());
        let mut selection = Selection {
            point: Some((1000.0, 500.0)),
            drag: Some(Drag {
                start: (1000.0, 500.0),
                crossed_threshold: false,
            }),
            keyboard: None,
        };
        selection.update((2000.0, 900.0));
        let pick = selection.pick(&desk).context("a cross-monitor pick")?;
        assert_eq!(pick.rect, Rect::between((1000.0, 500.0), (2000.0, 900.0)));
        assert_eq!(
            desk.picked_size(pick.rect),
            Some((1250, 500)),
            "composed at the sharper monitor's 1.25"
        );

        selection.update((5000.0, -40.0));
        let (rect, _) = selection.preview(&desk).context("clipped to the desk")?;
        assert_eq!(rect, Rect::between((1000.0, 0.0), (4096.0, 500.0)));

        let on_right = Rect::between((2000.0, 100.0), (2560.0, 450.0));
        assert_eq!(desk.picked_size(on_right), Some((560, 350)));
        let on_left = Rect::between((100.0, 100.0), (660.0, 450.0));
        assert_eq!(
            desk.picked_size(on_left),
            Some((700, 438)),
            "560×350 logical at 1.25, as a single-monitor pick always was"
        );
        Ok(())
    }

    #[test]
    fn a_selection_repaints_only_the_monitors_it_shows_on() {
        let desk = dual(Vec::new());
        let (left, right) = (desk.outputs[0].bounds, desk.outputs[1].bounds);
        let on_left = (Some(Rect::between((10.0, 10.0), (300.0, 300.0))), None);
        assert!(shows(left, on_left));
        assert!(!shows(right, on_left));
        let at_seam = (Some(Rect::between((10.0, 10.0), (1536.0, 300.0))), None);
        assert!(
            shows(right, at_seam),
            "its frame and handles reach over the seam"
        );
        let guides = (None, Some((100.0, 500.0)));
        assert!(
            shows(right, guides),
            "the drag's level guide runs across both"
        );
        assert!(!shows(left, (None, Some((2000.0, 1200.0)))));
        assert!(!shows(left, (None, None)));
    }

    #[test]
    fn a_layout_offset_never_moves_a_pixel_crop() {
        let local = full(1536.0, 960.0);
        let placed = Rect::between((1920.0, 0.0), (3456.0, 960.0));
        for x in [0.0, 0.8, 0.4, 101.6, 733.2, 1535.2] {
            for y in [0.0, 0.8, 37.6, 959.2] {
                let a = Rect::between((x, y), (x + 0.8, y + 0.8));
                let b = Rect::between((x + 1920.0, y), (x + 1920.8, y + 0.8));
                assert_eq!(
                    a.pixel_crop(local, (1920, 1200)),
                    b.pixel_crop(placed, (1920, 1200)),
                    "at {x},{y}"
                );
            }
        }
    }

    #[test]
    fn keyboard_moves_start_on_the_pointers_monitor_and_roam_the_desk() -> Result<()> {
        let desk = dual(Vec::new());
        let mut selection = Selection {
            point: Some((3000.0, 700.0)),
            ..Selection::default()
        };
        selection.keyboard_move(&desk, 12.0, 0.0, false);
        let rect = selection.keyboard.context("a keyboard rect")?;
        let third = |a: f64, b: f64| a + (b - a) / 3.0;
        assert!((rect.left - (third(1536.0, 4096.0) + 12.0)).abs() < 1e-9);
        assert!((rect.top - 480.0).abs() < 1e-9);
        for _ in 0..400 {
            selection.keyboard_move(&desk, -12.0, 0.0, false);
        }
        let rect = selection.keyboard.context("a keyboard rect")?;
        assert_eq!(rect.left, 0.0, "the arrows carry it onto the other monitor");
        assert_eq!(selection.home(&desk), 1);
        selection.point = None;
        assert_eq!(
            selection.home(&desk),
            0,
            "Space falls back to the keyboard's monitor"
        );
        Ok(())
    }

    fn frozen_output(bounds: Rect, pixel_size: (i32, i32), pixels: Option<Pixels>) -> FrozenOutput {
        FrozenOutput {
            bounds,
            pixel_size,
            pixels,
        }
    }

    fn solid(width: u32, height: u32, rgb: [u8; 3]) -> Result<Pixels> {
        let px = [rgb[0], rgb[1], rgb[2], 255];
        Pixels::from_rgba(width, height, px.repeat((width * height) as usize))
    }

    fn rgba_at(surface: &mut cairo::ImageSurface, x: i32, y: i32) -> Result<[u8; 4]> {
        let stride = surface.stride() as usize;
        let data = surface.data()?;
        let at = y as usize * stride + x as usize * 4;
        let (b, g, r, a) = (data[at], data[at + 1], data[at + 2], data[at + 3]);
        Ok([r, g, b, a])
    }

    #[test]
    fn a_cross_monitor_rect_is_laid_out_at_the_sharpest_scale() -> Result<()> {
        let desk = dual(Vec::new());
        let canvas = plan_canvas(
            Rect::between((1000.0, 500.0), (2000.0, 900.0)),
            &desk.geometry(),
        )
        .context("a canvas")?;
        assert_eq!(
            (canvas.width, canvas.height, canvas.scale),
            (1250, 500, 1.25)
        );
        assert_eq!(
            canvas.parts,
            vec![
                CanvasPart {
                    index: 0,
                    dest: [0, 0, 670, 500],
                    zoom: (1.0, 1.0),
                    origin: (-1250.0, -625.0),
                },
                CanvasPart {
                    index: 1,
                    dest: [670, 0, 580, 500],
                    zoom: (1.25, 1.25),
                    origin: (670.0, -625.0),
                },
            ],
            "the parts meet at one canvas column"
        );
        assert!(plan_canvas(
            Rect::between((10.0, 1000.0), (20.0, 1010.0)),
            &desk.geometry()
        )
        .is_none_or(|c| c.parts.is_empty()));
        Ok(())
    }

    #[test]
    fn mixed_scales_compose_without_a_seam_or_a_black_gap() -> Result<()> {
        let left = solid(1920, 1200, [200, 30, 30])?;
        let right = solid(2560, 1440, [30, 30, 200])?;
        let desk = dual(Vec::new());
        let rect = Rect::between((1000.3, 800.0), (2000.7, 1200.0));
        let canvas = plan_canvas(rect, &desk.geometry()).context("a canvas")?;
        let mut surface = compose_canvas(
            &canvas,
            &[Some(&left), Some(&right)],
            Rounding::NONE,
            [false; 4],
        )?;
        let seam = canvas.parts[1].dest[0];
        for y in [0, 50, 199] {
            for x in 0..canvas.width {
                let want = if x < seam {
                    [200, 30, 30, 255]
                } else {
                    [30, 30, 200, 255]
                };
                assert_eq!(rgba_at(&mut surface, x, y)?, want, "pixel {x},{y}");
            }
        }
        assert_eq!(
            canvas.parts[0].dest[3], 200,
            "the short monitor ends at 960"
        );
        assert_eq!(
            rgba_at(&mut surface, 10, canvas.height - 1)?[3],
            0,
            "below the short monitor stays transparent, never black"
        );
        assert_eq!(
            rgba_at(&mut surface, seam, canvas.height - 1)?,
            [30, 30, 200, 255]
        );
        Ok(())
    }

    #[test]
    fn a_pick_on_one_monitor_stays_a_pixel_exact_crop() -> Result<()> {
        let mut rgba = Vec::with_capacity(1920 * 1200 * 4);
        for y in 0..1200u32 {
            for x in 0..1920u32 {
                rgba.extend_from_slice(&[(x % 251) as u8, (y % 241) as u8, 7, 255]);
            }
        }
        let left = Pixels::from_rgba(1920, 1200, rgba)?;
        let right = solid(2560, 1440, [30, 30, 200])?;
        let frozen = vec![
            frozen_output(full(1536.0, 960.0), (1920, 1200), Some(left)),
            frozen_output(
                Rect::between((1536.0, 0.0), (4096.0, 1440.0)),
                (2560, 1440),
                Some(right),
            ),
        ];
        let pick = Pick::whole(Rect::between((100.0, 100.0), (660.0, 450.0)));
        let png = render_pick(&frozen, pick, |_| Rounding::NONE)?;
        assert_eq!(png_size(&png), Some((700, 438)));
        let mut surface = cairo::ImageSurface::create_from_png(&mut std::io::Cursor::new(png))?;
        assert_eq!(rgba_at(&mut surface, 0, 0)?, [125, 125, 7, 255]);
        assert_eq!(
            rgba_at(&mut surface, 699, 437)?,
            [(824 % 251) as u8, (562 % 241) as u8, 7, 255]
        );

        let across = Pick::whole(Rect::between((1000.0, 500.0), (2000.0, 900.0)));
        let png = render_pick(&frozen, across, |_| Rounding::NONE)?;
        assert_eq!(png_size(&png), Some((1250, 500)));

        let lost = vec![
            frozen[0].clone(),
            FrozenOutput {
                pixels: None,
                ..frozen[1].clone()
            },
        ];
        let png = render_pick(&lost, across, |_| Rounding::NONE)?;
        let mut surface = cairo::ImageSurface::create_from_png(&mut std::io::Cursor::new(png))?;
        assert_eq!(
            rgba_at(&mut surface, 1000, 10)?[3],
            0,
            "a monitor whose capture failed leaves its part transparent"
        );
        assert!(render_pick(
            &lost,
            Pick::whole(Rect::between((2000.0, 0.0), (2100.0, 50.0))),
            |_| Rounding::NONE
        )
        .is_err());
        Ok(())
    }

    #[test]
    fn a_window_floating_across_the_seam_keeps_its_corners() -> Result<()> {
        let frozen = vec![
            frozen_output(
                full(1536.0, 960.0),
                (1920, 1200),
                Some(solid(1920, 1200, [240; 3])?),
            ),
            frozen_output(
                Rect::between((1536.0, 0.0), (4096.0, 1440.0)),
                (2560, 1440),
                Some(solid(2560, 1440, [240; 3])?),
            ),
        ];
        let pick = Pick {
            rect: Rect::between((1400.0, 100.0), (1700.0, 300.0)),
            corners: [true; 4],
            window: Some(0x1f),
        };
        let asked = Cell::new(None);
        let png = render_pick(&frozen, pick, |scale| {
            asked.set(Some(scale));
            Rounding {
                px: 12.0 * scale,
                power: 2.0,
            }
        })?;
        assert_eq!(
            asked.get(),
            Some(1.25),
            "the corner is scaled to the composed canvas"
        );
        assert_eq!(corner_alphas(png)?, [0; 4]);
        Ok(())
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
            home: 0,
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

        // Fractional 1.3333334 laptop panel (2560x1440 -> 1920x1080 at y=360) stays clamped inside bounds.
        let edp = Rect::between((0.0, 0.0), (1920.0, 1080.0));
        let r = ScrollRegion::for_pick((0, 360), edp, (2560, 1440), [0, 0, 2560, 1440]);
        assert_eq!((r.x, r.y, r.w, r.h), (0, 360, 1920, 1080));
        assert_eq!(r.scroll_point(), (998, 878));
        assert_eq!(r.wheel_steps(), 5);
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
