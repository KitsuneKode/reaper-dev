use crate::fixed_thumb::{self, FixedThumb, DRAG_PAD};
use crate::glass::{self, GlassTheme, ThemePref};
use crate::icons::{Icon, IconView};
use gtk4::gdk_pixbuf::Pixbuf;
use gtk4::prelude::*;
use gtk4::{
    gdk, gio, glib, Align, Application, ApplicationWindow, Box as GtkBox, Button, ContentFit,
    DragIcon, DragSource, EventControllerKey, EventControllerScroll, EventControllerScrollFlags,
    GestureClick, Label, Orientation, Overflow, Overlay, Picture, PolicyType, Revealer,
    RevealerTransitionType, ScrolledWindow,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::fs::{self, DirBuilder, File};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const TRAY_LIMIT: usize = 15;
pub const TRAY_WIDTH: i32 = 720;
pub const CARD_W: i32 = 124;
pub const CARD_H: i32 = 78;
/// The tray's height with one row of cards, for placing it before it is mapped.
pub const TRAY_HEIGHT_EST: i32 = 170;
const UNPINNED_CAP: usize = 300;
const SAME_SHOT_WINDOW: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub fast_paste: bool,
    pub theme: ThemePref,
    pub source: Option<String>,
    pub unpinned: Vec<String>,
    /// The pill is tucked down to drag ear, Record, Freeze-Shot and an expand chevron.
    pub compact: bool,
    /// Shutter, copy, pin and record chimes through PipeWire.
    pub sfx_enabled: bool,
    /// The connector (`DP-1`, `HDMI-A-1`…) the pill was last placed on.
    pub pill_display: Option<String>,
    /// Hide the pill while recording instead of parking it on another monitor.
    pub hide_during_recording: bool,
    /// Annotate saves and copies the raw shot as soon as the editor opens, so closing it
    /// still leaves a screenshot. Off, nothing exists until the edit is copied or saved.
    pub annotate_keeps_raw: bool,
    /// The `tesseract -l` languages for reading text, `eng` by default (`eng+deu` for two).
    pub ocr_lang: String,
    /// Keep `<picture>.ocr.json` (the text and each word's box) beside a saved picture
    /// whenever its text is read, so an indexer never has to read it again.
    pub ocr_sidecar: bool,
    /// No corner thumbnail when kuwai hosts Reaper: its clipboard island already shows the copy.
    pub kuwai_skips_thumbnail: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            fast_paste: false,
            theme: ThemePref::Auto,
            source: None,
            unpinned: Vec::new(),
            compact: false,
            sfx_enabled: true,
            pill_display: None,
            hide_during_recording: false,
            annotate_keeps_raw: true,
            ocr_lang: crate::ocr::DEFAULT_LANGUAGE.to_owned(),
            ocr_sidecar: true,
            kuwai_skips_thumbnail: false,
        }
    }
}

pub fn reaper_state_dir() -> PathBuf {
    glass::state_home().join("reaper")
}

/// Writes `value` as JSON through a private temp file and an atomic rename.
pub fn write_private_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let text = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp{}-{seq}", std::process::id()));
    {
        let mut file = File::options()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&text)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

impl Prefs {
    pub fn path() -> PathBuf {
        reaper_state_dir().join("prefs.json")
    }

    pub fn load_from(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        write_private_json(path, self)
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    pub fn save(&self) {
        if let Err(error) = self.save_to(&Self::path()) {
            eprintln!("reaper-overlay: couldn't save preferences: {error}");
        }
    }

    pub fn unpin(&mut self, paths: &[PathBuf]) {
        for path in paths {
            let key = path.to_string_lossy().into_owned();
            if !self.unpinned.contains(&key) {
                self.unpinned.push(key);
            }
        }
        let excess = self.unpinned.len().saturating_sub(UNPINNED_CAP);
        self.unpinned.drain(..excess);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureKind {
    Image,
    Video,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    pub path: PathBuf,
    pub thumb: Option<PathBuf>,
    pub kind: CaptureKind,
    pub modified: SystemTime,
    pub size: u64,
}

impl Capture {
    pub fn badge(&self) -> &'static str {
        match self.kind {
            CaptureKind::Image => "IMG",
            CaptureKind::Video => "VID",
        }
    }
}

pub fn media_dir() -> PathBuf {
    std::env::var_os("REAPER_DATA_DIR")
        .map_or_else(|| glib::user_data_dir().join("reaper"), PathBuf::from)
        .join("media")
}

pub fn pictures_dir() -> PathBuf {
    reaper_core::user_file::screenshots_dir()
}

fn regular_file(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    Some((meta.modified().ok()?, meta.len()))
}

fn file_names(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
        .collect()
}

fn near(a: SystemTime, b: SystemTime) -> bool {
    let gap = a.duration_since(b).or_else(|_| b.duration_since(a));
    gap.is_ok_and(|gap| gap <= SAME_SHOT_WINDOW)
}

/// The stem of a primary recording, `vid-<id>.mp4`: never a webcam (`.cam.mp4`), an edit
/// proxy (`.proxy.mp4`) or any other dotted side file.
fn primary_video_stem(name: &str) -> Option<&str> {
    name.strip_suffix(".mp4")
        .filter(|stem| stem.starts_with("vid-") && !stem.contains('.'))
}

/// Newest-first captures from Reaper's media folder and `~/Pictures/Screenshots`.
/// A `Screenshot_*.png` (or older `Reaper_*.png`) a media screenshot links as its twin is dropped; so is an unlinked
/// copy from before links existed (same size, saved within 3 s).
pub fn scan_captures(media: &Path, pictures: &Path, limit: usize) -> Vec<Capture> {
    let mut found = Vec::new();
    let linked = crate::provenance::linked_pictures(media);
    for (name, path) in file_names(media) {
        if name.starts_with("shot-") && name.ends_with(".png") {
            if let Some((modified, size)) = regular_file(&path) {
                found.push(Capture {
                    thumb: Some(
                        crate::provenance::read_links(&path)
                            .and_then(|links| links.picture)
                            .filter(|picture| {
                                picture.parent() == Some(pictures)
                                    && regular_file(picture).is_some()
                            })
                            .unwrap_or_else(|| path.clone()),
                    ),
                    path,
                    kind: CaptureKind::Image,
                    modified,
                    size,
                });
            }
        } else if let Some(stem) = primary_video_stem(&name) {
            if media.join(format!("{stem}.active.json")).exists() {
                continue;
            }
            if let Some((modified, size)) = regular_file(&path) {
                let poster = media.join(format!("{stem}.poster.jpg"));
                found.push(Capture {
                    thumb: regular_file(&poster).map(|_| poster),
                    path,
                    kind: CaptureKind::Video,
                    modified,
                    size,
                });
            }
        }
    }
    for (name, path) in file_names(pictures) {
        if !reaper_core::user_file::is_screenshot_name(&name) {
            continue;
        }
        let Some((modified, size)) = regular_file(&path) else {
            continue;
        };
        let duplicate = linked.contains(&path)
            || found.iter().any(|c| {
                c.kind == CaptureKind::Image
                    && c.size == size
                    && near(c.modified, modified)
                    && crate::provenance::read_links(&c.path).is_none()
            });
        if !duplicate {
            found.push(Capture {
                thumb: Some(path.clone()),
                path,
                kind: CaptureKind::Image,
                modified,
                size,
            });
        }
    }
    found.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    found.truncate(limit);
    found
}

pub fn recent_captures(prefs: &Prefs, limit: usize) -> Vec<Capture> {
    let mut all = scan_captures(&media_dir(), &pictures_dir(), limit + prefs.unpinned.len());
    all.retain(|c| !prefs.unpinned.iter().any(|u| Path::new(u) == c.path));
    all.truncate(limit);
    all
}

/// `text/uri-list` (RFC 2483): one percent-encoded `file://` URI per line, CRLF separated.
pub fn uri_list(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for path in paths {
        out.push_str(gio::File::for_path(path).uri().as_str());
        out.push_str("\r\n");
    }
    out
}

pub fn uri_provider(paths: &[PathBuf]) -> gdk::ContentProvider {
    let files: Vec<gio::File> = paths.iter().map(gio::File::for_path).collect();
    let list = gdk::FileList::from_array(&files);
    let plain = paths
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n");
    gdk::ContentProvider::new_union(&[
        gdk::ContentProvider::for_value(&list.to_value()),
        gdk::ContentProvider::for_bytes(
            "text/uri-list",
            &glib::Bytes::from_owned(uri_list(paths).into_bytes()),
        ),
        gdk::ContentProvider::for_bytes(
            "text/plain;charset=utf-8",
            &glib::Bytes::from_owned(plain.into_bytes()),
        ),
    ])
}

/// How long `wl-copy` may take to read its input and go to the background.
const CLIPBOARD_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);

/// Waits for `wl-copy` within [`CLIPBOARD_BUDGET`]; a stalled one is stopped.
fn wl_copy_status(child: &mut std::process::Child) -> io::Result<std::process::ExitStatus> {
    crate::freeze_shot::wait_within(child, CLIPBOARD_BUDGET)
        .map_err(|error| io::Error::new(io::ErrorKind::TimedOut, format!("{error:#}")))
}

/// `wl-copy` keeps serving the clipboard after the overlay exits.
fn wl_copy(mime: &str, input: Stdio) -> io::Result<()> {
    let mut child = Command::new("wl-copy")
        .args(["--type", mime])
        .stdin(input)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let status = wl_copy_status(&mut child)?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("wl-copy failed"))
    }
}

