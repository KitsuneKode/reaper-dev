use crate::telemetry::{TelemetrySidecar, ZoomKeyframe};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use uuid::Uuid;

fn project_lock(dir: &Path, safe_id: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let table = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let key = dir.join(safe_id);
    let mut map = table
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(map.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProjectKind {
    Screenshot,
    Video,
}

pub use reaper_audio::SpeedRamp;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackdropConfig {
    pub kind: String,
    pub preset_id: String,
    pub color_a: String,
    pub color_b: String,
    pub color_c: String,
    pub angle: f64,
    #[serde(default)]
    pub noise: f64,
    #[serde(default)]
    pub halftone: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_path: Option<String>,
    #[serde(default)]
    pub image_blur: f64,
}

impl Default for BackdropConfig {
    fn default() -> Self {
        Self {
            kind: "gradient".into(),
            preset_id: "graphite".into(),
            color_a: "#2A2A2E".into(),
            color_b: "#18181B".into(),
            color_c: "#0C0C0E".into(),
            angle: 160.0,
            noise: 0.02,
            halftone: false,
            image_path: None,
            image_blur: 0.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "FrameStyleWire")]
pub struct FrameStyle {
    pub padding: f64,
    pub radius: f64,
    pub shadow: f64,
    pub inset: f64,
    pub aspect: String,
    pub browser_bar: bool,
    #[serde(default)]
    pub tilt: f64,
    #[serde(default)]
    pub pitch: f64,
    #[serde(default)]
    pub yaw: f64,
    #[serde(default)]
    pub roll: f64,
    #[serde(default)]
    pub dof: f64,
    #[serde(default)]
    pub grain: f64,
    #[serde(default)]
    pub vignette: f64,
    /// `"follow"` crops a window of the recording that tracks the cursor and zooms;
    /// anything else fits the whole recording inside the canvas.
    #[serde(default)]
    pub reframe: String,
}

/// `FrameStyle` as stored. Projects saved by the 2026-12 audit build carry `fit: "fill"`
/// (a cursor-centred cover crop) instead of `reframe`; it opens as Follow.
#[derive(Deserialize)]
struct FrameStyleWire {
    padding: f64,
    radius: f64,
    shadow: f64,
    inset: f64,
    aspect: String,
    browser_bar: bool,
    #[serde(default)]
    tilt: f64,
    #[serde(default)]
    pitch: f64,
    #[serde(default)]
    yaw: f64,
    #[serde(default)]
    roll: f64,
    #[serde(default)]
    dof: f64,
    #[serde(default)]
    grain: f64,
    #[serde(default)]
    vignette: f64,
    #[serde(default)]
    reframe: String,
    #[serde(default)]
    fit: Option<String>,
}

impl From<FrameStyleWire> for FrameStyle {
    fn from(w: FrameStyleWire) -> Self {
        let reframe = if w.reframe.is_empty() && w.fit.as_deref() == Some("fill") {
            "follow".into()
        } else {
            w.reframe
        };
        Self {
            padding: w.padding,
            radius: w.radius,
            shadow: w.shadow,
            inset: w.inset,
            aspect: w.aspect,
            browser_bar: w.browser_bar,
            tilt: w.tilt,
            pitch: w.pitch,
            yaw: w.yaw,
            roll: w.roll,
            dof: w.dof,
            grain: w.grain,
            vignette: w.vignette,
            reframe,
        }
    }
}

impl Default for FrameStyle {
    fn default() -> Self {
        Self {
            padding: 48.0,
            radius: 18.0,
            shadow: 0.65,
            inset: 0.0,
            aspect: "auto".into(),
            browser_bar: false,
            tilt: 0.0,
            pitch: 0.0,
            yaw: 0.0,
            roll: 0.0,
            dof: 0.0,
            grain: 0.0,
            vignette: 0.0,
            reframe: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CropFrame {
    #[serde(default = "default_crop_zoom")]
    pub zoom: f64,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
}

fn default_crop_zoom() -> f64 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WebcamKeyframe {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebcamConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_webcam_shape")]
    pub shape: String,
    #[serde(default = "default_webcam_x")]
    pub x: f64,
    #[serde(default = "default_webcam_y")]
    pub y: f64,
    #[serde(default = "default_webcam_size")]
    pub size: f64,
    #[serde(default = "default_true")]
    pub mirror: bool,
    #[serde(default = "default_true")]
    pub auto_shrink_on_zoom: bool,
    #[serde(default = "default_true")]
    pub border: bool,
    #[serde(default = "default_crop_zoom")]
    pub crop_zoom: f64,
    #[serde(default)]
    pub crop_x: f64,
    #[serde(default)]
    pub crop_y: f64,
    #[serde(default)]
    pub bg_blur: f64,
    #[serde(default)]
    pub bg_mode: String,
    #[serde(default)]
    pub keyframes: Vec<WebcamKeyframe>,
    /// `"stack"` puts the camera in a panel above the screen; anything else is a bubble.
    #[serde(default)]
    pub layout: String,
}

fn default_webcam_shape() -> String {
    "circle".into()
}
fn default_webcam_x() -> f64 {
    0.86
}
fn default_webcam_y() -> f64 {
    0.80
}
fn default_webcam_size() -> f64 {
    0.20
}
fn default_true() -> bool {
    true
}

impl Default for WebcamConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            shape: default_webcam_shape(),
            x: default_webcam_x(),
            y: default_webcam_y(),
            size: default_webcam_size(),
            mirror: true,
            auto_shrink_on_zoom: true,
            border: true,
            crop_zoom: 1.0,
            crop_x: 0.0,
            crop_y: 0.0,
            bg_blur: 0.0,
            bg_mode: String::new(),
            keyframes: Vec::new(),
            layout: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct AnnotationPoint {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnotationItem {
    pub id: String,
    pub kind: String,
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub color: String,
    pub stroke_width: f64,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub step_number: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<Vec<AnnotationPoint>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redact_style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pill: Option<bool>,
}

/// A mark on a take (docs/ANNOTATIONS.md): the screenshot mark, shown from `start_ms` to
/// `end_ms` on the source clock. Only redactions (`kind: "blur"`) are drawn so far.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoAnnotation {
    #[serde(flatten)]
    pub mark: AnnotationItem,
    pub start_ms: u64,
    pub end_ms: u64,
    /// `"screen"`: points are fractions of the recorded screen and move with zoom and
    /// reframe. Redactions are always on the screen.
    #[serde(default = "default_anchor")]
    pub anchor: String,
    /// Which monitor's picture the points belong to, on a take with several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor: Option<String>,
}

fn default_anchor() -> String {
    "screen".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenshotProject {
    pub id: String,
    #[serde(default)]
    pub revision: u64,
    pub title: String,
    pub created_at: String,
    pub image_path: String,
    #[serde(default)]
    pub picture_path: Option<String>,
    #[serde(default)]
    pub ocr_text: Option<String>,
    pub width: u32,
    pub height: u32,
    pub backdrop: BackdropConfig,
    pub frame: FrameStyle,
    pub annotations: Vec<AnnotationItem>,
    #[serde(default)]
    pub crop: Option<CropFrame>,
    /// Redactions burned into `image_path` (Quick Annotate): pixels, not marks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub baked_redactions: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MonitorTrack {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub logical_width: Option<u32>,
    #[serde(default)]
    pub logical_height: Option<u32>,
    pub video_path: String,
    #[serde(default)]
    pub proxy_path: Option<String>,
    #[serde(default)]
    pub first_frame_offset_ms: Option<i64>,
    /// When this monitor's recorder died, on the take's clock: the track has nothing after.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lost_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MonitorSwitch {
    pub t_ms: u64,
    pub from_monitor: String,
    pub to_monitor: String,
}

fn default_monitor_transition_ms() -> u64 {
    320
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoTrimRange {
    pub start_ms: u64,
    pub end_ms: u64,
    #[serde(default)]
    pub cuts: Vec<[u64; 2]>,
    #[serde(default = "default_speed")]
    pub speed: f64,
    #[serde(default)]
    pub speed_ramps: Vec<SpeedRamp>,
}

fn default_speed() -> f64 {
    1.0
}

fn default_cursor_style() -> String {
    "default".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CaptionWord {
    pub word: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CaptionCue {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    #[serde(default)]
    pub words: Vec<CaptionWord>,
}

fn default_caption_position() -> String {
    "bottom".into()
}

fn default_caption_preset() -> String {
    "pill".into()
}

fn default_caption_font_scale() -> f64 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CaptionStyle {
    #[serde(default = "default_caption_position")]
    pub position: String,
    #[serde(default = "default_caption_preset")]
    pub preset: String,
    #[serde(default = "default_caption_font_scale")]
    pub font_scale: f64,
}

impl Default for CaptionStyle {
    fn default() -> Self {
        Self {
            position: default_caption_position(),
            preset: default_caption_preset(),
            font_scale: default_caption_font_scale(),
        }
    }
}

fn format_subtitle_ts(ms: u64, decimal_sep: char) -> String {
    let total_s = ms / 1000;
    let rem_ms = ms % 1000;
    let hours = total_s / 3600;
    let mins = (total_s % 3600) / 60;
    let secs = total_s % 60;
    format!("{hours:02}:{mins:02}:{secs:02}{decimal_sep}{rem_ms:03}")
}

fn subtitle_cue_text(raw: &str) -> String {
    raw.replace('\r', "")
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
        .replace("-->", "->")
}

fn mapped_caption_entries(
    cues: &[CaptionCue],
    edl: &reaper_audio::EditDecisionList,
) -> Vec<(u64, u64, String)> {
    let mut out = Vec::new();
    for cue in cues {
        let text = subtitle_cue_text(&cue.text);
        if text.is_empty() || cue.end_ms <= cue.start_ms {
            continue;
        }
        let s = edl.source_to_output_ms(cue.start_ms as f64).round() as u64;
        let e = edl.source_to_output_ms(cue.end_ms as f64).round() as u64;
        if e <= s {
            continue;
        }
        out.push((s, e, text));
    }
    out.sort_by_key(|&(s, e, _)| (s, e));
    out
}

pub fn export_captions_srt(cues: &[CaptionCue], edl: &reaper_audio::EditDecisionList) -> String {
    let entries = mapped_caption_entries(cues, edl);
    let mut out = String::new();
    for (idx, (start_ms, end_ms, text)) in entries.into_iter().enumerate() {
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            idx + 1,
            format_subtitle_ts(start_ms, ','),
            format_subtitle_ts(end_ms, ','),
            text
        ));
    }
    out
}

fn escape_vtt_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn export_captions_vtt(cues: &[CaptionCue], edl: &reaper_audio::EditDecisionList) -> String {
    let entries = mapped_caption_entries(cues, edl);
    let mut out = String::from("WEBVTT\n\n");
    for (start_ms, end_ms, text) in entries {
        out.push_str(&format!(
            "{} --> {}\n{}\n\n",
            format_subtitle_ts(start_ms, '.'),
            format_subtitle_ts(end_ms, '.'),
            escape_vtt_text(&text)
        ));
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChapterMarker {
    pub t_ms: u64,
    pub title: String,
}

fn default_transition() -> String {
    "cut".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoProject {
    pub id: String,
    #[serde(default)]
    pub revision: u64,
    pub title: String,
    pub created_at: String,
    pub video_path: String,
    #[serde(default)]
    pub proxy_path: Option<String>,
    #[serde(default)]
    pub peaks_path: Option<String>,
    #[serde(default)]
    pub poster_path: Option<String>,
    #[serde(default)]
    pub webcam_path: Option<String>,
    /// How the camera file lines up with the screen; unset plays it on the screen clock.
    #[serde(
        default,
        deserialize_with = "reaper_scene::deserialize_camera_sync",
        skip_serializing_if = "Option::is_none"
    )]
    pub camera_sync: Option<reaper_scene::CameraSync>,
    /// Read only: the camera's start offset written by the 2026-12 audit build. Loading
    /// folds it into `camera_sync` ([`VideoProject::fold_legacy_camera_offset`]); nothing
    /// else reads it and it is never written.
    #[serde(default, skip_serializing)]
    pub webcam_offset_ms: Option<i64>,
    /// The studio's playback file when the take has a camera (`crate::preview`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_video: Option<PreviewVideo>,
    /// Camera parts recorded after `webcam_path` that a failed join left separate; the
    /// clock map already counts them, and a background job joins them onto it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub camera_parts: Vec<String>,
    pub telemetry_path: Option<String>,
    #[serde(default)]
    pub cursor_baked_in: bool,
    #[serde(default)]
    pub audio_tracks: Vec<String>,
    #[serde(default)]
    pub first_frame_mono_us: Option<u64>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration_ms: u64,
    pub backdrop: BackdropConfig,
    pub frame: FrameStyle,
    pub trim: VideoTrimRange,
    pub zooms: Vec<ZoomKeyframe>,
    #[serde(default)]
    pub chapters: Vec<ChapterMarker>,
    #[serde(default = "default_transition")]
    pub transition: String,
    pub smooth_cursor: bool,
    pub click_ripples: bool,
    pub show_keystrokes: bool,
    pub cursor_scale: f64,
    #[serde(default = "default_cursor_style")]
    pub cursor_style: String,
    #[serde(default)]
    pub captions: Vec<CaptionCue>,
    #[serde(default)]
    pub show_captions: bool,
    #[serde(default)]
    pub caption_style: CaptionStyle,
    #[serde(default)]
    pub webcam: WebcamConfig,
    #[serde(default)]
    pub audio_mix: reaper_audio::AudioMixConfig,
    #[serde(default)]
    pub preview_audio_path: Option<String>,
    #[serde(default)]
    pub monitor_tracks: Vec<MonitorTrack>,
    #[serde(default)]
    pub monitor_switches: Vec<MonitorSwitch>,
    #[serde(default = "default_monitor_transition_ms")]
    pub monitor_transition_ms: u64,
    #[serde(default)]
    pub telemetry: Option<TelemetrySidecar>,
    /// Output format id from the studio (`"reels"`, `"youtube-4k"`, …); sets the safe area.
    #[serde(default)]
    pub format: Option<String>,
    /// Whether exports carry the "Shot on REAPER" mark; unset means on.
    #[serde(default)]
    pub watermark: Option<bool>,
    /// The oldest [`READER_VERSION`] that understands everything in this take. A build
    /// older than that may show it but never saves or exports it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub min_reader: u32,
    /// Marks on the take. Redactions replace the recording's pixels in every renderer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<VideoAnnotation>,
    /// Fields this build doesn't know, kept as they were so a save never drops what a
    /// newer build wrote.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// What this build understands of a take. A take whose `min_reader` is higher was written by
/// a newer build, with something this one can't honour (a redaction it wouldn't draw).
pub const READER_VERSION: u32 = 2;

/// The reader a take with annotations needs: older builds would export it unredacted.
pub const ANNOTATIONS_READER: u32 = 2;

fn is_zero(v: &u32) -> bool {
    *v == 0
}

impl VideoProject {
    /// The `min_reader` this take needs for what it holds.
    pub fn required_reader(&self) -> u32 {
        if self.annotations.is_empty() {
            self.min_reader
        } else {
            self.min_reader.max(ANNOTATIONS_READER)
        }
    }

    /// Refuses a take written by a newer build, before it is saved or exported.
    pub fn check_reader(&self) -> Result<(), String> {
        if self.min_reader > READER_VERSION {
            Err(NEWER_TAKE.into())
        } else {
            Ok(())
        }
    }
}

/// What a build says about a take it is too old to change.
pub const NEWER_TAKE: &str =
    "This take was saved by a newer version of Reaper. Update Reaper to edit or export it.";

/// A playback file with the screen and the camera packed side by side, both on the screen
/// clock. Rects are `[x, y, w, h]` in the file's pixels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreviewVideo {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub screen: [u32; 4],
    pub camera: [u32; 4],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", from = "ReaperProjectWire")]
#[allow(clippy::large_enum_variant)]
pub enum ReaperProject {
    Screenshot(ScreenshotProject),
    Video(VideoProject),
}

/// `ReaperProject` as stored, before older layouts are brought forward.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
#[allow(clippy::large_enum_variant)]
enum ReaperProjectWire {
    Screenshot(ScreenshotProject),
    Video(VideoProject),
}

impl From<ReaperProjectWire> for ReaperProject {
    fn from(wire: ReaperProjectWire) -> Self {
        match wire {
            ReaperProjectWire::Screenshot(s) => Self::Screenshot(s),
            ReaperProjectWire::Video(mut v) => {
                v.fold_legacy_camera_offset();
                Self::Video(v)
            }
        }
    }
}

impl VideoProject {
    /// Turns the audit build's `webcam_offset_ms` (camera start minus screen start) into a
    /// one-segment [`reaper_scene::CameraSync`]. That build kept the camera running through
    /// pauses, so only the start offset is known; a take with pauses keeps that error.
    pub fn fold_legacy_camera_offset(&mut self) {
        let Some(offset) = self.webcam_offset_ms.take() else {
            return;
        };
        if self.camera_sync.is_some() || self.webcam_path.is_none() {
            return;
        }
        let offset = offset as f64;
        let screen_ms = offset.max(0.0);
        self.camera_sync = Some(reaper_scene::CameraSync {
            version: reaper_scene::CAMERA_SYNC_VERSION,
            segments: vec![reaper_scene::CameraSegment {
                screen_ms,
                camera_ms: (-offset).max(0.0),
                duration_ms: (self.duration_ms as f64 - screen_ms).max(1.0),
            }],
            pauses: Vec::new(),
        });
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSummary {
    pub id: String,
    pub kind: ProjectKind,
    pub title: String,
    pub created_at: String,
    pub media_path: String,
    pub width: u32,
    pub height: u32,
    pub duration_ms: Option<u64>,
    pub annotation_count: usize,
    pub zoom_count: usize,
}

pub fn sanitize_filename(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err("filename must be 1..128 characters".into());
    }
    if trimmed.starts_with('.')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
    {
        return Err("invalid filename".into());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return Err("filename contains disallowed characters".into());
    }
    Ok(trimmed.to_string())
}

pub fn validate_project_id(raw: &str) -> Result<String, String> {
    let clean = sanitize_filename(raw)?;
    if clean.contains('.') {
        return Err("project id cannot contain dots".into());
    }
    Ok(clean)
}

pub fn data_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("REAPER_DATA_DIR") {
        return PathBuf::from(custom);
    }
    let base = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("reaper")
}

pub(crate) fn ensure_private_dir(dir: &Path) {
    let _ = fs::create_dir_all(dir);
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
}

pub fn media_dir() -> PathBuf {
    let dir = data_dir().join("media");
    ensure_private_dir(&dir);
    dir
}

pub fn owned_media_path(raw: &str) -> Option<PathBuf> {
    owned_media_path_in(&media_dir(), raw)
}

fn owned_media_path_in(mdir: &Path, raw: &str) -> Option<PathBuf> {
    if raw.is_empty() {
        return None;
    }
    let canon_mdir = mdir.canonicalize().ok()?;
    let canon = Path::new(raw).canonicalize().ok()?;
    (canon.starts_with(&canon_mdir) && canon.is_file()).then_some(canon)
}

/// The project a narration take's file belongs to, read from its name
/// (`<project>.vo-<id>.<webm|ogg>`), or `None` when the name is not a take's.
pub fn take_file_project(name: &str) -> Option<&str> {
    let (project, rest) = name.split_once('.')?;
    let (stem, ext) = rest.rsplit_once('.')?;
    let id = stem.strip_prefix("vo-")?;
    let well_formed = !project.is_empty()
        && !id.is_empty()
        && id.chars().all(|c| c.is_ascii_alphanumeric())
        && matches!(ext, "webm" | "ogg");
    (well_formed && validate_project_id(project).is_ok_and(|p| p == project)).then_some(project)
}

fn referenced_takes(video: &VideoProject) -> std::collections::HashSet<PathBuf> {
    video
        .audio_mix
        .voiceovers
        .iter()
        .filter_map(|v| Path::new(&v.path).canonicalize().ok())
        .collect()
}

/// What became of a take file the Studio asked to drop.
#[derive(Debug, PartialEq, Eq)]
pub enum TakeRemoval {
    Removed,
    AlreadyGone,
    StillInProject,
    NotATake,
}

/// Deletes the take file `name` from the media folder when it is one of `video`'s takes
/// that the project no longer uses.
pub fn remove_discarded_take(
    mdir: &Path,
    video: &VideoProject,
    name: &str,
) -> std::io::Result<TakeRemoval> {
    if take_file_project(name) != Some(video.id.as_str()) {
        return Ok(TakeRemoval::NotATake);
    }
    let path = mdir.join(name);
    if !path.exists() {
        return Ok(TakeRemoval::AlreadyGone);
    }
    let Some(canon) = owned_media_path_in(mdir, &path.to_string_lossy()) else {
        return Ok(TakeRemoval::NotATake);
    };
    if referenced_takes(video).contains(&canon) {
        return Ok(TakeRemoval::StillInProject);
    }
    fs::remove_file(canon)?;
    Ok(TakeRemoval::Removed)
}

/// Removes the take files of projects that no longer exist and are not being recovered
/// (no `<project>.active.json` journal). A take of a project that still exists is never
/// swept, used or not: the Studio may hold it for a retry that has not reached the
/// project yet, and deleting the project removes it. Nor is a take another project uses
/// (a duplicate keeps its original's takes after the original is deleted). Returns how
/// many went.
pub fn sweep_orphaned_takes(projects: &Path, mdir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(mdir) else {
        return 0;
    };
    let mut gone: HashMap<String, bool> = HashMap::new();
    let mut referenced: Option<std::collections::HashSet<PathBuf>> = None;
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(project) = name.to_str().and_then(take_file_project) else {
            continue;
        };
        let orphan = *gone.entry(project.to_string()).or_insert_with(|| {
            !projects.join(format!("{project}.reaper.json")).exists()
                && !mdir.join(format!("{project}.active.json")).exists()
        });
        if !orphan {
            continue;
        }
        if let Some(canon) = owned_media_path_in(mdir, &entry.path().to_string_lossy()) {
            let used = referenced.get_or_insert_with(|| collect_referenced_media(projects, ""));
            if used.contains(&canon) {
                continue;
            }
            if fs::remove_file(&canon).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

pub fn owned_voiceovers(mix: &reaper_audio::AudioMixConfig) -> reaper_audio::AudioMixConfig {
    let mut out = mix.clone();
    out.voiceovers
        .retain(|v| owned_media_path(&v.path).is_some());
    out
}

pub fn projects_dir() -> PathBuf {
    let dir = data_dir().join("projects");
    ensure_private_dir(&dir);
    dir
}

pub fn exports_dir() -> PathBuf {
    let base = dirs::video_dir().unwrap_or_else(data_dir);
    let dir = base.join("Reaper");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn screenshots_dir() -> PathBuf {
    let base = dirs::picture_dir().unwrap_or_else(data_dir);
    let dir = base.join("Screenshots");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn confine_user_file(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, String> {
    use std::os::unix::fs::MetadataExt;
    if !path.is_absolute() {
        return Err("path must be absolute".into());
    }
    let meta = fs::symlink_metadata(path).map_err(|_| "file does not exist".to_string())?;
    if !meta.file_type().is_file() {
        return Err("path is not a regular file".into());
    }
    if meta.uid() != rustix::process::getuid().as_raw() {
        return Err("file is not owned by the current user".into());
    }
    let canon = path
        .canonicalize()
        .map_err(|_| "file does not exist".to_string())?;
    let confined = roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .any(|root| canon.starts_with(&root));
    if !confined {
        return Err("path is outside allowed Reaper folders".into());
    }
    let canon_meta = fs::metadata(&canon).map_err(|_| "file does not exist".to_string())?;
    if !canon_meta.is_file() || canon_meta.ino() != meta.ino() || canon_meta.dev() != meta.dev() {
        return Err("path changed while it was being checked".into());
    }
    Ok(canon)
}

pub fn new_id(prefix: &str) -> String {
    let short = &Uuid::new_v4().simple().to_string()[..16];
    format!("{prefix}-{short}")
}

/// Deletes the telemetry a demo script wrote before `replaced_by`: only files named
/// `<project>-demo-*.kcap.json` inside the media folder, never a recording's own telemetry.
pub fn remove_replaced_demo_telemetry(
    project_id: &str,
    previous: Option<&str>,
    replaced_by: &Path,
) {
    let Some(prev) = previous.map(Path::new) else {
        return;
    };
    if prev == replaced_by {
        return;
    }
    let demo = prev.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        n.starts_with(&format!("{project_id}-demo-")) && n.ends_with(".kcap.json")
    });
    if !demo {
        return;
    }
    let (Ok(canon), Ok(mdir)) = (prev.canonicalize(), media_dir().canonicalize()) else {
        return;
    };
    if canon.starts_with(mdir) && canon.is_file() {
        let _ = fs::remove_file(canon);
    }
}

pub fn now_iso() -> String {
    Utc::now().to_rfc3339()
}

pub fn project_file(dir: &Path, id: &str) -> Result<PathBuf, std::io::Error> {
    let safe = validate_project_id(id)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    Ok(dir.join(format!("{safe}.reaper.json")))
}

#[derive(Debug)]
pub enum SaveError {
    Conflict { current: u64 },
    Io(std::io::Error),
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveError::Conflict { current } => {
                write!(f, "project revision conflict (current revision: {current})")
            }
            SaveError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for SaveError {}

impl From<std::io::Error> for SaveError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl ReaperProject {
    pub fn id(&self) -> &str {
        match self {
            ReaperProject::Screenshot(s) => &s.id,
            ReaperProject::Video(v) => &v.id,
        }
    }

    pub fn revision(&self) -> u64 {
        match self {
            ReaperProject::Screenshot(s) => s.revision,
            ReaperProject::Video(v) => v.revision,
        }
    }

    pub fn set_revision(&mut self, rev: u64) {
        match self {
            ReaperProject::Screenshot(s) => s.revision = rev,
            ReaperProject::Video(v) => v.revision = rev,
        }
    }
}

pub fn write_file_durable(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent"))?;
    fs::create_dir_all(dir)?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("project");
    let tmp = dir.join(format!(".{fname}.{}.tmp", Uuid::new_v4().simple()));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    fs::rename(&tmp, path)?;
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

fn write_revision_snapshot(dir: &Path, safe_id: &str, rev: u64, bytes: &[u8]) {
    let rev_dir = dir.join("revisions");
    let snap = rev_dir.join(format!("{safe_id}-r{rev:08}.json"));
    let _ = write_file_durable(&snap, bytes);
    let prefix = format!("{safe_id}-r");
    let Ok(entries) = fs::read_dir(&rev_dir) else {
        return;
    };
    let mut matching: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".json"))
        })
        .collect();
    matching.sort();
    if matching.len() > 20 {
        for stale in &matching[..matching.len() - 20] {
            let _ = fs::remove_file(stale);
        }
    }
}

/// A take this build is too old for is never written over, whether the newer fields come in
/// with the save or are already on disk.
fn refuse_newer(dir: &Path, safe: &str, project: &ReaperProject) -> Result<(), std::io::Error> {
    let newer =
        |p: &ReaperProject| matches!(p, ReaperProject::Video(v) if v.check_reader().is_err());
    let on_disk = || {
        let path = dir.join(format!("{safe}.reaper.json"));
        fs::read(&path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<ReaperProject>(&raw).ok())
            .is_some_and(|p| newer(&p))
    };
    if newer(project) || on_disk() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            NEWER_TAKE,
        ));
    }
    Ok(())
}

fn save_project_unlocked(
    dir: &Path,
    safe: &str,
    project: &ReaperProject,
) -> Result<PathBuf, std::io::Error> {
    refuse_newer(dir, safe, project)?;
    fs::create_dir_all(dir)?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    let mut stored = project.clone();
    if let ReaperProject::Video(ref mut v) = stored {
        if v.telemetry_path.is_some() {
            v.telemetry = None;
        }
        v.min_reader = v.required_reader();
    }
    let path = dir.join(format!("{safe}.reaper.json"));
    let body = serde_json::to_string_pretty(&stored)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    write_file_durable(&path, body.as_bytes())?;
    write_revision_snapshot(dir, safe, stored.revision(), body.as_bytes());
    Ok(path)
}

fn acquire_project_file_lock(dir: &Path, safe: &str) -> Result<File, std::io::Error> {
    let lock_dir = dir.join(".locks");
    fs::create_dir_all(&lock_dir)?;
    let _ = fs::set_permissions(&lock_dir, fs::Permissions::from_mode(0o700));
    let lock_path = lock_dir.join(format!("{safe}.lock"));
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    let _ = fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600));
    file.lock()?;
    Ok(file)
}

pub fn save_project(dir: &Path, project: &ReaperProject) -> Result<PathBuf, std::io::Error> {
    let safe = validate_project_id(project.id())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let lock = project_lock(dir, &safe);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _file_lock = acquire_project_file_lock(dir, &safe)?;
    save_project_unlocked(dir, &safe, project)
}

/// Saves `project` only when no project with its id exists; `Ok(false)` leaves the
/// existing one untouched. Crash recovery uses it so a committed take always wins.
pub fn create_project(dir: &Path, project: &ReaperProject) -> Result<bool, std::io::Error> {
    let safe = validate_project_id(project.id())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let lock = project_lock(dir, &safe);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _file_lock = acquire_project_file_lock(dir, &safe)?;
    if dir.join(format!("{safe}.reaper.json")).exists() {
        return Ok(false);
    }
    save_project_unlocked(dir, &safe, project)?;
    Ok(true)
}

pub fn save_project_cas(
    dir: &Path,
    project: &ReaperProject,
    expected_revision: Option<u64>,
) -> Result<ReaperProject, SaveError> {
    save_project_cas_with(dir, project, expected_revision, || Ok(()))
}

/// Checks the project revision before publishing its associated media under the same lock.
pub fn save_project_cas_with(
    dir: &Path,
    project: &ReaperProject,
    expected_revision: Option<u64>,
    publish_media: impl FnOnce() -> std::io::Result<()>,
) -> Result<ReaperProject, SaveError> {
    let safe = validate_project_id(project.id())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let lock = project_lock(dir, &safe);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _file_lock = acquire_project_file_lock(dir, &safe)?;
    let existing_rev = match load_project(dir, &safe) {
        Ok(p) => Some(p.revision()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(SaveError::Io(e)),
    };
    if let Some(expected) = expected_revision {
        match existing_rev {
            Some(current) if current != expected => {
                return Err(SaveError::Conflict { current });
            }
            None => {
                return Err(SaveError::Conflict { current: 0 });
            }
            _ => {}
        }
    }
    let next_rev = existing_rev.map_or_else(|| project.revision().max(1), |c| c.saturating_add(1));
    let mut next = project.clone();
    next.set_revision(next_rev);
    if let ReaperProject::Video(ref mut v) = next {
        if v.telemetry_path.is_some() {
            v.telemetry = None;
        }
    }
    publish_media()?;
    save_project_unlocked(dir, &safe, &next)?;
    Ok(next)
}

pub fn load_project_telemetry(
    dir: &Path,
    id: &str,
) -> Result<Option<TelemetrySidecar>, std::io::Error> {
    let proj = load_project(dir, id)?;
    match proj {
        ReaperProject::Screenshot(_) => Ok(None),
        ReaperProject::Video(v) => {
            if let Some(inline) = v.telemetry {
                return Ok(Some(inline));
            }
            let Some(tpath) = v.telemetry_path.as_deref().and_then(owned_media_path) else {
                return Ok(None);
            };
            let raw = fs::read_to_string(&tpath)?;
            let parsed = serde_json::from_str::<TelemetrySidecar>(&raw)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            Ok(Some(parsed))
        }
    }
}

pub fn load_project(dir: &Path, id: &str) -> Result<ReaperProject, std::io::Error> {
    let path = project_file(dir, id)?;
    let raw = fs::read_to_string(&path)?;
    serde_json::from_str(&raw).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

pub fn resolve_canvas_dims(src_w: u32, src_h: u32, aspect: Option<&str>, pad: u32) -> (u32, u32) {
    let even = |v: u32| (v.max(2) / 2) * 2;
    let short = src_w.min(src_h).clamp(1080, 2160);
    match aspect.unwrap_or("auto").trim() {
        "16:9" => (
            even((f64::from(short) * 16.0 / 9.0).round() as u32),
            even(short),
        ),
        "21:9" => (
            even((f64::from(short) * 21.0 / 9.0).round() as u32),
            even(short),
        ),
        "4:3" => (
            even((f64::from(short) * 4.0 / 3.0).round() as u32),
            even(short),
        ),
        "1:1" => (even(short), even(short)),
        "4:5" => (
            even(short),
            even((f64::from(short) * 5.0 / 4.0).round() as u32),
        ),
        "9:16" => (
            even(short),
            even((f64::from(short) * 16.0 / 9.0).round() as u32),
        ),
        _ => (
            even(src_w.saturating_add(pad.saturating_mul(2))),
            even(src_h.saturating_add(pad.saturating_mul(2))),
        ),
    }
}

/// Every media file a video project points at: recordings, derivatives, camera,
/// telemetry, voice-over takes, music and the backdrop image. Deletion only ever removes
/// the ones inside the media folder.
fn video_media_paths(v: &VideoProject) -> Vec<&str> {
    let mut paths = vec![v.video_path.as_str()];
    paths.extend(
        [
            v.proxy_path.as_deref(),
            v.peaks_path.as_deref(),
            v.poster_path.as_deref(),
            v.webcam_path.as_deref(),
            v.telemetry_path.as_deref(),
            v.preview_audio_path.as_deref(),
            v.audio_mix.music_path.as_deref(),
            v.backdrop.image_path.as_deref(),
            v.preview_video.as_ref().map(|p| p.path.as_str()),
        ]
        .into_iter()
        .flatten(),
    );
    paths.extend(v.audio_mix.voiceovers.iter().map(|vo| vo.path.as_str()));
    paths.extend(v.camera_parts.iter().map(String::as_str));
    for track in &v.monitor_tracks {
        paths.push(&track.video_path);
        paths.extend(track.proxy_path.as_deref());
    }
    paths
}

fn collect_referenced_media(dir: &Path, skip_id: &str) -> std::collections::HashSet<PathBuf> {
    let mut refs = std::collections::HashSet::new();
    for proj in list_projects_full(dir) {
        if proj.id() == skip_id {
            continue;
        }
        let paths = match &proj {
            ReaperProject::Video(v) => video_media_paths(v),
            ReaperProject::Screenshot(s) => vec![s.image_path.as_str()],
        };
        for raw in paths.into_iter().filter(|p| !p.is_empty()) {
            if let Ok(canon) = Path::new(raw).canonicalize() {
                refs.insert(canon);
            }
        }
    }
    refs
}

fn remove_owned_media_path_if_unused(
    mdir: &Path,
    raw: &str,
    referenced: &std::collections::HashSet<PathBuf>,
) {
    if raw.is_empty() {
        return;
    }
    let Ok(canon_mdir) = mdir.canonicalize() else {
        return;
    };
    let candidate = Path::new(raw);
    if let Ok(canon) = candidate.canonicalize() {
        if canon.starts_with(&canon_mdir) && canon.is_file() && !referenced.contains(&canon) {
            let _ = fs::remove_file(canon);
        }
    }
}

pub fn delete_project(dir: &Path, id: &str) -> Result<(), std::io::Error> {
    delete_project_in(dir, &media_dir(), id)?;
    remove_project_frames(&std::env::temp_dir(), id);
    Ok(())
}

/// Removes the frames `export::extract_source_frame` wrote for project `id`
/// (`reaper-frame-{id}-{ms}-{uuid}.png`), and only those.
fn remove_project_frames(tmp: &Path, id: &str) {
    let prefix = format!("reaper-frame-{id}-");
    let Ok(entries) = fs::read_dir(tmp) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(rest) = name.to_str().and_then(|n| n.strip_prefix(&prefix)) else {
            continue;
        };
        let ours = rest
            .strip_suffix(".png")
            .and_then(|r| r.split_once('-'))
            .is_some_and(|(ms, uuid)| {
                !ms.is_empty()
                    && ms.bytes().all(|b| b.is_ascii_digit())
                    && uuid.len() == 32
                    && uuid.bytes().all(|b| b.is_ascii_hexdigit())
            });
        if ours {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn delete_project_in(dir: &Path, mdir: &Path, id: &str) -> Result<(), std::io::Error> {
    let safe = validate_project_id(id)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let lock = project_lock(dir, &safe);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _file_lock = acquire_project_file_lock(dir, &safe)?;
    let path = dir.join(format!("{safe}.reaper.json"));
    let existing = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<ReaperProject>(&raw).ok());
    if path.exists() {
        fs::remove_file(path)?;
    }
    let rev_dir = dir.join("revisions");
    let prefix = format!("{safe}-r");
    if let Ok(entries) = fs::read_dir(&rev_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".json"))
            {
                let _ = fs::remove_file(p);
            }
        }
    }
    if let Some(proj) = existing {
        let referenced = collect_referenced_media(dir, &safe);
        remove_owned_media_path_if_unused(
            mdir,
            &mdir
                .join(format!("{safe}.contact-sheet.png"))
                .to_string_lossy(),
            &referenced,
        );
        match proj {
            ReaperProject::Video(v) => {
                remove_owned_media_path_if_unused(
                    mdir,
                    &mdir.join(format!("{safe}.peaks.json")).to_string_lossy(),
                    &referenced,
                );
                for p in video_media_paths(&v) {
                    remove_owned_media_path_if_unused(mdir, p, &referenced);
                }
                if let Ok(entries) = fs::read_dir(mdir) {
                    for entry in entries.flatten() {
                        let name = entry.file_name();
                        if name.to_str().and_then(take_file_project) == Some(safe.as_str()) {
                            remove_owned_media_path_if_unused(
                                mdir,
                                &entry.path().to_string_lossy(),
                                &referenced,
                            );
                        }
                    }
                }
            }
            ReaperProject::Screenshot(s) => {
                remove_owned_media_path_if_unused(mdir, &s.image_path, &referenced);
            }
        }
    }
    Ok(())
}

pub fn list_projects_full(dir: &Path) -> Vec<ReaperProject> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".reaper.json"))
        {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&p) else {
            continue;
        };
        if let Ok(proj) = serde_json::from_str::<ReaperProject>(&raw) {
            items.push(proj);
        }
    }
    items.sort_by(|a, b| {
        let ca = match a {
            ReaperProject::Screenshot(s) => &s.created_at,
            ReaperProject::Video(v) => &v.created_at,
        };
        let cb = match b {
            ReaperProject::Screenshot(s) => &s.created_at,
            ReaperProject::Video(v) => &v.created_at,
        };
        cb.cmp(ca)
    });
    items
}

pub fn list_projects(dir: &Path) -> Vec<ProjectSummary> {
    list_projects_full(dir)
        .into_iter()
        .map(|proj| match proj {
            ReaperProject::Screenshot(s) => ProjectSummary {
                id: s.id,
                kind: ProjectKind::Screenshot,
                title: s.title,
                created_at: s.created_at,
                media_path: s.image_path,
                width: s.width,
                height: s.height,
                duration_ms: None,
                annotation_count: s.annotations.len(),
                zoom_count: 0,
            },
            ReaperProject::Video(v) => ProjectSummary {
                id: v.id,
                kind: ProjectKind::Video,
                title: v.title,
                created_at: v.created_at,
                media_path: v.video_path,
                width: v.width,
                height: v.height,
                duration_ms: Some(v.duration_ms),
                annotation_count: 0,
                zoom_count: v.zooms.len(),
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confine_user_file_rejects_traversal_symlinks_and_non_regular_files() {
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let base = Scratch(std::env::temp_dir().join(new_id("reaper-confine-test")));
        let root = base.0.join("root");
        let outside = base.0.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let inside = root.join("frame.png");
        let secret = outside.join("secret.png");
        fs::write(&inside, b"png").unwrap();
        fs::write(&secret, b"png").unwrap();
        let roots = vec![root.clone()];

        assert_eq!(
            confine_user_file(&inside, &roots).unwrap(),
            inside.canonicalize().unwrap()
        );
        assert!(confine_user_file(Path::new("frame.png"), &roots).is_err());
        assert!(confine_user_file(&root.join("../outside/secret.png"), &roots).is_err());
        assert!(confine_user_file(&secret, &roots).is_err());
        assert!(confine_user_file(&root.join("missing.png"), &roots).is_err());
        assert!(confine_user_file(&root, &roots).is_err());

        let link = root.join("link.png");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        assert!(confine_user_file(&link, &roots).is_err());
        let inner_link = root.join("inner-link.png");
        std::os::unix::fs::symlink(&inside, &inner_link).unwrap();
        assert!(confine_user_file(&inner_link, &roots).is_err());

        let dir_link = root.join("escape");
        std::os::unix::fs::symlink(&outside, &dir_link).unwrap();
        assert!(confine_user_file(&dir_link.join("secret.png"), &roots).is_err());
        assert!(confine_user_file(Path::new("/dev/null"), &[PathBuf::from("/dev")]).is_err());
    }

    #[test]
    fn monitor_track_offset_round_trips_and_defaults_for_legacy_projects() -> serde_json::Result<()>
    {
        let mut track: MonitorTrack = serde_json::from_value(serde_json::json!({
            "name": "DP-1", "x": 1920, "y": 0, "width": 1920, "height": 1080,
            "video_path": "second.mp4"
        }))?;
        assert_eq!(track.first_frame_offset_ms, None);
        track.first_frame_offset_ms = Some(250);
        let decoded: MonitorTrack = serde_json::from_value(serde_json::to_value(&track)?)?;
        assert_eq!(decoded, track);
        Ok(())
    }

    #[test]
    fn owned_media_path_rejects_files_outside_media_dir() {
        let root = std::env::temp_dir().join(format!("reaper-owned-{}", Uuid::new_v4()));
        let mdir = root.join("media");
        fs::create_dir_all(&mdir).unwrap();
        let inside = mdir.join("a.peaks.json");
        let outside = root.join("secret.txt");
        fs::write(&inside, "[]").unwrap();
        fs::write(&outside, "secret").unwrap();
        let sneaky = mdir.join("..").join("secret.txt");
        assert!(owned_media_path_in(&mdir, inside.to_str().unwrap()).is_some());
        assert!(owned_media_path_in(&mdir, outside.to_str().unwrap()).is_none());
        assert!(owned_media_path_in(&mdir, sneaky.to_str().unwrap()).is_none());
        assert!(owned_media_path_in(&mdir, "").is_none());
        assert!(owned_media_path_in(&mdir, mdir.to_str().unwrap()).is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn roundtrip_screenshot_project_preserves_editable_annotations() {
        let tmp = std::env::temp_dir().join(format!("reaper-proj-test-{}", Uuid::new_v4()));
        let shot = ReaperProject::Screenshot(ScreenshotProject {
            id: "shot-1".into(),
            revision: 0,
            title: "Launch Hero".into(),
            created_at: now_iso(),
            image_path: "/tmp/hero.png".into(),
            picture_path: None,
            ocr_text: None,
            width: 1920,
            height: 1080,
            backdrop: BackdropConfig::default(),
            frame: FrameStyle::default(),
            annotations: vec![AnnotationItem {
                id: "ann-1".into(),
                kind: "arrow".into(),
                x1: 0.2,
                y1: 0.3,
                x2: 0.6,
                y2: 0.5,
                color: "#3b82f6".into(),
                stroke_width: 4.0,
                text: None,
                step_number: None,
                points: Some(vec![
                    AnnotationPoint { x: 0.2, y: 0.3 },
                    AnnotationPoint { x: 0.6, y: 0.5 },
                ]),
                redact_style: Some("solid".into()),
                font: None,
                pill: None,
            }],
            crop: None,
            baked_redactions: false,
        });
        save_project(&tmp, &shot).unwrap();
        let loaded = load_project(&tmp, "shot-1").unwrap();
        let list = list_projects(&tmp);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].annotation_count, 1);
        assert!(matches!(
            loaded,
            ReaperProject::Screenshot(ref s) if s.annotations[0].kind == "arrow"
        ));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn save_project_cas_enforces_revision_and_prunes_snapshots() {
        let tmp = std::env::temp_dir().join(format!("reaper-cas-test-{}", Uuid::new_v4()));
        let shot = ReaperProject::Screenshot(ScreenshotProject {
            id: "shot-cas".into(),
            revision: 0,
            title: "v1".into(),
            created_at: now_iso(),
            image_path: "/tmp/hero.png".into(),
            picture_path: None,
            ocr_text: None,
            width: 1280,
            height: 720,
            backdrop: BackdropConfig::default(),
            frame: FrameStyle::default(),
            annotations: vec![],
            crop: None,
            baked_redactions: false,
        });
        let saved1 = save_project_cas(&tmp, &shot, None).unwrap();
        assert_eq!(saved1.revision(), 1);
        let conflict = save_project_cas(&tmp, &saved1, Some(0));
        assert!(matches!(conflict, Err(SaveError::Conflict { current: 1 })));
        let mut cur = saved1;
        for _ in 0..24 {
            cur = save_project_cas(&tmp, &cur, Some(cur.revision())).unwrap();
        }
        assert_eq!(cur.revision(), 25);
        let snaps: Vec<_> = fs::read_dir(tmp.join("revisions"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(snaps.len(), 20);

        delete_project(&tmp, "shot-cas").unwrap();
        let resurrect = save_project_cas(&tmp, &cur, Some(cur.revision()));
        assert!(matches!(resurrect, Err(SaveError::Conflict { current: 0 })));
        assert!(load_project(&tmp, "shot-cas").is_err());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn save_project_cas_serializes_concurrent_writers() {
        let tmp = std::env::temp_dir().join(format!("reaper-cas-race-{}", Uuid::new_v4()));
        let shot = ReaperProject::Screenshot(ScreenshotProject {
            id: "shot-race".into(),
            revision: 0,
            title: "v1".into(),
            created_at: now_iso(),
            image_path: "/tmp/hero.png".into(),
            picture_path: None,
            ocr_text: None,
            width: 1280,
            height: 720,
            backdrop: BackdropConfig::default(),
            frame: FrameStyle::default(),
            annotations: vec![],
            crop: None,
            baked_redactions: false,
        });
        let saved = save_project_cas(&tmp, &shot, None).unwrap();
        let mut handles = Vec::new();
        for _ in 0..8 {
            let dir = tmp.clone();
            let s = saved.clone();
            handles.push(std::thread::spawn(move || {
                save_project_cas(&dir, &s, Some(1)).is_ok()
            }));
        }
        let wins = handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .filter(|&ok| ok)
            .count();
        assert_eq!(wins, 1);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sanitize_filename_blocks_path_traversal_and_special_chars() {
        assert_eq!(
            sanitize_filename("shot-abc123.png").unwrap(),
            "shot-abc123.png"
        );
        assert!(sanitize_filename("../.bashrc").is_err());
        assert!(sanitize_filename("/etc/passwd").is_err());
        assert!(sanitize_filename("sub/file.png").is_err());
        assert!(sanitize_filename("..").is_err());
        assert!(sanitize_filename(".hidden").is_err());
        assert!(sanitize_filename("bad file.png").is_err());
        assert!(validate_project_id("vid-12345").is_ok());
        assert!(validate_project_id("../escape").is_err());
        assert!(validate_project_id("vid.evil").is_err());
    }

    #[test]
    fn resolve_canvas_dims_returns_standard_aspect_canvases() {
        assert_eq!(
            resolve_canvas_dims(1920, 1080, Some("16:9"), 96),
            (1920, 1080)
        );
        assert_eq!(
            resolve_canvas_dims(1920, 1080, Some("1:1"), 96),
            (1080, 1080)
        );
        assert_eq!(
            resolve_canvas_dims(1920, 1080, Some("4:5"), 96),
            (1080, 1350)
        );
        assert_eq!(
            resolve_canvas_dims(1920, 1080, Some("9:16"), 96),
            (1080, 1920)
        );
        assert_eq!(resolve_canvas_dims(1920, 1080, None, 64), (2048, 1208));
    }

    #[test]
    fn deleting_a_project_removes_only_its_own_frames() {
        let tmp = std::env::temp_dir().join(format!("reaper-frames-{}", Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();
        let hex = "0123456789abcdef0123456789abcdef";
        let names = [
            format!("reaper-frame-vid-a-1500-{hex}.png"),
            format!("reaper-frame-vid-a-x-1500-{hex}.png"),
            format!("reaper-frame-vid-ab-1500-{hex}.png"),
            "reaper-frame-vid-a-notes.txt".to_string(),
        ];
        for n in &names {
            fs::write(tmp.join(n), b"x").unwrap();
        }
        remove_project_frames(&tmp, "vid-a");
        let left: Vec<bool> = names.iter().map(|n| tmp.join(n).exists()).collect();
        let _ = fs::remove_dir_all(&tmp);
        assert_eq!(left, [false, true, true, true]);
    }

    #[test]
    fn delete_project_removes_takes_and_backdrop_but_keeps_shared_media() {
        let root = std::env::temp_dir().join(format!("reaper-del-media-{}", Uuid::new_v4()));
        let (pdir, mdir) = (root.join("projects"), root.join("media"));
        fs::create_dir_all(&pdir).unwrap();
        fs::create_dir_all(&mdir).unwrap();
        let file = |name: &str| {
            let p = mdir.join(name);
            fs::write(&p, b"x").unwrap();
            p.to_string_lossy().into_owned()
        };
        let (video, take, own, shared) = (
            file("a.mp4"),
            file("a.vo-1.wav"),
            file("a.backdrop.png"),
            file("shared.png"),
        );
        let outside = root.join("music.mp3");
        fs::write(&outside, b"x").unwrap();
        let project = |id: &str, video: &str, backdrop: &str, take: Option<&str>| {
            let raw = serde_json::json!({
                "kind": "video", "id": id, "revision": 0, "title": id,
                "created_at": "2026-12-03T00:00:00Z", "video_path": video,
                "telemetry_path": null, "width": 640, "height": 360, "fps": 30,
                "duration_ms": 1000,
                "backdrop": {"kind": "image", "preset_id": "custom", "color_a": "#000000",
                    "color_b": "#000000", "color_c": "#000000", "angle": 0, "image_path": backdrop},
                "frame": {"padding": 0.0, "radius": 0.0, "shadow": 0.0, "inset": 0.0,
                    "aspect": "auto", "browser_bar": false},
                "trim": {"start_ms": 0, "end_ms": 1000, "cuts": [], "speed": 1.0},
                "audio_mix": {"source_gain": 1.0, "denoise": false, "normalize_lufs": false,
                    "music_path": outside, "music_gain": 0.5, "auto_duck_music": false,
                    "voiceovers": take.map(|t| vec![serde_json::json!({"id": "vo-1", "path": t,
                        "start_ms": 0, "duration_ms": 500, "gain": 1.0})]).unwrap_or_default()},
                "zooms": [], "smooth_cursor": false, "click_ripples": false,
                "show_keystrokes": false, "cursor_scale": 1.0, "cursor_baked_in": true,
                "webcam": {"enabled": false}, "audio_tracks": []
            });
            serde_json::from_value::<ReaperProject>(raw).unwrap()
        };
        save_project(&pdir, &project("vid-a", &video, &own, Some(&take))).unwrap();
        let ReaperProject::Video(mut a) = load_project(&pdir, "vid-a").unwrap() else {
            unreachable!()
        };
        a.audio_mix.music_path = Some(shared.clone());
        save_project(&pdir, &ReaperProject::Video(a)).unwrap();
        save_project(&pdir, &project("vid-b", &file("b.mp4"), &shared, None)).unwrap();

        delete_project_in(&pdir, &mdir, "vid-a").unwrap();
        assert!(!Path::new(&video).exists());
        assert!(!Path::new(&take).exists(), "voice-over take removed");
        assert!(!Path::new(&own).exists(), "backdrop image removed");
        assert!(Path::new(&shared).exists(), "vid-b still uses it");
        assert!(
            outside.exists(),
            "files outside the media folder are never touched"
        );
        let _ = fs::remove_dir_all(&root);
    }

    fn minimal_video(id: &str, extra: serde_json::Value) -> serde_json::Value {
        let mut raw = serde_json::json!({
            "kind": "video", "id": id, "revision": 0, "title": id,
            "created_at": "2026-12-03T00:00:00Z", "video_path": "/nowhere.mp4",
            "telemetry_path": null, "width": 640, "height": 360, "fps": 30,
            "duration_ms": 1000,
            "backdrop": {"kind": "gradient", "preset_id": "x", "color_a": "#000000",
                "color_b": "#000000", "color_c": "#000000", "angle": 0},
            "frame": {"padding": 0.0, "radius": 0.0, "shadow": 0.0, "inset": 0.0,
                "aspect": "auto", "browser_bar": false},
            "trim": {"start_ms": 0, "end_ms": 1000, "cuts": [], "speed": 1.0},
            "zooms": [], "smooth_cursor": false, "click_ripples": false,
            "show_keystrokes": false, "cursor_scale": 1.0
        });
        if let (Some(obj), Some(more)) = (raw.as_object_mut(), extra.as_object()) {
            obj.extend(more.clone());
        }
        raw
    }

    #[test]
    fn a_save_keeps_fields_a_newer_build_wrote() {
        let root = std::env::temp_dir().join(format!("reaper-extra-{}", Uuid::new_v4()));
        let future = serde_json::json!({
            "annotations": [{"id": "r1", "kind": "blur", "x1": 0.1, "y1": 0.1, "x2": 0.4,
                "y2": 0.3, "color": "#000", "stroke_width": 0, "start_ms": 0, "end_ms": 900,
                "anchor": "screen", "redact_style": "solid"}],
            "a_field_from_2030": {"nested": [1, 2, {"deep": true}]},
        });
        let project: ReaperProject =
            serde_json::from_value(minimal_video("vid-x", future.clone())).unwrap();
        save_project(&root, &project).unwrap();
        let ReaperProject::Video(mut v) = load_project(&root, "vid-x").unwrap() else {
            unreachable!()
        };
        assert!(
            !v.extra.contains_key("kind"),
            "the tag is not an unknown field"
        );
        v.title = "renamed".into();
        save_project(&root, &ReaperProject::Video(v)).unwrap();
        let stored: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join("vid-x.reaper.json")).unwrap()).unwrap();
        assert_eq!(stored["title"], "renamed");
        let (got, want) = (&stored["annotations"][0], &future["annotations"][0]);
        for key in [
            "id",
            "kind",
            "x1",
            "y2",
            "start_ms",
            "end_ms",
            "anchor",
            "redact_style",
        ] {
            assert_eq!(got[key], want[key], "annotation {key}");
        }
        assert_eq!(
            stored["min_reader"], ANNOTATIONS_READER,
            "a take with marks needs this build"
        );
        assert_eq!(stored["a_field_from_2030"], future["a_field_from_2030"]);
        assert_eq!(stored["kind"], "video");
        let text = fs::read_to_string(root.join("vid-x.reaper.json")).unwrap();
        assert_eq!(text.matches("\"kind\": \"video\"").count(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_take_from_a_newer_build_is_never_saved_or_exported_here() {
        let root = std::env::temp_dir().join(format!("reaper-newer-{}", Uuid::new_v4()));
        let newer = serde_json::json!({ "min_reader": READER_VERSION + 1 });
        let project: ReaperProject = serde_json::from_value(minimal_video("vid-n", newer)).unwrap();
        let err = save_project(&root, &project).unwrap_err();
        assert_eq!(err.to_string(), NEWER_TAKE);
        assert!(!root.join("vid-n.reaper.json").exists());

        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("vid-n.reaper.json"),
            serde_json::to_vec(&minimal_video(
                "vid-n",
                serde_json::json!({ "min_reader": READER_VERSION + 1 }),
            ))
            .unwrap(),
        )
        .unwrap();
        let stripped: ReaperProject =
            serde_json::from_value(minimal_video("vid-n", serde_json::json!({}))).unwrap();
        assert!(
            save_project(&root, &stripped).is_err(),
            "the copy on disk is newer"
        );

        let ReaperProject::Video(v) = project else {
            unreachable!()
        };
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let opts = crate::export::ExportOptions {
            preset: crate::export::ExportPreset::Sharp,
            fps: 30,
            max_height: None,
            max_size_mb: None,
            output_name: None,
            canvas_height: None,
            video_bitrate: None,
            watermark: None,
        };
        let failure = crate::export::export_video_checked(&v, &opts, true, &cancel, |_| {})
            .err()
            .map(|e| e.message());
        assert_eq!(failure.as_deref(), Some(NEWER_TAKE));
        let current: ReaperProject = serde_json::from_value(minimal_video(
            "vid-c",
            serde_json::json!({ "min_reader": READER_VERSION }),
        ))
        .unwrap();
        assert!(save_project(&root, &current).is_ok());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn discarded_and_orphaned_take_files_go_and_used_ones_stay() {
        let root = std::env::temp_dir().join(format!("reaper-takes-{}", Uuid::new_v4()));
        let (pdir, mdir) = (root.join("projects"), root.join("media"));
        fs::create_dir_all(&pdir).unwrap();
        fs::create_dir_all(&mdir).unwrap();
        let file = |name: &str| {
            let p = mdir.join(name);
            fs::write(&p, b"take").unwrap();
            p
        };
        let used = file("rec-1.vo-aaa111.webm");
        file("rec-1.vo-bbb222.webm");
        let stale = file("rec-1.vo-ccc333.ogg");
        let fresh = file("rec-1.vo-ddd444.webm");
        let lost = file("rec-gone.vo-eee555.webm");
        let peaks = file("rec-1.peaks.json");
        let video: VideoProject = serde_json::from_value(serde_json::json!({
            "backdrop": serde_json::to_value(BackdropConfig::default()).unwrap(),
            "frame": serde_json::to_value(FrameStyle::default()).unwrap(),
            "id": "rec-1", "title": "t", "created_at": "2026-12-03T00:00:00Z",
            "video_path": "/nonexistent.mp4", "width": 320, "height": 180, "fps": 30,
            "duration_ms": 1000, "trim": {"start_ms": 0, "end_ms": 1000, "cuts": [], "speed": 1.0},
            "zooms": [],
            "smooth_cursor": false, "click_ripples": false, "show_keystrokes": false,
            "cursor_scale": 1.0, "cursor_baked_in": true, "watermark": false,
            "audio_mix": {"voiceovers": [{"id": "vo-1", "path": used.to_string_lossy(), "start_ms": 0}]}
        }))
        .unwrap();
        save_project_cas(&pdir, &ReaperProject::Video(video.clone()), None).unwrap();
        let drop = |name: &str| remove_discarded_take(&mdir, &video, name).unwrap();
        assert_eq!(drop("rec-1.vo-aaa111.webm"), TakeRemoval::StillInProject);
        assert_eq!(drop("rec-1.vo-bbb222.webm"), TakeRemoval::Removed);
        assert_eq!(drop("rec-1.vo-bbb222.webm"), TakeRemoval::AlreadyGone);
        for not_ours in [
            "rec-1.peaks.json",
            "rec-gone.vo-eee555.webm",
            "../rec-1.vo-aaa111.webm",
            "rec-1.vo-a/b.webm",
        ] {
            assert_eq!(drop(not_ours), TakeRemoval::NotATake, "{not_ours}");
        }
        let recovering = file("rec-live.vo-fff666.webm");
        fs::write(mdir.join("rec-live.active.json"), b"{}").unwrap();
        let month_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 86_400);
        File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(month_ago)
            .unwrap();
        assert_eq!(sweep_orphaned_takes(&pdir, &mdir), 1);
        assert!(!lost.exists(), "its project is gone");
        assert!(used.exists() && fresh.exists() && peaks.exists());
        assert!(
            stale.exists(),
            "a take of a live project may still be awaiting a retry"
        );
        assert!(
            recovering.exists(),
            "a journalled take is still being recovered"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_take_another_project_uses_outlives_the_project_it_was_recorded_for() {
        let root = std::env::temp_dir().join(format!("reaper-dup-takes-{}", Uuid::new_v4()));
        let (pdir, mdir) = (root.join("projects"), root.join("media"));
        fs::create_dir_all(&pdir).unwrap();
        fs::create_dir_all(&mdir).unwrap();
        let shared = mdir.join("rec-orig.vo-aaa111.webm");
        let unused = mdir.join("rec-orig.vo-bbb222.webm");
        fs::write(&shared, b"take").unwrap();
        fs::write(&unused, b"take").unwrap();
        let copy: VideoProject = serde_json::from_value(serde_json::json!({
            "backdrop": serde_json::to_value(BackdropConfig::default()).unwrap(),
            "frame": serde_json::to_value(FrameStyle::default()).unwrap(),
            "id": "rec-copy", "title": "t copy", "created_at": "2026-12-05T00:00:00Z",
            "video_path": "/nonexistent.mp4", "width": 320, "height": 180, "fps": 30,
            "duration_ms": 1000, "trim": {"start_ms": 0, "end_ms": 1000, "cuts": [], "speed": 1.0},
            "zooms": [],
            "smooth_cursor": false, "click_ripples": false, "show_keystrokes": false,
            "cursor_scale": 1.0, "cursor_baked_in": true, "watermark": false,
            "audio_mix": {"voiceovers": [{"id": "vo-1", "path": shared.to_string_lossy(), "start_ms": 0}]}
        }))
        .unwrap();
        save_project_cas(&pdir, &ReaperProject::Video(copy), None).unwrap();
        assert_eq!(sweep_orphaned_takes(&pdir, &mdir), 1);
        assert!(shared.exists(), "the duplicate still plays it");
        assert!(!unused.exists(), "nothing uses it and its project is gone");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_project_removes_manifest_and_revision_snapshots() {
        let tmp = std::env::temp_dir().join(format!("reaper-del-{}", Uuid::new_v4()));
        let shot = ReaperProject::Screenshot(ScreenshotProject {
            id: "shot-del-1".into(),
            revision: 0,
            title: "bye".into(),
            created_at: now_iso(),
            image_path: "/tmp/non-owned-file.png".into(),
            picture_path: None,
            ocr_text: None,
            width: 800,
            height: 600,
            backdrop: BackdropConfig::default(),
            frame: FrameStyle::default(),
            annotations: vec![],
            crop: None,
            baked_redactions: false,
        });
        save_project_cas(&tmp, &shot, None).unwrap();
        let snap = tmp.join("revisions/shot-del-1-r00000001.json");
        assert!(snap.exists());
        delete_project(&tmp, "shot-del-1").unwrap();
        assert!(!tmp.join("shot-del-1.reaper.json").exists());
        assert!(!snap.exists());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn export_captions_srt_and_vtt_map_through_edl_cuts_and_ramps() {
        let edl = reaper_audio::EditDecisionList::build_with_ramps(
            1_000,
            10_000,
            &[[3_000, 4_000]],
            1.0,
            &[SpeedRamp {
                id: "r1".into(),
                start_ms: 4_000,
                end_ms: 8_000,
                speed: 2.0,
            }],
        );
        let cues = vec![
            CaptionCue {
                id: "c1".into(),
                start_ms: 1_500,
                end_ms: 2_500,
                text: "Hello world".into(),
                words: vec![],
            },
            CaptionCue {
                id: "c-cut".into(),
                start_ms: 3_100,
                end_ms: 3_900,
                text: "Removed pause".into(),
                words: vec![],
            },
            CaptionCue {
                id: "c2".into(),
                start_ms: 4_000,
                end_ms: 6_000,
                text: "Fast section".into(),
                words: vec![],
            },
        ];
        let srt = export_captions_srt(&cues, &edl);
        assert!(srt.contains("1\n00:00:00,500 --> 00:00:01,500\nHello world\n"));
        assert!(!srt.contains("Removed pause"));
        assert!(srt.contains("2\n00:00:02,000 --> 00:00:03,000\nFast section\n"));

        let vtt = export_captions_vtt(&cues, &edl);
        assert!(vtt.starts_with("WEBVTT\n\n"));
        assert!(vtt.contains("00:00:00.500 --> 00:00:01.500\nHello world\n"));
        assert!(vtt.contains("00:00:02.000 --> 00:00:03.000\nFast section\n"));
    }

    fn cue(id: &str, start_ms: u64, end_ms: u64, text: &str) -> CaptionCue {
        CaptionCue {
            id: id.into(),
            start_ms,
            end_ms,
            text: text.into(),
            words: vec![],
        }
    }

    #[test]
    fn export_captions_keep_cues_parseable_ordered_and_escaped() {
        let edl = reaper_audio::EditDecisionList::build_with_ramps(0, 10_000, &[], 1.0, &[]);
        let cues = vec![
            cue("late", 5_000, 6_000, "Second <b>&</b>"),
            cue("early", 1_000, 2_000, "First\r\n\n\n  line two  "),
            cue("arrow", 3_000, 4_000, "a --> b"),
            cue("blank", 7_000, 8_000, " \n "),
            cue("zero", 8_000, 8_000, "zero length"),
        ];
        let srt = export_captions_srt(&cues, &edl);
        assert!(srt.starts_with("1\n00:00:01,000 --> 00:00:02,000\nFirst\nline two\n\n2\n"));
        assert!(srt.contains("2\n00:00:03,000 --> 00:00:04,000\na -> b\n\n"));
        assert!(srt.contains("3\n00:00:05,000 --> 00:00:06,000\nSecond <b>&</b>\n\n"));
        assert!(!srt.contains("zero length"));
        assert_eq!(srt.matches(" --> ").count(), 3);

        let vtt = export_captions_vtt(&cues, &edl);
        assert!(vtt.contains("Second &lt;b&gt;&amp;&lt;/b&gt;\n"));
        assert!(!vtt.contains("\n\n\n"));
    }

    #[test]
    fn export_captions_drop_cues_inside_cuts_and_clip_cues_spanning_them() {
        let edl = reaper_audio::EditDecisionList::build_with_ramps(
            0,
            10_000,
            &[[2_000, 4_000]],
            1.0,
            &[],
        );
        let cues = vec![
            cue("inside", 2_200, 3_800, "gone"),
            cue("span", 1_500, 4_500, "spans the cut"),
        ];
        let srt = export_captions_srt(&cues, &edl);
        assert_eq!(srt, "1\n00:00:01,500 --> 00:00:02,500\nspans the cut\n\n");
    }
}
