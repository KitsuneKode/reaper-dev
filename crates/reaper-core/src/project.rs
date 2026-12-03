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
pub struct FrameStyle {
    pub padding: f64,
    pub radius: f64,
    pub shadow: f64,
    pub inset: f64,
    pub aspect: String,
    pub browser_bar: bool,
    #[serde(default)]
    pub tilt: f64,
    /// `"follow"` crops a window of the recording that tracks the cursor and zooms;
    /// anything else fits the whole recording inside the canvas.
    #[serde(default)]
    pub reframe: String,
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
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MonitorTrack {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub video_path: String,
    #[serde(default)]
    pub proxy_path: Option<String>,
    #[serde(default)]
    pub first_frame_offset_ms: Option<i64>,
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
#[allow(clippy::large_enum_variant)]
pub enum ReaperProject {
    Screenshot(ScreenshotProject),
    Video(VideoProject),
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

fn ensure_private_dir(dir: &Path) {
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

/// Removes take files nothing can use: those of projects that no longer exist, and those
/// their project has not used for `unused_for` (long enough that no pending save or undo
/// still points at them). Returns how many went.
pub fn sweep_orphaned_takes(
    projects: &Path,
    mdir: &Path,
    unused_for: std::time::Duration,
) -> usize {
    let Ok(entries) = fs::read_dir(mdir) else {
        return 0;
    };
    let mut in_use: HashMap<String, Option<std::collections::HashSet<PathBuf>>> = HashMap::new();
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(project) = name.to_str().and_then(take_file_project) else {
            continue;
        };
        let refs = in_use.entry(project.to_string()).or_insert_with(|| {
            let manifest = projects.join(format!("{project}.reaper.json"));
            manifest.exists().then(|| match load_project(projects, project) {
                Ok(ReaperProject::Video(v)) => referenced_takes(&v),
                _ => std::collections::HashSet::new(),
            })
        });
        let Some(canon) = owned_media_path_in(mdir, &entry.path().to_string_lossy()) else {
            continue;
        };
        let orphan = match refs {
            None => true,
            Some(refs) => {
                !refs.contains(&canon)
                    && entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age >= unused_for)
            }
        };
        if orphan && fs::remove_file(&canon).is_ok() {
            removed += 1;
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
    let short = &Uuid::new_v4().simple().to_string()[..10];
    format!("{prefix}-{short}")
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

fn save_project_unlocked(
    dir: &Path,
    safe: &str,
    project: &ReaperProject,
) -> Result<PathBuf, std::io::Error> {
    fs::create_dir_all(dir)?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    let mut stored = project.clone();
    if let ReaperProject::Video(ref mut v) = stored {
        if v.telemetry_path.is_some() {
            v.telemetry = None;
        }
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

pub fn save_project_cas(
    dir: &Path,
    project: &ReaperProject,
    expected_revision: Option<u64>,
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
    match aspect.unwrap_or("auto").trim() {
        "16:9" => (1920, 1080),
        "1:1" => (1080, 1080),
        "4:5" => (1080, 1350),
        "9:16" => (1080, 1920),
        _ => (
            even(src_w.saturating_add(pad.saturating_mul(2))),
            even(src_h.saturating_add(pad.saturating_mul(2))),
        ),
    }
}

fn remove_owned_media_path(mdir: &Path, raw: &str) {
    if raw.is_empty() {
        return;
    }
    let Ok(canon_mdir) = mdir.canonicalize() else {
        return;
    };
    let candidate = Path::new(raw);
    if let Ok(canon) = candidate.canonicalize() {
        if canon.starts_with(&canon_mdir) && canon.is_file() {
            let _ = fs::remove_file(canon);
        }
    }
}

pub fn delete_project(dir: &Path, id: &str) -> Result<(), std::io::Error> {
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
        let mdir = media_dir();
        match proj {
            ReaperProject::Video(v) => {
                remove_owned_media_path(&mdir, &v.video_path);
                remove_owned_media_path(
                    &mdir,
                    &mdir.join(format!("{safe}.peaks.json")).to_string_lossy(),
                );
                for p in [
                    v.proxy_path.as_deref(),
                    v.peaks_path.as_deref(),
                    v.poster_path.as_deref(),
                    v.webcam_path.as_deref(),
                    v.telemetry_path.as_deref(),
                    v.preview_audio_path.as_deref(),
                ]
                .into_iter()
                .flatten()
                {
                    remove_owned_media_path(&mdir, p);
                }
                for take in &v.audio_mix.voiceovers {
                    remove_owned_media_path(&mdir, &take.path);
                }
                if let Ok(entries) = fs::read_dir(&mdir) {
                    for entry in entries.flatten() {
                        let name = entry.file_name();
                        if name.to_str().and_then(take_file_project) == Some(safe.as_str()) {
                            remove_owned_media_path(&mdir, &entry.path().to_string_lossy());
                        }
                    }
                }
                for track in &v.monitor_tracks {
                    remove_owned_media_path(&mdir, &track.video_path);
                    if let Some(ref pp) = track.proxy_path {
                        remove_owned_media_path(&mdir, pp);
                    }
                }
            }
            ReaperProject::Screenshot(s) => {
                remove_owned_media_path(&mdir, &s.image_path);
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
            }],
            crop: None,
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
            "id": "rec-1", "title": "t", "created_at": "2026-12-03T00:00:00Z",
            "video_path": "/nonexistent.mp4", "width": 320, "height": 180, "fps": 30,
            "duration_ms": 1000, "trim": {"start_ms": 0, "end_ms": 1000, "cuts": [], "speed": 1.0},
            "zooms": [],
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
        let month_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 86_400);
        File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(month_ago)
            .unwrap();
        let swept = sweep_orphaned_takes(&pdir, &mdir, std::time::Duration::from_secs(30 * 86_400));
        assert_eq!(swept, 2);
        assert!(used.exists() && fresh.exists() && peaks.exists());
        assert!(!stale.exists() && !lost.exists());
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