pub fn copy_image_file(path: &Path) -> io::Result<()> {
    wl_copy("image/png", Stdio::from(File::open(path)?))
}

pub fn copy_image(png: &[u8]) -> io::Result<()> {
    copy_bytes("image/png", png)
}

pub fn copy_text(mime: &str, text: String) -> io::Result<()> {
    copy_bytes(mime, text.as_bytes())
}

fn copy_bytes(mime: &str, bytes: &[u8]) -> io::Result<()> {
    let mut child = Command::new("wl-copy")
        .args(["--type", mime])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let written = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("wl-copy has no input"))
        .and_then(|mut stdin| stdin.write_all(bytes));
    let status = wl_copy_status(&mut child)?;
    written?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("wl-copy failed"))
    }
}

/// Runs a clipboard job off the main thread and reports success back on it.
pub fn in_background(
    job: impl FnOnce() -> io::Result<()> + Send + 'static,
    done: impl FnOnce(bool) + 'static,
) {
    glib::spawn_future_local(async move {
        let ok = match gio::spawn_blocking(job).await {
            Ok(Ok(())) => true,
            Ok(Err(error)) => {
                eprintln!("reaper-overlay: clipboard error: {error}");
                false
            }
            Err(_) => false,
        };
        done(ok);
    });
}

struct RawImage {
    bytes: glib::Bytes,
    width: i32,
    height: i32,
    stride: usize,
    alpha: bool,
}

fn decode_cover(path: &Path, w: i32, h: i32) -> Option<RawImage> {
    let (_, iw, ih) = Pixbuf::file_info(path)?;
    if iw <= 0 || ih <= 0 {
        return None;
    }
    let scale = (f64::from(w) / f64::from(iw))
        .max(f64::from(h) / f64::from(ih))
        .min(1.0);
    let tw = ((f64::from(iw) * scale).round() as i32).max(1);
    let th = ((f64::from(ih) * scale).round() as i32).max(1);
    let pb = Pixbuf::from_file_at_scale(path, tw, th, true).ok()?;
    Some(RawImage {
        bytes: pb.read_pixel_bytes(),
        width: pb.width(),
        height: pb.height(),
        stride: usize::try_from(pb.rowstride()).ok()?,
        alpha: pb.has_alpha(),
    })
}

/// Decodes a downscaled texture off the main thread (a 4K PNG never sits in memory).
pub fn load_texture(
    path: PathBuf,
    w: i32,
    h: i32,
    done: impl FnOnce(Option<gdk::Texture>) + 'static,
) {
    glib::spawn_future_local(async move {
        let raw = gio::spawn_blocking(move || decode_cover(&path, w, h))
            .await
            .ok()
            .flatten();
        done(raw.map(|r| {
            let format = if r.alpha {
                gdk::MemoryFormat::R8g8b8a8
            } else {
                gdk::MemoryFormat::R8g8b8
            };
            gdk::MemoryTexture::new(r.width, r.height, format, &r.bytes, r.stride).upcast()
        }));
    });
}

/// Decodes a downscaled `Pixbuf` (cover-fit to `w`×`h`) off the main thread, for surfaces
/// that paint the capture themselves in Cairo.
pub fn load_pixbuf(path: PathBuf, w: i32, h: i32, done: impl FnOnce(Option<Pixbuf>) + 'static) {
    glib::spawn_future_local(async move {
        let raw = gio::spawn_blocking(move || decode_cover(&path, w, h))
            .await
            .ok()
            .flatten();
        done(raw.and_then(|r| {
            Some(Pixbuf::from_bytes(
                &r.bytes,
                gtk4::gdk_pixbuf::Colorspace::Rgb,
                r.alpha,
                8,
                r.width,
                r.height,
                i32::try_from(r.stride).ok()?,
            ))
        }));
    });
}

pub fn time_label(at: SystemTime, now: SystemTime) -> String {
    let secs = |t: SystemTime| {
        t.duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
    };
    let (Ok(at), Ok(now)) = (
        glib::DateTime::from_unix_local(secs(at)),
        glib::DateTime::from_unix_local(secs(now)),
    ) else {
        return String::new();
    };
    let day = |d: &glib::DateTime| d.format("%Y%j").map(|s| s.to_string()).ok();
    let pattern = if day(&at) == day(&now) {
        "%H:%M"
    } else {
        "%b %-d"
    };
    at.format(pattern)
        .map(|s| s.to_string())
        .unwrap_or_default()
}

pub struct Placement {
    pub left: Option<i32>,
    pub bottom: i32,
    /// The pill's output: the tray opens on the same one.
    pub monitor: Option<gdk::Monitor>,
}

struct Card {
    root: Overlay,
    ring: GtkBox,
    picture: Picture,
    path: PathBuf,
}

/// Where a tray drag preview is held: the grabbed point on the card, kept on the card.
pub fn card_drag_hotspot(grab: (f64, f64)) -> (i32, i32) {
    fixed_thumb::drag_hotspot(grab, (CARD_W, CARD_H), DRAG_PAD)
}

/// A card-sized picture of a decoded thumbnail that measures exactly `CARD_W`×`CARD_H`.
fn card_picture(paintable: Option<&gdk::Paintable>) -> Picture {
    let picture = Picture::new();
    picture.set_content_fit(ContentFit::Cover);
    picture.set_size_request(CARD_W, CARD_H);
    picture.set_can_shrink(true);
    if let Some(p) = paintable {
        picture.set_paintable(Some(p));
    }
    picture
}

/// Gives `drag` a card-sized preview of `paintable` (with a count badge for several
/// captures), held so the grabbed point stays under the pointer.
fn set_card_drag_icon(
    drag: &gdk::Drag,
    paintable: Option<gdk::Paintable>,
    count: usize,
    grab: (f64, f64),
) {
    let frame = GtkBox::new(Orientation::Vertical, 0);
    frame.add_css_class("pin-thumb");
    frame.set_overflow(Overflow::Hidden);
    frame.append(&card_picture(paintable.as_ref()));
    let icon = Overlay::new();
    icon.add_css_class("pin-drag");
    icon.set_halign(Align::Start);
    icon.set_valign(Align::Start);
    icon.set_margin_top(DRAG_PAD);
    icon.set_margin_bottom(DRAG_PAD);
    icon.set_margin_start(DRAG_PAD);
    icon.set_margin_end(DRAG_PAD);
    icon.set_child(Some(&frame));
    if count > 1 {
        let n = Label::new(Some(&count.to_string()));
        n.add_css_class("pin-count");
        n.set_halign(Align::End);
        n.set_valign(Align::Start);
        icon.add_overlay(&n);
    }
    DragIcon::for_drag(drag).set_child(Some(&icon));
    let (hx, hy) = card_drag_hotspot(grab);
    drag.set_hotspot(hx, hy);
}

struct TrayUi {
    strip: GtkBox,
    empty: Label,
    subtitle: Label,
    sel_revealer: Revealer,
    sel_label: Label,
    copy_sel: Label,
    drag_sel: Label,
    fast: Button,
    cards: Vec<Card>,
}

pub struct PinsTray {
    app: Application,
    prefs: Rc<RefCell<Prefs>>,
    theme: Rc<Cell<GlassTheme>>,
    placement: Box<dyn Fn() -> Placement>,
    on_change: Box<dyn Fn()>,
    window: RefCell<Option<glib::WeakRef<ApplicationWindow>>>,
    ui: RefCell<Option<TrayUi>>,
    captures: RefCell<Vec<Capture>>,
    selection: RefCell<Vec<PathBuf>>,
    anchor: RefCell<Option<PathBuf>>,
    seen_at: Cell<SystemTime>,
    generation: Cell<u64>,
    unseen_check: Cell<u64>,
}

fn text_button(label: &str, class: &str) -> (Button, Label) {
    let lbl = Label::new(Some(label));
    let btn = Button::new();
    btn.set_child(Some(&lbl));
    btn.add_css_class(class);
    (btn, lbl)
}

fn icon_button(icon: Icon, class: &str, tip: &str) -> Button {
    let btn = Button::new();
    btn.set_child(Some(IconView::new(icon).widget()));
    btn.add_css_class(class);
    btn.set_tooltip_text(Some(tip));
    btn
}

impl PinsTray {
    pub fn new(
        app: &Application,
        prefs: Rc<RefCell<Prefs>>,
        theme: Rc<Cell<GlassTheme>>,
        placement: Box<dyn Fn() -> Placement>,
        on_change: Box<dyn Fn()>,
    ) -> Rc<Self> {
        Rc::new(Self {
            app: app.clone(),
            prefs,
            theme,
            placement,
            on_change,
            window: RefCell::new(None),
            ui: RefCell::new(None),
            captures: RefCell::new(Vec::new()),
            selection: RefCell::new(Vec::new()),
            anchor: RefCell::new(None),
            seen_at: Cell::new(SystemTime::now() - Duration::from_secs(15 * 60)),
            generation: Cell::new(0),
            unseen_check: Cell::new(0),
        })
    }

    fn window(&self) -> Option<ApplicationWindow> {
        self.window.borrow().as_ref().and_then(|w| w.upgrade())
    }

    pub fn is_open(&self) -> bool {
        self.window().is_some_and(|w| w.is_visible())
    }

    /// Calls `done` with whether a capture is newer than the last time the tray was looked
    /// at. The folders are scanned off the main thread; only the newest check reports.
    pub fn check_unseen(self: &Rc<Self>, done: impl FnOnce(bool) + 'static) {
        let check = self.unseen_check.get().wrapping_add(1);
        self.unseen_check.set(check);
        let prefs = self.prefs.borrow().clone();
        let tray = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let newest =
                gio::spawn_blocking(move || recent_captures(&prefs, 1).first().map(|c| c.modified))
                    .await
                    .ok()
                    .flatten();
            let Some(tray) = tray.upgrade().filter(|t| t.unseen_check.get() == check) else {
                return;
            };
            done(newest.is_some_and(|m| m > tray.seen_at.get()));
        });
    }

    pub fn toggle(self: &Rc<Self>) {
        if self.is_open() {
            self.close();
        } else {
            self.open();
        }
    }

    pub fn close(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        if let Some(win) = self.window.borrow_mut().take().and_then(|w| w.upgrade()) {
            win.close();
        }
        self.ui.borrow_mut().take();
        self.captures.borrow_mut().clear();
        self.selection.borrow_mut().clear();
        self.anchor.borrow_mut().take();
        (self.on_change)();
    }

    pub fn refresh(self: &Rc<Self>) {
        if self.is_open() {
            self.reload();
        }
    }

    pub fn open(self: &Rc<Self>) {
        if self.is_open() {
            self.reload();
            return;
        }
        if gdk::Display::default().is_none() || !gtk4_layer_shell::is_supported() {
            return;
        }
        let win = ApplicationWindow::builder()
            .application(&self.app)
            .title("Reaper Recent Captures")
            .decorated(false)
            .resizable(false)
            .build();
        win.add_css_class("reaper-window");
        win.add_css_class("reaper-tray-window");
        self.theme.get().apply_class(&win);
        win.init_layer_shell();
        win.set_layer(Layer::Overlay);
        win.set_namespace(Some("reaper-pins-tray"));
        win.set_keyboard_mode(KeyboardMode::OnDemand);
        win.set_exclusive_zone(-1);
        let place = (self.placement)();
        if let Some(monitor) = place.monitor.as_ref() {
            win.set_monitor(Some(monitor));
        }
        win.set_anchor(Edge::Bottom, true);
        win.set_margin(Edge::Bottom, place.bottom);
        if let Some(left) = place.left {
            win.set_anchor(Edge::Left, true);
            win.set_margin(Edge::Left, left);
        }

        let body = GtkBox::new(Orientation::Vertical, 8);
        body.add_css_class("tray-body");
        body.set_size_request(TRAY_WIDTH, -1);

        let header = GtkBox::new(Orientation::Horizontal, 6);
        header.add_css_class("tray-header");
        let titles = GtkBox::new(Orientation::Vertical, 0);
        titles.set_hexpand(true);
        titles.set_valign(Align::Center);
        let title = Label::new(Some("Recent Captures"));
        title.add_css_class("tray-title");
        title.set_halign(Align::Start);
        let subtitle = Label::new(None);
        subtitle.add_css_class("tray-subtitle");
        subtitle.set_halign(Align::Start);
        titles.append(&title);
        titles.append(&subtitle);
        header.append(&titles);

        let (fast, _) = text_button("Fast Paste", "tray-chip");
        fast.set_tooltip_text(Some("Skip the preview card: copy, then show a quiet chip"));
        let (last, _) = text_button("Last Shot", "tray-chip");
        last.set_tooltip_text(Some("Float the newest capture"));
        let (studio, _) = text_button("Studio", "tray-chip");
        studio.set_tooltip_text(Some("Open Reaper Studio"));
        let close = icon_button(Icon::Close, "tray-close", "Close (Esc)");
        header.append(&fast);
        header.append(&last);
        header.append(&studio);
        header.append(&close);
        body.append(&header);

        let sel_row = GtkBox::new(Orientation::Horizontal, 6);
        sel_row.add_css_class("tray-selection");
        let sel_label = Label::new(None);
        sel_label.add_css_class("tray-subtitle");
        sel_label.set_hexpand(true);
        sel_label.set_halign(Align::Start);
        let (copy_btn, copy_sel) = text_button("Copy", "tray-chip");
        copy_btn.add_css_class("is-accent");
        let (drag_btn, drag_sel) = text_button("Drag", "tray-chip");
        drag_btn.set_tooltip_text(Some("Drag the selection into any app"));
        let (unpin_btn, _) = text_button("Unpin", "tray-chip");
        let (clear_btn, _) = text_button("Clear", "tray-chip");
        sel_row.append(&sel_label);
        sel_row.append(&copy_btn);
        sel_row.append(&drag_btn);
        sel_row.append(&unpin_btn);
        sel_row.append(&clear_btn);
        let sel_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(160)
            .child(&sel_row)
            .reveal_child(false)
            .build();
        body.append(&sel_revealer);

        let strip = GtkBox::new(Orientation::Horizontal, 8);
        strip.add_css_class("tray-strip");
        let scroller = ScrolledWindow::builder()
            .hscrollbar_policy(PolicyType::Automatic)
            .vscrollbar_policy(PolicyType::Never)
            .min_content_height(CARD_H + 4)
            .propagate_natural_height(true)
            .child(&strip)
            .build();
        scroller.add_css_class("tray-scroller");
        let wheel = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);
        {
            let adj = scroller.hadjustment();
            wheel.connect_scroll(move |ctrl, _, dy| {
                let step = if ctrl.unit() == gdk::ScrollUnit::Wheel {
                    48.0
                } else {
                    1.0
                };
                adj.set_value(adj.value() + dy * step);
                glib::Propagation::Stop
            });
        }
        scroller.add_controller(wheel);
        let empty = Label::new(Some(
            "No captures yet. Screenshots and recordings land here.",
        ));
        empty.add_css_class("tray-empty");
        empty.set_visible(false);
        let stack = Overlay::new();
        stack.set_child(Some(&scroller));
        stack.add_overlay(&empty);
        body.append(&stack);

        let surface = glass::glass_surface(&body, 18.0, &self.theme);
        win.set_child(Some(&surface));

        {
            let tray = Rc::downgrade(self);
            fast.connect_clicked(move |_| {
                if let Some(tray) = tray.upgrade() {
                    {
                        let mut prefs = tray.prefs.borrow_mut();
                        prefs.fast_paste = !prefs.fast_paste;
                        prefs.save();
                    }
                    tray.sync_header();
                }
            });
        }
        {
            let tray = Rc::downgrade(self);
            last.connect_clicked(move |_| {
                if let Some(tray) = tray.upgrade() {
                    tray.close();
                    crate::open_last_shot(&tray.app);
                }
            });
        }
        {
            let tray = Rc::downgrade(self);
            studio.connect_clicked(move |_| {
                if let Some(tray) = tray.upgrade() {
                    tray.close();
                }
                crate::open_studio_window();
            });
        }
        {
            let tray = Rc::downgrade(self);
            close.connect_clicked(move |_| {
                if let Some(tray) = tray.upgrade() {
                    tray.close();
                }
            });
        }
        {
            let tray = Rc::downgrade(self);
            copy_btn.connect_clicked(move |_| {
                let Some(tray) = tray.upgrade() else {
                    return;
                };
                let paths: Vec<_> = tray
                    .selection
                    .borrow()
                    .iter()
                    .map(|path| crate::provenance::share_path(path))
                    .collect();
                let n = paths.len();
                let text = uri_list(&paths);
                let weak = Rc::downgrade(&tray);
                in_background(
                    move || copy_text("text/uri-list", text),
                    move |ok| {
                        if let Some(tray) = weak.upgrade() {
                            tray.say(&if ok {
                                format!("Copied {n} file{}", if n == 1 { "" } else { "s" })
                            } else {
                                "Couldn't copy".to_owned()
                            });
                        }
                    },
                );
            });
        }
        {
            let source = DragSource::new();
            source.set_actions(gdk::DragAction::COPY);
            let grab = Rc::new(Cell::new((0.0, 0.0)));
            {
                let tray = Rc::downgrade(self);
                let grab = Rc::clone(&grab);
                source.connect_prepare(move |_, x, y| {
                    let tray = tray.upgrade()?;
                    grab.set((x, y));
                    let paths: Vec<_> = tray
                        .selection
                        .borrow()
                        .iter()
                        .map(|path| crate::provenance::share_path(path))
                        .collect();
                    (!paths.is_empty()).then(|| uri_provider(&paths))
                });
            }
            {
                let tray = Rc::downgrade(self);
                source.connect_drag_begin(move |_, drag| {
                    let Some(tray) = tray.upgrade() else {
                        return;
                    };
                    let selection = tray.selection.borrow().clone();
                    let first = selection.first().and_then(|path| tray.card_paintable(path));
                    set_card_drag_icon(drag, first, selection.len(), grab.get());
                    tray.set_dragging(&selection);
                });
            }
            {
                let tray = Rc::downgrade(self);
                source.connect_drag_end(move |_, _, _| {
                    if let Some(tray) = tray.upgrade() {
                        tray.set_dragging(&[]);
                    }
                });
            }
            drag_btn.add_controller(source);
        }
        {
            let tray = Rc::downgrade(self);
            unpin_btn.connect_clicked(move |_| {
                if let Some(tray) = tray.upgrade() {
                    let paths = std::mem::take(&mut *tray.selection.borrow_mut());
                    {
                        let mut prefs = tray.prefs.borrow_mut();
                        prefs.unpin(&paths);
                        prefs.save();
                    }
                    tray.reload();
                }
            });
        }
        {
            let tray = Rc::downgrade(self);
            clear_btn.connect_clicked(move |_| {
                if let Some(tray) = tray.upgrade() {
                    tray.selection.borrow_mut().clear();
                    tray.sync_selection();
                }
            });
        }
        let keys = EventControllerKey::new();
        {
            let tray = Rc::downgrade(self);
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    if let Some(tray) = tray.upgrade() {
                        if tray.selection.borrow().is_empty() {
                            tray.close();
                        } else {
                            tray.selection.borrow_mut().clear();
                            tray.sync_selection();
                        }
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        win.add_controller(keys);
        let nav = EventControllerKey::new();
        nav.set_propagation_phase(gtk4::PropagationPhase::Capture);
        {
            let tray = Rc::downgrade(self);
            nav.connect_key_pressed(move |_, key, _, _| {
                let step = match key {
                    gdk::Key::Left | gdk::Key::KP_Left => -1,
                    gdk::Key::Right | gdk::Key::KP_Right => 1,
                    _ => return glib::Propagation::Proceed,
                };
                if let Some(tray) = tray.upgrade() {
                    tray.move_focus(step);
                }
                glib::Propagation::Stop
            });
        }
        win.add_controller(nav);

        *self.ui.borrow_mut() = Some(TrayUi {
            strip,
            empty,
            subtitle,
            sel_revealer,
            sel_label,
            copy_sel,
            drag_sel,
            fast,
            cards: Vec::new(),
        });
        *self.window.borrow_mut() = Some(win.downgrade());
        self.load(true);
        win.present();
        self.seen_at.set(SystemTime::now());
        (self.on_change)();
    }

    /// Moves keyboard focus `step` cards along the strip (0 focuses the current or first card).
    fn move_focus(&self, step: isize) {
        let ui = self.ui.borrow();
        let Some(ui) = ui.as_ref() else {
            return;
        };
        let current = ui.cards.iter().position(|c| c.root.has_focus());
        if let Some(next) = focus_step(current, step, ui.cards.len()) {
            ui.cards[next].root.grab_focus();
        }
    }

    fn focused_path(&self) -> Option<PathBuf> {
        let ui = self.ui.borrow();
        ui.as_ref()?
            .cards
            .iter()
            .find(|c| c.root.has_focus())
            .map(|c| c.path.clone())
    }

    fn focus_path(&self, path: &Path) -> bool {
        let ui = self.ui.borrow();
        let Some(card) = ui
            .as_ref()
            .and_then(|ui| ui.cards.iter().find(|c| c.path == path))
        else {
            return false;
        };
        card.root.grab_focus()
    }

    fn say(self: &Rc<Self>, text: &str) {
        if let Some(ui) = self.ui.borrow().as_ref() {
            ui.subtitle.set_text(text);
        }
        let tray = Rc::downgrade(self);
        let generation = self.generation.get();
        glib::timeout_add_local_once(Duration::from_millis(1600), move || {
            if let Some(tray) = tray.upgrade() {
                if tray.generation.get() == generation {
                    tray.sync_header();
                }
            }
        });
    }

    fn sync_header(&self) {
        let ui = self.ui.borrow();
        let Some(ui) = ui.as_ref() else {
            return;
        };
        let n = self.captures.borrow().len();
        ui.subtitle.set_text(&match n {
            0 => "Nothing yet".to_owned(),
            1 => "1 capture · click to copy".to_owned(),
            n => format!("{n} captures · click to copy, Ctrl/Shift to select"),
        });
        if self.prefs.borrow().fast_paste {
            ui.fast.add_css_class("is-on");
        } else {
            ui.fast.remove_css_class("is-on");
        }
        ui.empty.set_visible(n == 0);
    }

    /// The decoded thumbnail a card shows, for a drag preview.
    fn card_paintable(&self, path: &Path) -> Option<gdk::Paintable> {
        let ui = self.ui.borrow();
        ui.as_ref()?
            .cards
            .iter()
            .find(|c| c.path == path)
            .and_then(|c| c.picture.paintable())
    }

    /// Dims the cards being dragged out (none clears them).
    fn set_dragging(&self, paths: &[PathBuf]) {
        let ui = self.ui.borrow();
        let Some(ui) = ui.as_ref() else {
            return;
        };
        for card in &ui.cards {
            if paths.contains(&card.path) {
                card.root.add_css_class("is-dragging");
            } else {
                card.root.remove_css_class("is-dragging");
            }
        }
    }

    fn sync_selection(&self) {
        let ui = self.ui.borrow();
        let Some(ui) = ui.as_ref() else {
            return;
        };
        let sel = self.selection.borrow();
        for card in &ui.cards {
            let on = sel.contains(&card.path);
            card.ring.set_visible(on);
            if on {
                card.root.add_css_class("is-selected");
            } else {
                card.root.remove_css_class("is-selected");
            }
        }
        let n = sel.len();
        ui.sel_revealer.set_reveal_child(n > 0);
        ui.sel_label.set_text(&format!("{n} selected"));
        ui.copy_sel.set_text(&format!("Copy {n}"));
        ui.drag_sel.set_text(&format!("Drag {n}"));
    }

    fn reload(self: &Rc<Self>) {
        self.load(false);
    }

    /// Scans both capture folders off the main thread (the scan reads every link sidecar, so
    /// it grows with history) and rebuilds the strip when the newest scan lands.
    fn load(self: &Rc<Self>, focus_first: bool) {
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        let prefs = self.prefs.borrow().clone();
        let tray = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok(captures) =
                gio::spawn_blocking(move || recent_captures(&prefs, TRAY_LIMIT)).await
            else {
                return;
            };
            if let Some(tray) = tray.upgrade().filter(|t| t.generation.get() == generation) {
                tray.show_captures(captures, generation, focus_first);
            }
        });
    }

    fn show_captures(self: &Rc<Self>, captures: Vec<Capture>, generation: u64, focus_first: bool) {
        let focused = self.focused_path();
        {
            let mut ui = self.ui.borrow_mut();
            let Some(ui) = ui.as_mut() else {
                return;
            };
            while let Some(child) = ui.strip.first_child() {
                ui.strip.remove(&child);
            }
            ui.cards.clear();
            let now = SystemTime::now();
            for capture in &captures {
                let (card, picture) = self.card(capture, now);
                ui.strip.append(&card.root);
                ui.cards.push(card);
                if let Some(thumb) = capture.thumb.clone() {
                    let tray = Rc::downgrade(self);
                    load_texture(thumb, CARD_W * 2, CARD_H * 2, move |texture| {
                        let alive = tray
                            .upgrade()
                            .is_some_and(|t| t.generation.get() == generation);
                        if alive {
                            let fixed = texture.map(|t| FixedThumb::new(&t, CARD_W, CARD_H));
                            picture.set_paintable(fixed.as_ref());
                        }
                    });
                }
            }
        }
        self.selection
            .borrow_mut()
            .retain(|p| captures.iter().any(|c| &c.path == p));
        let stale = self
            .anchor
            .borrow()
            .as_ref()
            .is_some_and(|a| !captures.iter().any(|c| &c.path == a));
        if stale {
            self.anchor.borrow_mut().take();
        }
        *self.captures.borrow_mut() = captures;
        self.sync_header();
        self.sync_selection();
        if let Some(path) = focused {
            self.focus_path(&path);
        } else if focus_first {
            self.move_focus(0);
        }
    }

    fn card(self: &Rc<Self>, capture: &Capture, now: SystemTime) -> (Card, Picture) {
        let root = Overlay::new();
        root.add_css_class("pin-card");
        root.set_focusable(true);
        root.set_size_request(CARD_W, CARD_H);
        let kind = match capture.kind {
            CaptureKind::Image => "Screenshot",
            CaptureKind::Video => "Recording",
        };
        let when = time_label(capture.modified, now);
        root.update_property(&[gtk4::accessible::Property::Label(&format!("{kind} {when}"))]);
        root.set_tooltip_text(Some(match capture.kind {
            CaptureKind::Image => "Click or Enter: copy · Alt: annotate · Drag: attach",
            CaptureKind::Video => "Click: open in Studio · Drag: attach",
        }));

        let frame = GtkBox::new(Orientation::Vertical, 0);
        frame.add_css_class("pin-thumb");
        frame.set_overflow(Overflow::Hidden);
        let picture = card_picture(None);
        if capture.thumb.is_some() {
            frame.append(&picture);
        } else {
            let icon = IconView::new(Icon::Camera);
            icon.widget().set_vexpand(true);
            icon.widget().set_size_request(CARD_W, CARD_H);
            frame.append(icon.widget());
        }
        root.set_child(Some(&frame));

        let badge = Label::new(Some(capture.badge()));
        badge.add_css_class("pin-badge");
        badge.set_halign(Align::Start);
        badge.set_valign(Align::Start);
        root.add_overlay(&badge);

        let stamp = Label::new(Some(&when));
        stamp.add_css_class("pin-stamp");
        stamp.set_halign(Align::Start);
        stamp.set_valign(Align::End);
        root.add_overlay(&stamp);

        let annotate = icon_button(Icon::Annotate, "pin-annotate", "Annotate (Alt+Enter)");
        annotate.set_halign(Align::End);
        annotate.set_valign(Align::Start);
        root.add_overlay(&annotate);

        let flash = Label::new(Some("Copied"));
        flash.add_css_class("pin-flash");
        flash.set_halign(Align::Center);
        flash.set_valign(Align::Center);
        flash.set_can_target(false);
        flash.set_opacity(0.0);
        root.add_overlay(&flash);

        let ring = GtkBox::new(Orientation::Horizontal, 0);
        ring.add_css_class("pin-ring");
        ring.set_can_target(false);
        ring.set_visible(false);
        root.add_overlay(&ring);

        {
            let tray = Rc::downgrade(self);
            let capture = capture.clone();
            annotate.connect_clicked(move |_| {
                if let Some(tray) = tray.upgrade() {
                    tray.annotate(&capture);
                }
            });
        }

        let click = GestureClick::new();
        click.set_button(gdk::BUTTON_PRIMARY);
        {
            let tray = Rc::downgrade(self);
            let flash = flash.downgrade();
            let capture = capture.clone();
            click.connect_released(move |gesture, n, _, _| {
                let Some(tray) = tray.upgrade() else {
                    return;
                };
                if n != 1 {
                    return;
                }
                let mods = gesture.current_event_state();
                tray.activate(&capture, mods, &flash);
            });
        }
        root.add_controller(click);

        let keys = EventControllerKey::new();
        {
            let tray = Rc::downgrade(self);
            let flash = flash.downgrade();
            let capture = capture.clone();
            keys.connect_key_pressed(move |_, key, _, mods| {
                if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space) {
                    if let Some(tray) = tray.upgrade() {
                        tray.activate(&capture, mods, &flash);
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        root.add_controller(keys);

        let source = DragSource::new();
        source.set_actions(gdk::DragAction::COPY);
        let grab = Rc::new(Cell::new((0.0, 0.0)));
        {
            let tray = Rc::downgrade(self);
            let path = capture.path.clone();
            let grab = Rc::clone(&grab);
            source.connect_prepare(move |_, x, y| {
                let tray = tray.upgrade()?;
                grab.set((x, y));
                let sel = tray.selection.borrow();
                let paths = if sel.contains(&path) {
                    sel.iter()
                        .map(|path| crate::provenance::share_path(path))
                        .collect()
                } else {
                    vec![crate::provenance::share_path(&path)]
                };
                Some(uri_provider(&paths))
            });
        }
        {
            let tray = Rc::downgrade(self);
            let path = capture.path.clone();
            let picture = picture.downgrade();
            source.connect_drag_begin(move |_, drag| {
                let dragged = tray.upgrade().map_or_else(
                    || vec![path.clone()],
                    |t| {
                        let sel = t.selection.borrow();
                        if sel.contains(&path) {
                            sel.clone()
                        } else {
                            vec![path.clone()]
                        }
                    },
                );
                let paintable = picture.upgrade().and_then(|p| p.paintable());
                set_card_drag_icon(drag, paintable, dragged.len(), grab.get());
                if let Some(t) = tray.upgrade() {
                    t.set_dragging(&dragged);
                }
            });
        }
        {
            let tray = Rc::downgrade(self);
            source.connect_drag_end(move |_, _, _| {
                if let Some(t) = tray.upgrade() {
                    t.set_dragging(&[]);
                }
            });
        }
        root.add_controller(source);

        (
            Card {
                root,
                ring,
                picture: picture.clone(),
                path: capture.path.clone(),
            },
            picture,
        )
    }

    fn activate(
        self: &Rc<Self>,
        capture: &Capture,
        mods: gdk::ModifierType,
        flash: &glib::WeakRef<Label>,
    ) {
        if mods.contains(gdk::ModifierType::CONTROL_MASK) {
            {
                let mut sel = self.selection.borrow_mut();
                if let Some(at) = sel.iter().position(|p| p == &capture.path) {
                    sel.remove(at);
                } else {
                    sel.push(capture.path.clone());
                }
            }
            *self.anchor.borrow_mut() = Some(capture.path.clone());
            self.sync_selection();
            return;
        }
        if mods.contains(gdk::ModifierType::SHIFT_MASK) {
            let anchor = self
                .anchor
                .borrow()
                .clone()
                .unwrap_or_else(|| capture.path.clone());
            let paths: Vec<PathBuf> = self
                .captures
                .borrow()
                .iter()
                .map(|c| c.path.clone())
                .collect();
            *self.selection.borrow_mut() = range_between(&paths, &anchor, &capture.path);
            *self.anchor.borrow_mut() = Some(anchor);
            self.sync_selection();
            self.focus_path(&capture.path);
            return;
        }
        if mods.contains(gdk::ModifierType::ALT_MASK) {
            self.annotate(capture);
            return;
        }
        *self.anchor.borrow_mut() = Some(capture.path.clone());
        if !self.selection.borrow().is_empty() {
            self.selection.borrow_mut().clear();
            self.sync_selection();
        }
        match capture.kind {
            CaptureKind::Image => {
                let path = crate::provenance::share_path(&capture.path);
                let flash = flash.clone();
                in_background(
                    move || copy_image_file(&path),
                    move |ok| flash_label(&flash, if ok { "Copied" } else { "Couldn't copy" }),
                );
            }
            CaptureKind::Video => {
                let text = uri_list(std::slice::from_ref(&capture.path));
                in_background(move || copy_text("text/uri-list", text), |_| {});
                flash_label(flash, "Opening Studio");
                crate::open_studio_window();
            }
        }
    }
}

impl PinsTray {
    /// Screenshots open in Quick-Annotate; recordings have only Studio to go to.
    fn annotate(&self, capture: &Capture) {
        self.close();
        match capture.kind {
            CaptureKind::Image => crate::open_quick_annotate(&self.app, &capture.path),
            CaptureKind::Video => crate::open_studio_window(),
        }
    }
}

/// Every path from `anchor` to `to` inclusive, in strip order; just `to` when the anchor
/// has scrolled out of the list.
fn range_between(paths: &[PathBuf], anchor: &Path, to: &Path) -> Vec<PathBuf> {
    let at = |p: &Path| paths.iter().position(|q| q == p);
    match (at(anchor), at(to)) {
        (Some(a), Some(b)) => paths[a.min(b)..=a.max(b)].to_vec(),
        (None, Some(b)) => vec![paths[b].clone()],
        _ => Vec::new(),
    }
}

/// The card index focus lands on after moving `step` from `current`, clamped to the strip.
fn focus_step(current: Option<usize>, step: isize, len: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let Some(at) = current else {
        return Some(0);
    };
    Some(at.saturating_add_signed(step).min(len - 1))
}

fn flash_label(flash: &glib::WeakRef<Label>, text: &str) {
    let Some(label) = flash.upgrade() else {
        return;
    };
    label.set_text(text);
    label.set_opacity(1.0);
    let weak = label.downgrade();
    glib::timeout_add_local_once(Duration::from_millis(1100), move || {
        if let Some(label) = weak.upgrade() {
            label.set_opacity(0.0);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_pictures_measure_the_card_not_the_2x_texture() {
        let px = glib::Bytes::from_owned(vec![0u8; (CARD_W * 2 * CARD_H * 2 * 4) as usize]);
        let texture: gdk::Texture = gdk::MemoryTexture::new(
            CARD_W * 2,
            CARD_H * 2,
            gdk::MemoryFormat::R8g8b8a8,
            &px,
            (CARD_W * 2 * 4) as usize,
        )
        .upcast();
        assert_eq!(texture.intrinsic_width(), CARD_W * 2);
        let thumb = FixedThumb::new(&texture, CARD_W, CARD_H);
        assert_eq!(
            (thumb.intrinsic_width(), thumb.intrinsic_height()),
            (CARD_W, CARD_H)
        );
        assert!(thumb
            .flags()
            .contains(gdk::PaintableFlags::STATIC_SIZE | gdk::PaintableFlags::STATIC_CONTENTS));
    }

    #[test]
    fn card_drag_hotspot_stays_on_the_card() {
        assert_eq!(
            card_drag_hotspot((10.0, 20.0)),
            (10 + DRAG_PAD, 20 + DRAG_PAD)
        );
        assert_eq!(card_drag_hotspot((-4.0, -4.0)), (DRAG_PAD, DRAG_PAD));
        assert_eq!(
            card_drag_hotspot((f64::from(CARD_W) + 30.0, f64::from(CARD_H) + 30.0)),
            (CARD_W - 1 + DRAG_PAD, CARD_H - 1 + DRAG_PAD),
            "a grab on the border or past it is held on the preview"
        );
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> io::Result<Self> {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir()
                .join(format!("reaper-pins-{tag}-{}-{nanos}", std::process::id()));
            fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn touch(path: &Path, bytes: &[u8], at: SystemTime) -> io::Result<()> {
        fs::write(path, bytes)?;
        File::options().write(true).open(path)?.set_modified(at)
    }

    #[test]
    fn scan_lists_newest_first_dedups_picture_copies_and_skips_live_recordings() -> io::Result<()> {
        let root = TempDir::new("scan")?;
        let media = root.0.join("media");
        let pics = root.0.join("Screenshots");
        fs::create_dir_all(&media)?;
        fs::create_dir_all(&pics)?;
        let t0 = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let at = |s| t0 + Duration::from_secs(s);

        touch(&media.join("shot-1.png"), b"aaaa", at(10))?;
        touch(&pics.join("Reaper_20270115_080010.png"), b"aaaa", at(11))?;
        touch(&pics.join("Reaper_20270115_080100.png"), b"bbbbbb", at(70))?;
        touch(&pics.join("Other.png"), b"zz", at(90))?;
        touch(&media.join("vid-2.mp4"), b"video", at(40))?;
        touch(&media.join("vid-2.poster.jpg"), b"jpg", at(41))?;
        touch(&media.join("vid-3.mp4"), b"live", at(80))?;
        touch(&media.join("vid-3.active.json"), b"{}", at(80))?;
        touch(&media.join("vid-2.kcap.json"), b"{}", at(95))?;
        touch(&media.join("vid-2.cam.mp4"), b"webcam", at(96))?;
        touch(&media.join("vid-2.proxy.mp4"), b"proxy", at(97))?;

        let found = scan_captures(&media, &pics, 15);
        let names: Vec<_> = found
            .iter()
            .filter_map(|c| c.path.file_name()?.to_str().map(str::to_owned))
            .collect();
        assert_eq!(
            names,
            ["Reaper_20270115_080100.png", "vid-2.mp4", "shot-1.png"]
        );
        assert_eq!(found[1].kind, CaptureKind::Video);
        assert_eq!(
            found[1].thumb.as_deref(),
            Some(media.join("vid-2.poster.jpg").as_path())
        );
        assert_eq!(found[1].badge(), "VID");
        assert_eq!(found[2].badge(), "IMG");

        assert_eq!(scan_captures(&media, &pics, 2).len(), 2);
        assert_eq!(scan_captures(&root.0.join("missing"), &pics, 15).len(), 2);
        Ok(())
    }

    #[test]
    fn prefs_round_trip_and_tolerate_missing_or_partial_files() -> io::Result<()> {
        let root = TempDir::new("prefs")?;
        let path = root.0.join("reaper/prefs.json");
        assert_eq!(Prefs::load_from(&path), Prefs::default());

        let mut prefs = Prefs {
            fast_paste: true,
            theme: ThemePref::Light,
            source: Some("window".into()),
            unpinned: Vec::new(),
            compact: true,
            sfx_enabled: false,
            pill_display: Some("DP-2".into()),
            hide_during_recording: true,
            annotate_keeps_raw: false,
            ocr_lang: "eng+deu".into(),
            ocr_sidecar: false,
            kuwai_skips_thumbnail: false,
        };
        prefs.unpin(&[PathBuf::from("/a.png"), PathBuf::from("/a.png")]);
        prefs.save_to(&path)?;
        assert_eq!(Prefs::load_from(&path), prefs);
        assert_eq!(prefs.unpinned, ["/a.png"]);

        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);

        fs::write(&path, r#"{"fast_paste":true}"#)?;
        let partial = Prefs::load_from(&path);
        assert!(partial.fast_paste);
        assert!(!partial.compact, "compact defaults to the full pill");
        assert_eq!(partial.theme, ThemePref::Auto);
        assert!(partial.ocr_sidecar, "sidecars are kept unless turned off");

        fs::write(&path, "not json")?;
        assert_eq!(Prefs::load_from(&path), Prefs::default());
        Ok(())
    }

    #[test]
    fn compact_mode_persists_across_save_and_load() -> io::Result<()> {
        let root = TempDir::new("compact")?;
        let path = root.0.join("reaper/prefs.json");
        let mut prefs = Prefs::load_from(&path);
        assert!(!prefs.compact);
        prefs.compact = true;
        prefs.save_to(&path)?;
        assert!(fs::read_to_string(&path)?.contains(r#""compact": true"#));
        assert!(Prefs::load_from(&path).compact);
        prefs.compact = false;
        prefs.save_to(&path)?;
        assert!(!Prefs::load_from(&path).compact);
        fs::write(&path, r#"{"compact":true,"theme":"dark"}"#)?;
        let loaded = Prefs::load_from(&path);
        assert!(loaded.compact);
        assert_eq!(loaded.theme, ThemePref::Dark);
        Ok(())
    }

    #[test]
    fn arrow_keys_walk_the_strip_and_stop_at_its_ends() {
        assert_eq!(focus_step(None, 1, 0), None);
        assert_eq!(focus_step(None, 0, 4), Some(0));
        assert_eq!(focus_step(None, -1, 4), Some(0));
        assert_eq!(focus_step(Some(0), -1, 4), Some(0));
        assert_eq!(focus_step(Some(1), 1, 4), Some(2));
        assert_eq!(focus_step(Some(3), 1, 4), Some(3));
        assert_eq!(focus_step(Some(2), -1, 4), Some(1));
    }

    #[test]
    fn only_primary_recordings_are_listed() {
        assert_eq!(primary_video_stem("vid-2.mp4"), Some("vid-2"));
        assert_eq!(primary_video_stem("vid-2.cam.mp4"), None);
        assert_eq!(primary_video_stem("vid-2.proxy.mp4"), None);
        assert_eq!(primary_video_stem("clip.mp4"), None);
        assert_eq!(primary_video_stem("vid-2.mov"), None);
    }

    #[test]
    fn linked_twins_are_hidden_even_when_their_size_differs() -> io::Result<()> {
        let root = TempDir::new("linked")?;
        let media = root.0.join("media");
        let pics = root.0.join("Screenshots");
        fs::create_dir_all(&media)?;
        fs::create_dir_all(&pics)?;
        let t0 = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        touch(&media.join("shot-1.png"), b"annotated", t0)?;
        let twin = pics.join("Reaper_1.png");
        touch(&twin, b"other-size", t0 + Duration::from_secs(600))?;
        crate::provenance::write_links(
            &media.join("shot-1.png"),
            &crate::provenance::Links {
                picture: Some(twin),
                project_id: None,
            },
        )?;
        let found = scan_captures(&media, &pics, 15);
        assert_eq!(found.len(), 1);
        assert!(found[0].path.ends_with("shot-1.png"));
        Ok(())
    }

    #[test]
    fn shift_ranges_follow_paths_not_positions() {
        let p = |n: u32| PathBuf::from(format!("/c{n}.png"));
        let paths: Vec<_> = (0..5).map(p).collect();
        assert_eq!(range_between(&paths, &p(1), &p(3)), vec![p(1), p(2), p(3)]);
        assert_eq!(range_between(&paths, &p(4), &p(2)), vec![p(2), p(3), p(4)]);
        let shifted: Vec<_> = std::iter::once(p(9)).chain(paths.clone()).collect();
        assert_eq!(
            range_between(&shifted, &p(1), &p(3)),
            vec![p(1), p(2), p(3)],
            "a new capture at the front doesn't move the anchor"
        );
        assert_eq!(range_between(&paths, &p(7), &p(2)), vec![p(2)]);
        assert!(range_between(&paths, &p(1), &p(8)).is_empty());
    }

    #[test]
    fn unpinned_list_is_capped() {
        let mut prefs = Prefs::default();
        let paths: Vec<_> = (0..UNPINNED_CAP + 5)
            .map(|i| PathBuf::from(format!("/p{i}.png")))
            .collect();
        prefs.unpin(&paths);
        assert_eq!(prefs.unpinned.len(), UNPINNED_CAP);
        assert_eq!(prefs.unpinned[0], "/p5.png");
    }

    #[test]
    fn uri_list_percent_encodes_and_uses_crlf() {
        let list = uri_list(&[
            PathBuf::from("/home/me/Pictures/Screenshots/Reaper shot#1.png"),
            PathBuf::from("/tmp/b.png"),
        ]);
        assert_eq!(
            list,
            "file:///home/me/Pictures/Screenshots/Reaper%20shot%231.png\r\nfile:///tmp/b.png\r\n"
        );
    }

    #[test]
    fn time_label_shows_clock_today_and_date_otherwise() {
        let now = SystemTime::now();
        let label = time_label(now, now);
        assert_eq!(label.len(), 5);
        assert_eq!(label.as_bytes()[2], b':');
        let old = time_label(now - Duration::from_secs(40 * 24 * 3600), now);
        assert!(!old.contains(':'), "{old}");
    }
}
