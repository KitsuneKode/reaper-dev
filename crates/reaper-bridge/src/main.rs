use base64::Engine;
use reaper_core::ai_cut::{
    analyze_video_project, apply_agent_patch, transcribe_video_project, AgentVideoPatch,
    AnalyzeOptions,
};
use reaper_core::cameras::list_cameras;
use reaper_core::capture::{
    copy_png_bytes_to_clipboard, RecordStartOptions, RecorderController, RecordingStatus,
    ReplayOptions, ScreenshotOptions,
};
use reaper_core::export::{
    export_video_checked, export_video_with_progress, ExportFailure, ExportOptions, ExportPreset,
    ExportProgress, EXPORT_CANCELLED,
};
use reaper_core::notes::{self, Note, NoteKind};
use reaper_core::presets;
use reaper_core::project::{
    data_dir, delete_project, export_captions_srt, export_captions_vtt, exports_dir,
    list_projects_full, load_project, load_project_telemetry, media_dir, new_id, now_iso,
    project_file, projects_dir, sanitize_filename, save_project_cas, screenshots_dir,
    validate_project_id, write_file_durable, BackdropConfig, CaptionStyle, ChapterMarker,
    FrameStyle, ReaperProject, SaveError, ScreenshotProject, TakeRemoval, VideoProject,
    VideoTrimRange, WebcamConfig,
};
use reaper_core::scroll::stitch_png_files;
use reaper_core::telemetry::{
    generate_auto_zooms, CursorSample, KeystrokeEvent, TelemetrySidecar, ZoomKeyframe,
};
use rustix::{fs as unix_fs, net};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tiny_http::{Header, Method, Request, Response, Server};

const WORKER_COUNT: usize = 8;
const MAX_HEAVY_JOBS: usize = 2;
const MAX_MEDIA_CLIENTS: usize = 4;
const MAX_EVENT_CLIENTS: usize = 4;
const MAX_UPLOADS: usize = 2;
const VOICEOVER_MAX_BYTES: u64 = 32 * 1024 * 1024;
const PNG_UPLOAD_MAX_BYTES: u64 = 96 * 1024 * 1024;
const UPLOAD_DEADLINE: Duration = Duration::from_secs(60);
/// How long an upload may send nothing before the bridge gives up on it.
const UPLOAD_STALL: Duration = Duration::from_secs(15);
const EVENT_INTERVAL: Duration = Duration::from_millis(400);
const MIX_SAVE_ATTEMPTS: usize = 4;
const CODE_TTL_SECS: u64 = 30;
const MAX_PENDING_CODES: usize = 32;
const OVERLAY_WRITE_TIMEOUT: Duration = Duration::from_millis(300);
const OVERLAY_ACK_TIMEOUT: Duration = Duration::from_millis(400);
const AUDIO_DIALOG_TIMEOUT: Duration = Duration::from_secs(120);
const AUDIO_DIALOG_POLL: Duration = Duration::from_millis(50);

#[derive(Deserialize)]
struct SavePngPayload {
    data_url: String,
    filename: Option<String>,
    copy: Option<bool>,
}

#[derive(Deserialize)]
struct SaveWebcamPayload {
    project_id: String,
    data_url: String,
}

#[derive(Deserialize)]
struct ExportPayload {
    project_id: String,
    options: ExportOptions,
    #[serde(default)]
    expected_revision: Option<u64>,
    /// The person agreed to export on the fallback without the effects it can't draw.
    #[serde(default)]
    accept_fallback_gaps: bool,
}

#[derive(Deserialize, Default)]
struct TranscribePayload {
    #[serde(default)]
    draft: bool,
}

#[derive(Deserialize)]
struct CancelPayload {
    #[serde(default)]
    job: Option<u64>,
}

#[derive(Deserialize)]
struct AudioMixPayload {
    project_id: String,
    config: Option<reaper_audio::AudioMixConfig>,
}

#[derive(Deserialize)]
struct ClickPayload {
    #[serde(default)]
    button: Option<String>,
}

#[derive(Deserialize)]
struct ExchangeCodePayload {
    code: String,
}

#[derive(Deserialize)]
struct AgentComposePayload {
    title: String,
    video_path: String,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    fps: Option<u32>,
    #[serde(default)]
    duration_ms: Option<u64>,
    #[serde(default)]
    auto_cut: bool,
    #[serde(default)]
    transition: Option<String>,
    #[serde(default)]
    speed: Option<f64>,
    #[serde(default)]
    backdrop: Option<BackdropConfig>,
    #[serde(default)]
    frame: Option<FrameStyle>,
    #[serde(default)]
    webcam: Option<WebcamConfig>,
    #[serde(default)]
    zooms: Vec<ZoomKeyframe>,
    #[serde(default)]
    chapters: Vec<ChapterMarker>,
    #[serde(default)]
    export_preset: Option<ExportPreset>,
    #[serde(default)]
    output_name: Option<String>,
}

#[derive(Deserialize)]
struct OcrPayload {
    #[serde(default)]
    image_path: Option<String>,
    /// `tesseract -l` languages (`eng`, `eng+deu`); refused unless they are language codes.
    #[serde(default)]
    lang: Option<String>,
    /// Answer with each word's box as well as the text.
    #[serde(default)]
    words: Option<bool>,
    /// Keep `<image>.ocr.json` beside a media file that was read.
    #[serde(default)]
    sidecar: Option<bool>,
    #[serde(default)]
    data_url: Option<String>,
    #[serde(default)]
    copy: Option<bool>,
}

#[derive(Deserialize)]
struct CopyPathPayload {
    image_path: String,
}

#[derive(Deserialize)]
struct StudioOpenPayload {
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Deserialize)]
struct RevealPayload {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    folder: Option<String>,
}

fn resolve_reveal_dir_in(
    raw_path: &str,
    allowed_roots: &[PathBuf],
) -> Result<PathBuf, (u16, &'static str)> {
    let canon_roots: Vec<PathBuf> = allowed_roots
        .iter()
        .filter_map(|r| r.canonicalize().ok())
        .collect();
    let target = std::path::Path::new(raw_path);
    let candidate = match target.canonicalize() {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut ancestor = target.parent();
            let mut found = None;
            while let Some(dir) = ancestor {
                if let Ok(canon) = dir.canonicalize() {
                    found = Some(canon);
                    break;
                }
                ancestor = dir.parent();
            }
            let Some(canon_parent) = found else {
                return Err((404, "path not found"));
            };
            if canon_roots
                .iter()
                .any(|root| canon_parent.starts_with(root))
                && canon_parent.is_dir()
            {
                return Ok(canon_parent);
            }
            return Err((404, "path not found"));
        }
        Err(_) => return Err((400, "path outside allowed Reaper folders")),
    };
    if !canon_roots.iter().any(|root| candidate.starts_with(root)) {
        return Err((400, "path outside allowed Reaper folders"));
    }
    if candidate.is_dir() {
        Ok(candidate)
    } else {
        candidate
            .parent()
            .map(std::path::Path::to_path_buf)
            .ok_or((400, "path outside allowed Reaper folders"))
    }
}

fn spawn_reveal_file_manager(dir: &std::path::Path) -> Result<(), String> {
    let scoped = std::process::Command::new("systemd-run")
        .args([
            "--user",
            "--scope",
            "--collect",
            "--quiet",
            "--",
            "xdg-open",
        ])
        .arg(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let child = match scoped {
        Ok(c) => c,
        Err(_) => std::process::Command::new("xdg-open")
            .arg(dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to open file manager: {e}"))?,
    };
    let mut child = child;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn write_unique_png(
    dir: &std::path::Path,
    safe_name: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    write_unique_png_as(
        dir,
        safe_name,
        bytes,
        reaper_core::user_file::session_umask(),
    )
}

/// Saves an exported picture under a free name: private while it is written, then readable
/// as any picture the person saves under `umask`.
fn write_unique_png_as(
    dir: &std::path::Path,
    safe_name: &str,
    bytes: &[u8],
    umask: u32,
) -> Result<PathBuf, String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("invalid PNG image data".into());
    }
    let stem = safe_name.strip_suffix(".png").unwrap_or(safe_name);
    let _ = fs::create_dir_all(dir);
    for idx in 1..=999u32 {
        let candidate_name = if idx == 1 {
            format!("{stem}.png")
        } else {
            format!("{stem}-{idx}.png")
        };
        let out = dir.join(candidate_name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&out)
        {
            Ok(mut f) => {
                let written = f
                    .write_all(bytes)
                    .and_then(|()| f.sync_all())
                    .and_then(|()| reaper_core::user_file::share_with_user_as(&out, umask));
                if let Err(e) = written {
                    let _ = fs::remove_file(&out);
                    return Err(e.to_string());
                }
                return Ok(out);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("could not allocate unique screenshot filename".into())
}

fn send_overlay_command(path: &Path, command: &[u8]) -> io::Result<()> {
    let addr = net::SocketAddrUnix::new(path)?;
    let fd = net::socket_with(
        net::AddressFamily::UNIX,
        net::SocketType::STREAM,
        net::SocketFlags::NONBLOCK | net::SocketFlags::CLOEXEC,
        None,
    )?;
    net::connect(&fd, &addr)?;
    let mut stream = UnixStream::from(fd);
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(OVERLAY_WRITE_TIMEOUT))?;
    stream.set_read_timeout(Some(OVERLAY_ACK_TIMEOUT))?;
    stream.write_all(command)?;
    let _ = stream.read(&mut [0; 32])?;
    Ok(())
}

#[derive(Default)]
struct OverlayCapture {
    path: Option<PathBuf>,
    active: Mutex<usize>,
}

impl OverlayCapture {
    fn from_runtime_dir() -> Self {
        Self {
            path: std::env::var_os("XDG_RUNTIME_DIR")
                .filter(|dir| !dir.is_empty())
                .map(|dir| PathBuf::from(dir).join("reaper/overlay.sock")),
            ..Self::default()
        }
    }

    fn notify(&self, command: &[u8]) {
        if let Some(path) = &self.path {
            let _ = send_overlay_command(path, command);
        }
    }

    fn hide(self: &Arc<Self>) -> HiddenOverlay {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *active == 0 {
            self.notify(b"hide-for-capture\n");
        }
        *active += 1;
        HiddenOverlay(Arc::clone(self))
    }
}

struct HiddenOverlay(Arc<OverlayCapture>);

impl Drop for HiddenOverlay {
    fn drop(&mut self) {
        let mut active = self
            .0
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *active -= 1;
        if *active == 0 {
            self.0.notify(b"restore-after-capture\n");
        }
    }
}

fn run_audio_dialog(mut command: Command, timeout: Duration) -> io::Result<Option<String>> {
    let mut output = File::from(unix_fs::memfd_create(
        "reaper-audio-dialog",
        unix_fs::MemfdFlags::CLOEXEC,
    )?);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return Ok(None),
            result => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if result.is_err() || remaining.is_zero() {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(None);
                }
                std::thread::sleep(AUDIO_DIALOG_POLL.min(remaining));
            }
        }
    }
    output.rewind()?;
    let mut path = String::new();
    output.take(8192).read_to_string(&mut path)?;
    let selected = path.strip_suffix('\n').filter(|p| !p.is_empty());
    Ok(selected.map(str::to_owned))
}

#[derive(Serialize)]
struct AudioSelection {
    supported: bool,
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn pick_audio() -> AudioSelection {
    let mut zenity = reaper_core::capture::pdeathsig_command("zenity");
    zenity.args([
        "--file-selection",
        "--title=Choose background music",
        "--file-filter=Audio files | *.mp3 *.wav *.flac *.ogg *.m4a *.opus",
    ]);
    let mut kdialog = reaper_core::capture::pdeathsig_command("kdialog");
    kdialog.args([
        "--getopenfilename",
        ".",
        "*.mp3 *.wav *.flac *.ogg *.m4a *.opus|Audio files",
        "--title",
        "Choose background music",
    ]);
    pick_audio_with([zenity, kdialog])
}

fn pick_audio_with(commands: [Command; 2]) -> AudioSelection {
    for command in commands {
        match run_audio_dialog(command, AUDIO_DIALOG_TIMEOUT) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => {
                return AudioSelection {
                    supported: true,
                    path: result.ok().flatten(),
                    error: None,
                }
            }
        }
    }
    AudioSelection {
        supported: false,
        path: None,
        error: None,
    }
}

const MAX_BACKDROP_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
const BACKDROP_IMAGE_EXTS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];

fn image_ext(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|e| BACKDROP_IMAGE_EXTS.contains(&e.as_str()))
}

fn import_backdrop_image_to(media: &Path, src: &Path) -> Result<PathBuf, String> {
    use std::hash::{Hash, Hasher};
    let meta = fs::metadata(src).map_err(|_| "image file does not exist".to_string())?;
    if !meta.is_file() {
        return Err("image file does not exist".into());
    }
    if meta.len() > MAX_BACKDROP_IMAGE_BYTES {
        return Err("image is larger than 64 MB".into());
    }
    let ext = image_ext(src).ok_or_else(|| "choose a PNG, JPEG or WebP image".to_string())?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    src.hash(&mut hasher);
    meta.len().hash(&mut hasher);
    meta.modified().ok().hash(&mut hasher);
    let dest = media.join(format!("backdrop-{:016x}.{ext}", hasher.finish()));
    if fs::metadata(&dest).is_ok_and(|d| d.is_file() && d.len() == meta.len()) {
        return Ok(dest);
    }
    let tmp = media.join(format!(".{}.{ext}.part", new_id("backdrop")));
    let copied = fs::copy(src, &tmp)
        .and_then(|_| fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600)))
        .and_then(|()| fs::rename(&tmp, &dest));
    if let Err(e) = copied {
        let _ = fs::remove_file(&tmp);
        return Err(format!("failed to copy backdrop image: {e}"));
    }
    Ok(dest)
}

fn import_backdrop_image_to_media(src: &Path) -> Result<String, String> {
    import_backdrop_image_to(&media_dir(), src).map(|p| p.to_string_lossy().into_owned())
}

fn pick_image() -> AudioSelection {
    let mut zenity = reaper_core::capture::pdeathsig_command("zenity");
    zenity.args([
        "--file-selection",
        "--title=Choose backdrop image",
        "--file-filter=Images | *.png *.jpg *.jpeg *.webp",
    ]);
    let mut kdialog = reaper_core::capture::pdeathsig_command("kdialog");
    kdialog.args([
        "--getopenfilename",
        ".",
        "*.png *.jpg *.jpeg *.webp|Images",
        "--title",
        "Choose backdrop image",
    ]);
    let mut sel = pick_audio_with([zenity, kdialog]);
    if let Some(raw) = sel.path.take() {
        match import_backdrop_image_to_media(Path::new(&raw)) {
            Ok(path) => sel.path = Some(path),
            Err(e) => sel.error = Some(e),
        }
    }
    sel
}

fn wallpaper_from_query(text: &str) -> Option<PathBuf> {
    text.lines()
        .filter_map(|line| line.split_once("image:"))
        .map(|(_, rhs)| PathBuf::from(rhs.trim()))
        .find(|candidate| candidate.is_absolute() && candidate.is_file())
}

fn detect_current_wallpaper() -> Option<PathBuf> {
    for bin in ["awww", "swww"] {
        let Ok(out) = reaper_core::capture::pdeathsig_command(bin)
            .arg("query")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        if let Some(found) = wallpaper_from_query(&String::from_utf8_lossy(&out.stdout)) {
            return Some(found);
        }
    }
    None
}

fn clipboard_roots() -> Vec<PathBuf> {
    vec![exports_dir(), screenshots_dir(), media_dir()]
}

fn scroll_frame_roots() -> Vec<PathBuf> {
    let mut roots = vec![PathBuf::from("/tmp"), std::env::temp_dir()];
    if let Some(run) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(run));
    }
    roots.extend([media_dir(), screenshots_dir()]);
    roots
}

fn parse_scroll_frames(body: &str, roots: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("invalid JSON: {e}"))?;
    let frames = value
        .get("frames")
        .and_then(|f| f.as_array())
        .ok_or_else(|| "frames must be an array of image paths".to_string())?;
    if frames.len() < 2 {
        return Err("a scroll capture needs at least two frames".into());
    }
    if frames.len() > reaper_core::scroll::MAX_SCROLL_FRAMES {
        return Err(format!(
            "at most {} scroll frames can be stitched",
            reaper_core::scroll::MAX_SCROLL_FRAMES
        ));
    }
    frames
        .iter()
        .map(|item| {
            let raw = item
                .as_str()
                .ok_or_else(|| "frames must be an array of image paths".to_string())?;
            let path = Path::new(raw);
            if image_ext(path).is_none() {
                return Err("scroll frames must be PNG, JPEG or WebP images".to_string());
            }
            reaper_core::project::confine_user_file(path, roots)
        })
        .collect()
}

fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_' | b'~') {
            uri.push(char::from(b));
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

fn copy_file_uri_to_clipboard(path: &Path, roots: &[PathBuf]) -> Result<(), String> {
    let canon = reaper_core::project::confine_user_file(path, roots)?;
    let uri = format!("{}\r\n", file_uri(&canon));
    let mut cmd = if reaper_core::capture::is_systemd_user_active() {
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
            "text/uri-list",
        ]);
        scoped
    } else {
        let mut plain = Command::new("wl-copy");
        plain.args(["--type", "text/uri-list"]);
        plain
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("wl-copy failed: {e}"))?;
    let written = child
        .stdin
        .take()
        .map(|mut stdin| stdin.write_all(uri.as_bytes()));
    let st = child
        .wait()
        .map_err(|e| format!("wl-copy wait failed: {e}"))?;
    if !st.success() || !matches!(written, Some(Ok(()))) {
        return Err("wl-copy exited with an error".into());
    }
    Ok(())
}

const MIC_METER_IDLE_MS: u64 = 2_500;
const MIC_METER_STALL_MS: u64 = 1_500;
const MIC_METER_RETRY_MS: u64 = 5_000;
const MIC_METER_MIN_RUN_MS: u64 = 1_000;
const MIC_METER_TICK: Duration = Duration::from_millis(200);
const AUDIO_VOLUME_TTL: Duration = Duration::from_millis(750);

#[derive(Clone, Copy)]
struct AudioVolumes {
    mic_volume: f64,
    mic_muted: bool,
    system_volume: f64,
    system_muted: bool,
}

fn prepare_for_sleep(line: &str) -> Option<bool> {
    let args = line.split_once(".PrepareForSleep (")?.1;
    if args.starts_with("true") {
        Some(true)
    } else if args.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn recording_inhibitor(what: &str, mode: &str, reason: &str) -> Option<std::process::Child> {
    reaper_core::capture::pdeathsig_command("systemd-inhibit")
        .args([
            &format!("--what={what}"),
            &format!("--mode={mode}"),
            "--who=Reaper",
            &format!("--why={reason}"),
            "cat",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

fn sleep_inhibitor() -> Option<std::process::Child> {
    recording_inhibitor("sleep", "delay", "Saving the recording")
}

fn release_inhibitor(slot: &Mutex<Option<std::process::Child>>) {
    let child = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(mut child) = child {
        drop(child.stdin.take());
        let _ = child.kill();
        let _ = child.wait();
    }
}

struct SleepGuard {
    idle: Mutex<Option<std::process::Child>>,
    inhibitor: Arc<Mutex<Option<std::process::Child>>>,
    monitor: Option<std::process::Child>,
}

impl SleepGuard {
    fn start(state: &Arc<BridgeState>) -> Self {
        let inhibitor = Arc::new(Mutex::new(sleep_inhibitor()));
        let mut monitor = reaper_core::capture::pdeathsig_command("gdbus")
            .args([
                "monitor",
                "--system",
                "--dest",
                "org.freedesktop.login1",
                "--object-path",
                "/org/freedesktop/login1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok();
        if let Some(stdout) = monitor.as_mut().and_then(|child| child.stdout.take()) {
            let state = Arc::clone(state);
            let slot = Arc::clone(&inhibitor);
            std::thread::spawn(move || {
                use std::io::BufRead;
                for line in io::BufReader::new(stdout).lines().map_while(Result::ok) {
                    match prepare_for_sleep(&line) {
                        Some(true) => {
                            state.ctrl.checkpoint_for_sleep();
                            release_inhibitor(&slot);
                        }
                        Some(false) if state.ctrl.status().recording => {
                            let mut held = slot
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if held.is_none() {
                                *held = sleep_inhibitor();
                            }
                        }
                        _ => {}
                    }
                }
            });
        }
        Self {
            idle: Mutex::new(recording_inhibitor("idle", "block", "Screen recording")),
            inhibitor,
            monitor,
        }
    }
}

impl Drop for SleepGuard {
    fn drop(&mut self) {
        if let Some(mut monitor) = self.monitor.take() {
            let _ = monitor.kill();
            let _ = monitor.wait();
        }
        release_inhibitor(&self.inhibitor);
        release_inhibitor(&self.idle);
    }
}

struct MicMeter {
    program: &'static str,
    level_bits: Arc<AtomicU32>,
    peak_bits: Arc<AtomicU32>,
    last_poll_ms: Arc<AtomicU64>,
    retry_after_ms: Arc<AtomicU64>,
    running: Arc<AtomicBool>,
    /// The source to meter by node name; `None` for the default input.
    target: Arc<Mutex<Option<String>>>,
    volumes: Mutex<Option<(Instant, Option<String>, AudioVolumes)>>,
}

fn mic_block_levels(buf: &[u8], smooth_lvl: f32, smooth_pk: f32) -> (f32, f32) {
    let mut sum_sq = 0.0f64;
    let mut max_abs = 0.0f32;
    let mut count = 0usize;
    for chunk in buf.as_chunks::<2>().0 {
        let s = f32::from(i16::from_le_bytes(*chunk)) / 32768.0;
        max_abs = max_abs.max(s.abs());
        sum_sq += f64::from(s) * f64::from(s);
        count += 1;
    }
    let rms = if count > 0 {
        (sum_sq / count as f64).sqrt() as f32
    } else {
        0.0
    };
    let norm_lvl = (rms * 4.5).sqrt().clamp(0.0, 1.0);
    let norm_pk = (max_abs * 2.2).sqrt().clamp(0.0, 1.0);
    (
        smooth_lvl * 0.45 + norm_lvl * 0.55,
        norm_pk.max(smooth_pk * 0.78),
    )
}

impl MicMeter {
    fn new() -> Self {
        Self::with_program("pw-cat")
    }

    fn with_program(program: &'static str) -> Self {
        Self {
            program,
            level_bits: Arc::new(AtomicU32::new(0)),
            peak_bits: Arc::new(AtomicU32::new(0)),
            last_poll_ms: Arc::new(AtomicU64::new(0)),
            retry_after_ms: Arc::new(AtomicU64::new(0)),
            running: Arc::new(AtomicBool::new(false)),
            target: Arc::new(Mutex::new(None)),
            volumes: Mutex::new(None),
        }
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    fn ensure_started(&self) {
        let now = Self::now_ms();
        self.last_poll_ms.store(now, Ordering::Relaxed);
        if now < self.retry_after_ms.load(Ordering::Relaxed) {
            return;
        }
        if self
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let program = self.program;
        let level_bits = Arc::clone(&self.level_bits);
        let peak_bits = Arc::clone(&self.peak_bits);
        let last_poll_ms = Arc::clone(&self.last_poll_ms);
        let retry_after_ms = Arc::clone(&self.retry_after_ms);
        let running = Arc::clone(&self.running);
        let target = Arc::clone(&self.target);
        let spawned = std::thread::Builder::new()
            .name("mic-meter".into())
            .spawn(move || {
                let started = Self::now_ms();
                let retargeted =
                    Self::supervise(program, &level_bits, &peak_bits, &last_poll_ms, &target);
                let ended = Self::now_ms();
                if !retargeted && ended.saturating_sub(started) < MIC_METER_MIN_RUN_MS {
                    retry_after_ms.store(ended + MIC_METER_RETRY_MS, Ordering::Relaxed);
                }
                level_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
                peak_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
                running.store(false, Ordering::SeqCst);
            });
        if spawned.is_err() {
            self.running.store(false, Ordering::SeqCst);
        }
    }

    /// Meters the target source until nobody asks, the stream stalls, or the target
    /// changes; true in the last case, so the next read starts on the new source at once.
    fn supervise(
        program: &str,
        level_bits: &Arc<AtomicU32>,
        peak_bits: &Arc<AtomicU32>,
        last_poll_ms: &AtomicU64,
        target: &Mutex<Option<String>>,
    ) -> bool {
        let lock_target = || {
            target
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        };
        let mine = lock_target();
        let Ok(mut child) = reaper_core::capture::pdeathsig_command(program)
            .args(["--record", "--target"])
            .arg(mine.as_deref().unwrap_or("@DEFAULT_AUDIO_SOURCE@"))
            .args(["--format", "s16", "--rate", "8000", "--channels", "1", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        let mut retargeted = false;
        let last_sample_ms = Arc::new(AtomicU64::new(Self::now_ms()));
        let reader = child.stdout.take().and_then(|mut stdout| {
            let level_bits = Arc::clone(level_bits);
            let peak_bits = Arc::clone(peak_bits);
            let last_sample_ms = Arc::clone(&last_sample_ms);
            std::thread::Builder::new()
                .name("mic-meter-read".into())
                .spawn(move || {
                    let mut buf = [0u8; 800];
                    let (mut lvl, mut pk) = (0.0f32, 0.0f32);
                    while stdout.read_exact(&mut buf).is_ok() {
                        (lvl, pk) = mic_block_levels(&buf, lvl, pk);
                        level_bits.store(lvl.to_bits(), Ordering::Relaxed);
                        peak_bits.store(pk.to_bits(), Ordering::Relaxed);
                        last_sample_ms.store(Self::now_ms(), Ordering::Relaxed);
                    }
                })
                .ok()
        });
        if let Some(reader) = reader.as_ref() {
            loop {
                std::thread::sleep(MIC_METER_TICK);
                let now = Self::now_ms();
                if lock_target() != mine {
                    retargeted = true;
                    break;
                }
                if reader.is_finished()
                    || now.saturating_sub(last_poll_ms.load(Ordering::Relaxed)) > MIC_METER_IDLE_MS
                    || now.saturating_sub(last_sample_ms.load(Ordering::Relaxed))
                        > MIC_METER_STALL_MS
                {
                    break;
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        if let Some(reader) = reader {
            let _ = reader.join();
        }
        retargeted
    }

    fn read(&self, active: bool, source: Option<&str>) -> (f32, f32, bool) {
        {
            let mut target = self
                .target
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if target.as_deref() != source {
                *target = source.map(str::to_string);
            }
        }
        if active {
            self.ensure_started();
        }
        let is_live = self.running.load(Ordering::Relaxed);
        let lvl = f32::from_bits(self.level_bits.load(Ordering::Relaxed));
        let pk = f32::from_bits(self.peak_bits.load(Ordering::Relaxed));
        (lvl, pk, is_live)
    }

    fn volumes(&self, source: Option<&str>, probe: impl FnOnce() -> AudioVolumes) -> AudioVolumes {
        let mut cached = self
            .volumes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((at, ref of, v)) = *cached {
            if at.elapsed() < AUDIO_VOLUME_TTL && of.as_deref() == source {
                return v;
            }
        }
        let v = probe();
        *cached = Some((Instant::now(), source.map(str::to_string), v));
        v
    }
}

fn read_confined_peaks(path: &Path, media: &Path) -> Option<String> {
    let canon_media = media.canonicalize().ok()?;
    let canon = path.canonicalize().ok()?;
    if !canon.starts_with(&canon_media) || !canon.is_file() {
        return None;
    }
    let raw = fs::read_to_string(&canon).ok()?;
    serde_json::from_str::<Vec<f64>>(&raw).ok()?;
    Some(raw)
}

fn project_peaks_json(vp: &VideoProject, media: &Path) -> Option<String> {
    static IN_FLIGHT: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let safe = validate_project_id(&vp.id).ok()?;
    let derived = media.join(format!("{safe}.peaks.json"));
    if let Some(raw) = vp
        .peaks_path
        .as_deref()
        .and_then(|pp| read_confined_peaks(Path::new(pp), media))
        .or_else(|| read_confined_peaks(&derived, media))
    {
        return Some(raw);
    }
    if !Path::new(&vp.video_path).is_file() {
        return None;
    }
    {
        let mut busy = IN_FLIGHT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if busy.contains(&safe) {
            return None;
        }
        busy.push(safe.clone());
    }
    let generated =
        reaper_core::capture::generate_audio_peaks(Path::new(&vp.video_path), &safe, 600);
    IN_FLIGHT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .retain(|id| id != &safe);
    generated.and_then(|path| read_confined_peaks(&path, media))
}

/// The take's filmstrip sprite and grid as the studio reads it: 200 with the grid, 503
/// while it is being made (the studio asks again), 200 null when the take has no video.
fn project_filmstrip_response(vp: &VideoProject, media: &Path) -> (u16, String) {
    match reaper_core::filmstrip::ensure(vp, media) {
        Ok(f) => (
            200,
            serde_json::to_string(&f).unwrap_or_else(|_| "null".into()),
        ),
        Err(reaper_core::filmstrip::FilmstripError::Busy) => (
            503,
            serde_json::json!({"error": "The filmstrip is still being made."}).to_string(),
        ),
        Err(reaper_core::filmstrip::FilmstripError::Unavailable) => (200, "null".into()),
    }
}

fn wpctl_volume(target: &str) -> (f64, bool) {
    let Ok(out) = reaper_core::capture::pdeathsig_command("wpctl")
        .args(["get-volume", target])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return (0.0, true);
    };
    if !out.status.success() {
        return (0.0, true);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let muted = text.contains("[MUTED]");
    let vol = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    (vol, muted)
}

/// A named source's volume and mute, from `pactl` (wpctl takes only node ids). A source
/// it cannot read counts as unmuted, so the meter still shows its level.
fn pactl_source_volume(name: &str) -> (f64, bool) {
    let ask = |what: &str| {
        reaper_core::capture::pdeathsig_command("pactl")
            .arg(what)
            .arg(name)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let muted = ask("get-source-mute").is_some_and(|t| t.trim().ends_with("yes"));
    let volume = ask("get-source-volume")
        .and_then(|t| {
            t.split_whitespace()
                .find_map(|w| w.strip_suffix('%')?.parse::<f64>().ok())
        })
        .map_or(0.0, |pct| pct / 100.0);
    (volume, muted)
}

/// A microphone named in a level request: a PipeWire node name, never anything else.
fn meter_source(raw: &str) -> Option<&str> {
    let ok = !raw.is_empty()
        && raw.len() <= 255
        && raw != "default_input"
        && !raw.starts_with('-')
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '@'));
    ok.then_some(raw)
}

fn read_audio_level_snapshot(
    meter: &MicMeter,
    want_live: bool,
    source: Option<&str>,
) -> serde_json::Value {
    let v = meter.volumes(source, || {
        let (mic_volume, mic_muted) = source.map_or_else(
            || wpctl_volume("@DEFAULT_AUDIO_SOURCE@"),
            pactl_source_volume,
        );
        let (system_volume, system_muted) = wpctl_volume("@DEFAULT_AUDIO_SINK@");
        AudioVolumes {
            mic_volume,
            mic_muted,
            system_volume,
            system_muted,
        }
    });
    let (mic_level, mic_peak, live) = if v.mic_muted {
        (0.0, 0.0, false)
    } else {
        meter.read(want_live, source)
    };
    serde_json::json!({
        "mic_level": mic_level,
        "mic_peak": mic_peak,
        "live": live,
        "mic_volume": v.mic_volume,
        "mic_muted": v.mic_muted,
        "system_volume": v.system_volume,
        "system_muted": v.system_muted,
    })
}

#[derive(Default)]
struct OpenState {
    seq: u64,
    project_id: Option<String>,
}

#[derive(Default)]
struct Admission {
    active: Mutex<usize>,
}

struct Permit {
    admission: Arc<Admission>,
    activity: Option<Arc<BridgeState>>,
}

impl Admission {
    fn active(&self) -> std::sync::MutexGuard<'_, usize> {
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn try_acquire(
        self: &Arc<Self>,
        limit: usize,
        activity: Option<&Arc<BridgeState>>,
    ) -> Option<Permit> {
        let mut active = self.active();
        if *active >= limit {
            return None;
        }
        *active += 1;
        if let Some(state) = activity {
            state.touch();
        }
        Some(Permit {
            admission: Arc::clone(self),
            activity: activity.cloned(),
        })
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut active = self.admission.active();
        if let Some(state) = &self.activity {
            state.touch();
        }
        *active -= 1;
    }
}

#[derive(Debug, PartialEq, Eq)]
enum RequestLane {
    Heavy,
    Media,
    Events,
    Upload,
    Control,
}

fn request_lane(method: &Method, url: &str) -> RequestLane {
    let path = url.split('?').next().unwrap_or(url);
    match method {
        Method::Get if path == "/api/events" => RequestLane::Events,
        Method::Get if path.starts_with("/api/media/") => RequestLane::Media,
        Method::Post if path == "/api/media/voiceover" || path == "/api/export/png" => {
            RequestLane::Upload
        }
        Method::Post if path == "/api/export/cancel" || path == "/api/export/video/start" => {
            RequestLane::Control
        }
        Method::Post
            if path.starts_with("/api/export/")
                || path == "/api/audio/mix"
                || path == "/api/dialog/pick-audio"
                || path == "/api/dialog/pick-image"
                || path == "/api/screenshot/scroll-stitch"
                || path == "/api/agent/compose"
                || (path.starts_with("/api/projects/")
                    && (path.ends_with("/analyze")
                        || path.ends_with("/audio-mix")
                        || path.ends_with("/transcribe")
                        || path.ends_with("/render-frame")
                        || path.ends_with("/contact-sheet"))) =>
        {
            RequestLane::Heavy
        }
        Method::Get
            if path.starts_with("/api/projects/")
                && (path.ends_with("/peaks") || path.ends_with("/filmstrip")) =>
        {
            RequestLane::Heavy
        }
        _ => RequestLane::Control,
    }
}

#[derive(Default)]
struct StatusEvents {
    seq: u64,
    status: serde_json::Value,
}

impl StatusEvents {
    fn observe(&mut self, status: serde_json::Value) -> u64 {
        if self.status != status {
            self.seq += 1;
            self.status = status;
        }
        self.seq
    }
}

#[derive(Default)]
struct ExportTracker {
    seq: u64,
    job: u64,
    active: bool,
    project_id: Option<String>,
    revision: Option<u64>,
    preset: Option<ExportPreset>,
    progress: Option<ExportProgress>,
    outcome: Option<&'static str>,
    error: Option<String>,
    output_path: Option<String>,
    size_bytes: Option<u64>,
    fallback: bool,
    fallback_gaps: Vec<reaper_core::render_plan::FallbackGap>,
    cancel: Option<Arc<AtomicBool>>,
}

impl ExportTracker {
    /// Job numbers start from the bridge's start time, so a job number never names two
    /// exports across a bridge restart and a client can tell its job from a new one.
    fn starting_at(first_job: u64) -> Self {
        Self {
            job: first_job,
            ..Self::default()
        }
    }

    /// The project revision and preset an export was asked for, kept on its job.
    fn describe(&mut self, job: u64, revision: u64, preset: ExportPreset) {
        if self.active && self.job == job {
            self.revision = Some(revision);
            self.preset = Some(preset);
            self.seq = self.seq.saturating_add(1);
        }
    }

    fn begin(&mut self, project_id: &str) -> Option<(u64, Arc<AtomicBool>)> {
        if self.active {
            return None;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.job = self.job.wrapping_add(1);
        self.seq = self.seq.saturating_add(1);
        self.active = true;
        self.project_id = Some(project_id.to_string());
        self.progress = Some(ExportProgress {
            frame: 0,
            total_frames: 0,
            percent: 0.0,
            elapsed_ms: 0,
            eta_ms: None,
            stage: "starting".into(),
            bytes: 0,
        });
        self.revision = None;
        self.preset = None;
        self.outcome = None;
        self.error = None;
        self.output_path = None;
        self.size_bytes = None;
        self.fallback = false;
        self.fallback_gaps.clear();
        self.cancel = Some(Arc::clone(&cancel));
        Some((self.job, cancel))
    }

    fn update(&mut self, job: u64, progress: ExportProgress) {
        if self.active && self.job == job {
            self.seq = self.seq.saturating_add(1);
            if progress.stage == "done" {
                self.cancel = None;
            }
            self.progress = Some(progress);
        }
    }

    fn finish(&mut self, job: u64, result: &Result<reaper_core::ExportResult, String>) {
        if !self.active || self.job != job {
            return;
        }
        self.seq = self.seq.saturating_add(1);
        self.active = false;
        self.cancel = None;
        match result {
            Ok(res) => {
                self.outcome = Some("done");
                self.output_path = Some(res.output_path.clone());
                self.size_bytes = Some(res.size_bytes);
                self.fallback = res.fallback;
            }
            Err(e) if e == EXPORT_CANCELLED => self.outcome = Some("cancelled"),
            Err(e) => {
                self.outcome = Some("failed");
                self.error = Some(e.clone());
            }
        }
    }

    /// Like [`Self::finish`], keeping the effects a fallback export waits for consent on.
    fn finish_checked(
        &mut self,
        job: u64,
        result: Result<reaper_core::ExportResult, ExportFailure>,
    ) {
        let gaps = match &result {
            Err(ExportFailure::NeedsConsent { gaps, .. }) => Some(gaps.clone()),
            _ => None,
        };
        let result = result.map_err(|e| e.message());
        let ours = self.active && self.job == job;
        self.finish(job, &result);
        if let (true, Some(gaps)) = (ours, gaps) {
            self.outcome = Some("needs_consent");
            self.fallback_gaps = gaps;
        }
    }

    /// Cancels the running export, but only the one asked for when a job is named: a
    /// cancel meant for a job that already ended never stops the next one.
    fn request_cancel(&self, job: Option<u64>) -> Option<u64> {
        if job.is_some_and(|j| j != self.job) {
            return None;
        }
        let flag = self.cancel.as_ref().filter(|_| self.active)?;
        flag.store(true, Ordering::Relaxed);
        Some(self.job)
    }

    fn event(&self) -> serde_json::Value {
        serde_json::json!({
            "seq": self.seq,
            "job": self.job,
            "active": self.active,
            "project_id": self.project_id,
            "revision": self.revision,
            "preset": self.preset,
            "progress": self.progress,
            "outcome": self.outcome,
            "error": self.error,
            "output_path": self.output_path,
            "size_bytes": self.size_bytes,
            "fallback": self.fallback,
            "fallback_gaps": self.fallback_gaps,
        })
    }
}

struct BridgeState {
    ctrl: RecorderController,
    overlay: Arc<OverlayCapture>,
    recording_overlay: Mutex<Option<HiddenOverlay>>,
    port: u16,
    api_token: String,
    session_secret: String,
    pending_codes: Mutex<HashMap<String, Instant>>,
    last_activity_secs: AtomicU64,
    in_flight: AtomicUsize,
    catalog_seq: AtomicU64,
    open_state: Mutex<OpenState>,
    status_events: Mutex<StatusEvents>,
    export_tracker: Mutex<ExportTracker>,
    /// Held for a whole recording start and while an export claims its slot, so the two
    /// never both get in ([`BridgeState::begin_export`]).
    admission: Mutex<()>,
    mic_meter: MicMeter,
}

/// Why an export was not started.
enum ExportRefusal {
    Recording,
    Busy,
}

struct InFlight<'a>(&'a AtomicUsize);

impl<'a> InFlight<'a> {
    fn enter(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl BridgeState {
    fn start_recording(&self, opts: RecordStartOptions) -> Result<RecordingStatus, String> {
        let _admit = self
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        {
            let tracker = self
                .export_tracker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if tracker.active {
                return Err("cannot start recording while an export is active".into());
            }
        }
        let overlay = (!opts.overlay_managed).then(|| self.overlay.hide());
        let status = self.ctrl.start_recording(opts)?;
        if status.recording {
            let mut recording = self
                .recording_overlay
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *recording = overlay;
        }
        Ok(status)
    }

    /// Claims the export slot unless a take is recording or starting. The check and the
    /// claim are one step against [`Self::start_recording`], which holds `admission` for
    /// its whole start; an export asked for meanwhile is refused at once rather than kept
    /// waiting through a region selection.
    fn begin_export(&self, project_id: &str) -> Result<(u64, Arc<AtomicBool>), ExportRefusal> {
        let _admit = match self.admission.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Err(ExportRefusal::Recording),
        };
        let status = self.ctrl.status();
        if status.recording || status.phase == "starting" {
            return Err(ExportRefusal::Recording);
        }
        self.export_tracker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .begin(project_id)
            .ok_or(ExportRefusal::Busy)
    }

    fn stop_recording(&self) -> Result<VideoProject, String> {
        let mut recording = self
            .recording_overlay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = self.ctrl.stop_recording();
        if result.is_ok() || self.ctrl.status().phase == "idle" {
            recording.take();
        }
        result
    }

    fn restore_overlay_on_recording_exit(&self) {
        if let Ok(mut recording) = self.recording_overlay.try_lock() {
            if recording.is_some() && self.ctrl.status().phase == "idle" {
                recording.take();
            }
        }
    }

    fn touch(&self) {
        self.last_activity_secs
            .store(epoch_secs(), Ordering::Relaxed);
    }

    fn bump_catalog(&self) {
        self.catalog_seq.fetch_add(1, Ordering::Relaxed);
    }

    fn request_open_project(&self, project_id: Option<String>) {
        if let Some(pid) = project_id.filter(|s| !s.is_empty()) {
            let mut guard = self
                .open_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.project_id = Some(pid);
            guard.seq = guard.seq.saturating_add(1);
        }
        self.bump_catalog();
    }

    fn snapshot_sync(&self) -> (u64, u64, Option<String>) {
        let guard = self
            .open_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            self.catalog_seq.load(Ordering::Relaxed),
            guard.seq,
            guard.project_id.clone(),
        )
    }

    fn mint_one_time_code(&self) -> Result<String, String> {
        let code = random_hex(24)?;
        let now = Instant::now();
        let mut guard = self
            .pending_codes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, exp| *exp > now);
        if guard.len() >= MAX_PENDING_CODES {
            guard.clear();
        }
        guard.insert(code.clone(), now + Duration::from_secs(CODE_TTL_SECS));
        Ok(code)
    }

    fn consume_one_time_code(&self, candidate: &str) -> bool {
        let now = Instant::now();
        let mut guard = self
            .pending_codes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, exp| *exp > now);
        let matched = guard
            .keys()
            .find(|k| constant_time_eq(k, candidate.trim()))
            .cloned();
        if let Some(key) = matched {
            guard.remove(&key);
            true
        } else {
            false
        }
    }
}

fn epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn random_hex(byte_len: usize) -> Result<String, String> {
    let mut bytes = vec![0u8; byte_len];
    let mut f =
        File::open("/dev/urandom").map_err(|e| format!("failed to open /dev/urandom: {e}"))?;
    f.read_exact(&mut bytes)
        .map_err(|e| format!("failed to read entropy from /dev/urandom: {e}"))?;
    let mut out = String::with_capacity(byte_len * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn generate_token() -> Result<String, String> {
    if let Ok(env_tok) = std::env::var("REAPER_BRIDGE_TOKEN") {
        let trimmed = env_tok.trim();
        if trimmed.len() >= 16 {
            return Ok(trimmed.to_string());
        }
    }
    random_hex(24)
}

fn runtime_dir() -> PathBuf {
    let base = std::env::var("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| data_dir());
    let dir = base.join("reaper");
    let _ = fs::create_dir_all(&dir);
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    dir
}

fn acquire_single_instance_lock(port: u16) -> Result<File, String> {
    let lock_path = runtime_dir().join(format!("bridge-{port}.lock"));
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("failed to open lock file {}: {e}", lock_path.display()))?;
    let _ = fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600));
    file.try_lock()
        .map_err(|e| format!("another reaper-bridge already owns port {port}: {e}"))?;
    Ok(file)
}

fn load_or_create_session_secret() -> Result<String, String> {
    let dir = runtime_dir();
    let path = dir.join("session.secret");
    if let Ok(existing) = fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if trimmed.len() >= 32 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
            return Ok(trimmed.to_string());
        }
    }
    let secret = random_hex(24)?;
    let tmp = dir.join(format!(".session.secret.{}.tmp", std::process::id()));
    if fs::write(&tmp, format!("{secret}\n")).is_ok() {
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        let _ = fs::rename(&tmp, &path);
    }
    Ok(secret)
}

fn write_token_file(token: &str) -> Option<PathBuf> {
    let dir = runtime_dir();
    let path = dir.join("bridge.token");
    let tmp = dir.join(format!(".bridge.token.{}.tmp", std::process::id()));
    fs::write(&tmp, format!("{token}\n")).ok()?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    fs::rename(&tmp, &path).ok()?;
    Some(path)
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

fn extract_query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v);
            }
        }
    }
    None
}

fn extract_cookie<'a>(cookie_header: &'a str, key: &str) -> Option<&'a str> {
    for part in cookie_header.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim() == key {
                return Some(v.trim());
            }
        }
    }
    None
}

fn is_valid_host(host: &str, port: u16) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h == format!("127.0.0.1:{port}")
        || h == format!("localhost:{port}")
        || (port == 80 && (h == "127.0.0.1" || h == "localhost"))
}

fn allow_dev_origin() -> bool {
    std::env::var("REAPER_ALLOW_DEV_ORIGIN")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn is_dev_origin(origin: &str) -> bool {
    origin == "http://127.0.0.1:1420" || origin == "http://localhost:1420"
}

fn is_allowed_origin(origin: &str, port: u16) -> bool {
    let o = origin.trim();
    o == format!("http://127.0.0.1:{port}")
        || o == format!("http://localhost:{port}")
        || (allow_dev_origin() && is_dev_origin(o))
}

fn validate_browser_csrf(
    origin: Option<&str>,
    sec_fetch_site: Option<&str>,
    port: u16,
) -> Result<(), &'static str> {
    if let Some(orig) = origin {
        if !is_allowed_origin(orig, port) {
            return Err("disallowed Origin header");
        }
    }
    if let Some(site) = sec_fetch_site {
        let s = site.trim().to_ascii_lowercase();
        let dev_allowed = allow_dev_origin() && origin.is_some_and(is_dev_origin);
        if s != "same-origin" && s != "none" && !(s == "same-site" && dev_allowed) {
            return Err("disallowed Sec-Fetch-Site header");
        }
    }
    Ok(())
}

fn mime_for_asset(name: &str) -> &'static str {
    if name.ends_with(".js") || name.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else if name.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if name.ends_with(".svg") {
        "image/svg+xml"
    } else if name.ends_with(".png") {
        "image/png"
    } else if name.ends_with(".woff2") {
        "font/woff2"
    } else if name.ends_with(".woff") {
        "font/woff"
    } else if name.ends_with(".wasm") {
        "application/wasm"
    } else if name.ends_with(".json") {
        "application/json; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

fn add_header_str<R: Read>(resp: &mut Response<R>, name: &[u8], val: &[u8]) {
    if let Ok(h) = Header::from_bytes(name, val) {
        resp.add_header(h);
    }
}

fn add_cors_headers<R: Read>(resp: &mut Response<R>, origin: Option<&str>) {
    if let Some(orig) = origin {
        add_header_str(resp, b"Access-Control-Allow-Origin", orig.as_bytes());
        add_header_str(resp, b"Access-Control-Allow-Credentials", b"true");
        add_header_str(resp, b"Vary", b"Origin");
    }
    add_header_str(
        resp,
        b"Access-Control-Allow-Headers",
        b"Content-Type, X-Reaper-Token, Range, If-Match",
    );
    add_header_str(
        resp,
        b"Access-Control-Allow-Methods",
        b"GET, POST, PUT, DELETE, OPTIONS",
    );
    add_header_str(
        resp,
        b"Access-Control-Expose-Headers",
        b"Content-Range, Accept-Ranges, Content-Length, ETag",
    );
}

fn json_response(
    status: u16,
    body: String,
    origin: Option<&str>,
) -> Response<std::io::Cursor<Vec<u8>>> {
    let mut resp = Response::from_string(body).with_status_code(status);
    add_header_str(&mut resp, b"Content-Type", b"application/json");
    add_header_str(&mut resp, b"X-Content-Type-Options", b"nosniff");
    add_cors_headers(&mut resp, origin);
    resp
}

fn json_ok<T: serde::Serialize>(
    value: &T,
    origin: Option<&str>,
) -> Response<std::io::Cursor<Vec<u8>>> {
    match serde_json::to_string(value) {
        Ok(body) => json_response(200, body, origin),
        Err(e) => json_response(
            500,
            serde_json::json!({"error": format!("serialization failed: {e}")}).to_string(),
            origin,
        ),
    }
}

fn state_home() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
}

fn theme_word(text: &str) -> Option<&'static str> {
    match text.trim() {
        "dark" => Some("dark"),
        "light" => Some("light"),
        _ => None,
    }
}

/// The desktop's light or dark mode for the studio's Auto theme: the adapter's
/// `reaper/appearance.json`, else kuwai's `kuwai/theme` word, the same order the overlay
/// reads. None when neither says, and the studio then follows the system's colour scheme.
fn desktop_appearance(state: &Path) -> Option<&'static str> {
    let adapter = std::fs::read_to_string(state.join("reaper/appearance.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|v| v.get("mode")?.as_str().and_then(theme_word));
    adapter.or_else(|| {
        std::fs::read_to_string(state.join("kuwai/theme"))
            .ok()
            .and_then(|text| theme_word(&text))
    })
}

fn resolve_dist_dir() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("REAPER_DIST_DIR") {
        let p = PathBuf::from(custom);
        if p.join("index.html").exists() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1).take(4) {
            for rel in ["dist", "share/reaper/dist"] {
                let cand = ancestor.join(rel);
                if cand.join("index.html").exists() {
                    return Some(cand);
                }
            }
        }
    }
    let cwd = std::env::current_dir().ok()?.join("dist");
    if cwd.join("index.html").exists() {
        Some(cwd)
    } else {
        None
    }
}

fn static_cache_control(path: &str) -> &'static [u8] {
    if path.starts_with("/assets/") {
        b"public, max-age=31536000, immutable"
    } else {
        b"no-cache"
    }
}

fn serve_static(req: Request, path: &str, origin: Option<&str>, head_only: bool) {
    let Some(dist) = resolve_dist_dir() else {
        let _ = req.respond(json_response(
            404,
            serde_json::json!({"error": "Studio UI dist/ not built (run bun run build)"})
                .to_string(),
            origin,
        ));
        return;
    };
    let (file_path, mime) = if path == "/" || path == "/index.html" {
        (dist.join("index.html"), "text/html; charset=utf-8")
    } else if path == "/favicon.svg" {
        (dist.join("favicon.svg"), "image/svg+xml")
    } else if path == "/favicon.ico" {
        (dist.join("favicon.ico"), "image/vnd.microsoft.icon")
    } else if let Some(asset_name) = path.strip_prefix("/assets/") {
        let Ok(clean) = sanitize_filename(asset_name) else {
            let _ = req.respond(json_response(
                400,
                serde_json::json!({"error": "invalid asset"}).to_string(),
                origin,
            ));
            return;
        };
        let m = mime_for_asset(&clean);
        (dist.join("assets").join(clean), m)
    } else {
        let _ = req.respond(json_response(
            404,
            serde_json::json!({"error": "not found"}).to_string(),
            origin,
        ));
        return;
    };

    let mut resp = if head_only {
        let Ok(meta) = fs::metadata(&file_path) else {
            let _ = req.respond(json_response(
                404,
                serde_json::json!({"error": "asset not found"}).to_string(),
                origin,
            ));
            return;
        };
        let len_str = meta.len().to_string();
        let mut r = Response::from_data(Vec::<u8>::new())
            .with_status_code(200)
            .with_chunked_threshold(usize::MAX);
        add_header_str(&mut r, b"Content-Length", len_str.as_bytes());
        r
    } else {
        let Ok(bytes) = fs::read(&file_path) else {
            let _ = req.respond(json_response(
                404,
                serde_json::json!({"error": "asset not found"}).to_string(),
                origin,
            ));
            return;
        };
        Response::from_data(bytes)
            .with_status_code(200)
            .with_chunked_threshold(usize::MAX)
    };
    add_header_str(&mut resp, b"Content-Type", mime.as_bytes());
    add_header_str(&mut resp, b"X-Content-Type-Options", b"nosniff");
    add_header_str(&mut resp, b"Cache-Control", static_cache_control(path));
    if mime.starts_with("text/html") {
        add_header_str(
            &mut resp,
            b"Content-Security-Policy",
            b"default-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; style-src 'self' 'unsafe-inline'; script-src 'self'; connect-src 'self'; font-src 'self' data:; object-src 'none'; frame-ancestors 'none'; base-uri 'self'",
        );
        add_header_str(&mut resp, b"Referrer-Policy", b"no-referrer");
    }
    let _ = req.respond(resp);
}

fn decode_data_url(raw: &str) -> Result<Vec<u8>, String> {
    let b64 = raw.split_once(',').map_or(raw, |(_, b)| b);
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| format!("invalid base64 payload: {e}"))
}

fn header_value<'a>(req: &'a Request, name: &'static str) -> Option<&'a str> {
    req.headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.as_str())
}

fn is_authorized(req: &Request, state: &BridgeState, allow_query_token: bool) -> bool {
    if let Some(tok) = header_value(req, "X-Reaper-Token") {
        if constant_time_eq(tok.trim(), &state.api_token) {
            return true;
        }
    }
    if let Some(cookie_hdr) = header_value(req, "Cookie") {
        if let Some(sess) = extract_cookie(cookie_hdr, "reaper_session") {
            if constant_time_eq(sess, &state.session_secret) {
                return true;
            }
        }
    }
    if allow_query_token {
        if let Some((_, query)) = req.url().split_once('?') {
            if let Some(tok) = extract_query_param(query, "token") {
                if constant_time_eq(tok.trim(), &state.api_token) {
                    return true;
                }
            }
        }
    }
    false
}

fn has_json_content_type(req: &Request) -> bool {
    header_value(req, "Content-Type")
        .is_some_and(|v| v.to_ascii_lowercase().starts_with("application/json"))
}

fn parse_if_match(req: &Request) -> Option<u64> {
    let raw = header_value(req, "If-Match")?;
    let trimmed = raw
        .trim()
        .trim_matches('"')
        .trim_start_matches("W/")
        .trim_matches('"');
    trimmed.parse::<u64>().ok()
}

fn serve_media(req: Request, raw_name: &str, origin: Option<&str>) {
    let clean = match sanitize_filename(raw_name) {
        Ok(n) => n,
        Err(e) => {
            let _ = req.respond(json_response(
                400,
                serde_json::json!({"error": e}).to_string(),
                origin,
            ));
            return;
        }
    };
    let path = media_dir().join(&clean);
    let Ok(mut file) = File::open(&path) else {
        let _ = req.respond(json_response(
            404,
            serde_json::json!({"error": "media not found"}).to_string(),
            origin,
        ));
        return;
    };
    let total_len = file.metadata().map_or(0, |m| m.len());
    let mime = if clean.ends_with(".mp4") {
        "video/mp4"
    } else if clean.ends_with(".mkv") {
        "video/x-matroska"
    } else if clean.ends_with(".webm") {
        "video/webm"
    } else if clean.ends_with(".png") {
        "image/png"
    } else if clean.ends_with(".jpg") || clean.ends_with(".jpeg") {
        "image/jpeg"
    } else if clean.ends_with(".webp") {
        "image/webp"
    } else if clean.ends_with(".opus") {
        "audio/ogg"
    } else {
        "application/octet-stream"
    };

    let range_hdr = header_value(&req, "Range").map(str::to_string);

    if let Some(range_val) = range_hdr.and_then(|v| v.strip_prefix("bytes=").map(str::to_string)) {
        if let Some((start_s, end_s)) = range_val.split_once('-') {
            let start_trim = start_s.trim();
            let end_trim = end_s.trim();
            let parsed_range: Option<(u64, u64)> = if total_len == 0 {
                None
            } else if start_trim.is_empty() {
                // Suffix range: `bytes=-N` means last N bytes of the file.
                end_trim
                    .parse::<u64>()
                    .ok()
                    .filter(|&n| n > 0)
                    .map(|n| (total_len.saturating_sub(n), total_len - 1))
            } else {
                start_trim.parse::<u64>().ok().and_then(|s| {
                    if s >= total_len {
                        None
                    } else {
                        let e = if end_trim.is_empty() {
                            total_len - 1
                        } else {
                            end_trim.parse::<u64>().ok()?.min(total_len - 1)
                        };
                        (s <= e).then_some((s, e))
                    }
                })
            };
            let Some((start, end)) = parsed_range else {
                let mut resp = Response::from_string(String::new()).with_status_code(416);
                let cr = format!("bytes */{total_len}");
                add_header_str(&mut resp, b"Content-Range", cr.as_bytes());
                add_cors_headers(&mut resp, origin);
                let _ = req.respond(resp);
                return;
            };
            let chunk_len = (end - start + 1).min(4 * 1024 * 1024);
            let actual_end = start + chunk_len - 1;
            let mut buf = vec![0u8; chunk_len as usize];
            if file.seek(SeekFrom::Start(start)).is_ok() && file.read_exact(&mut buf).is_ok() {
                let mut resp = Response::from_data(buf).with_status_code(206);
                add_header_str(&mut resp, b"Content-Type", mime.as_bytes());
                add_header_str(&mut resp, b"Accept-Ranges", b"bytes");
                let cr = format!("bytes {start}-{actual_end}/{total_len}");
                add_header_str(&mut resp, b"Content-Range", cr.as_bytes());
                add_cors_headers(&mut resp, origin);
                let _ = req.respond(resp);
                return;
            }
        }
    }

    let mut resp = Response::from_file(file).with_status_code(200);
    add_header_str(&mut resp, b"Content-Type", mime.as_bytes());
    add_header_str(&mut resp, b"Accept-Ranges", b"bytes");
    add_cors_headers(&mut resp, origin);
    let _ = req.respond(resp);
}

fn stream_events(req: Request, state: &BridgeState, origin: Option<&str>) -> io::Result<()> {
    let mut writer = req.into_writer();
    write!(
        writer,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nTransfer-Encoding: chunked\r\nX-Content-Type-Options: nosniff\r\n"
    )?;
    if let Some(origin) = origin {
        write!(
            writer,
            "Access-Control-Allow-Origin: {origin}\r\nAccess-Control-Allow-Credentials: true\r\nVary: Origin\r\n"
        )?;
    }
    write!(writer, "\r\n")?;
    let (mut last_status, mut last_catalog, mut last_export) = (None, None, None);
    loop {
        let mut events = String::new();
        {
            use std::fmt::Write as _;
            let mut snapshot = state
                .status_events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let status_seq = snapshot
                .observe(serde_json::to_value(state.ctrl.status()).map_err(io::Error::other)?);
            if last_status != Some(status_seq) {
                let data = serde_json::json!({"seq": status_seq, "status": snapshot.status});
                let _ = write!(events, "event: status\ndata: {data}\n\n");
                last_status = Some(status_seq);
            }
            let (catalog_seq, open_seq, open_project_id) = state.snapshot_sync();
            if last_catalog != Some(catalog_seq) {
                let data = serde_json::json!({
                    "seq": catalog_seq,
                    "catalog_seq": catalog_seq,
                    "open_seq": open_seq,
                    "open_project": open_project_id,
                });
                let _ = write!(events, "event: catalog\ndata: {data}\n\n");
                last_catalog = Some(catalog_seq);
            }
            let tracker = state
                .export_tracker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if last_export != Some(tracker.seq) && tracker.seq > 0 {
                let data = tracker.event();
                let _ = write!(events, "event: export\ndata: {data}\n\n");
                last_export = Some(tracker.seq);
            }
        }
        if events.is_empty() {
            events.push_str(": keepalive\n\n");
        }
        write!(writer, "{:x}\r\n{events}\r\n", events.len())?;
        writer.flush()?;
        state.touch();
        std::thread::sleep(EVENT_INTERVAL);
    }
}

fn publish_preview_mix(
    projects: &Path,
    rendered: &VideoProject,
    cfg: &reaper_audio::AudioMixConfig,
    preview: &Path,
) -> Result<u64, SaveError> {
    let previous_mix = serde_json::to_value(&rendered.audio_mix).map_err(io::Error::other)?;
    let rendered_mix = serde_json::to_value(cfg).map_err(io::Error::other)?;
    let unchanged_audio = |current: &VideoProject| {
        current.created_at == rendered.created_at
            && current.video_path == rendered.video_path
            && current.audio_tracks == rendered.audio_tracks
            && current.trim.start_ms == rendered.trim.start_ms
            && current.trim.end_ms == rendered.trim.end_ms
            && current.trim.cuts == rendered.trim.cuts
            && current.trim.speed == rendered.trim.speed
            && current.trim.speed_ramps == rendered.trim.speed_ramps
            && serde_json::to_value(&current.audio_mix)
                .is_ok_and(|mix| mix == previous_mix || mix == rendered_mix)
            && current.preview_audio_path == rendered.preview_audio_path
    };
    let mut result = Err(SaveError::Conflict {
        current: rendered.revision,
    });
    for _ in 0..MIX_SAVE_ATTEMPTS {
        let ReaperProject::Video(mut current) = load_project(projects, &rendered.id)? else {
            return Err(SaveError::Conflict { current: 0 });
        };
        let rev = current.revision;
        if !unchanged_audio(&current) {
            return Err(SaveError::Conflict { current: rev });
        }
        current.audio_mix = cfg.clone();
        current.preview_audio_path = Some(preview.to_string_lossy().into_owned());
        result = save_project_cas(projects, &ReaperProject::Video(current), Some(rev));
        if !matches!(result, Err(SaveError::Conflict { .. })) {
            break;
        }
    }
    result.map(|saved| saved.revision())
}

fn publish_captions(
    projects: &Path,
    transcribed: &VideoProject,
    cues: &[reaper_core::CaptionCue],
) -> Result<u64, SaveError> {
    let mut result = Err(SaveError::Conflict {
        current: transcribed.revision,
    });
    for _ in 0..MIX_SAVE_ATTEMPTS {
        let ReaperProject::Video(mut current) = load_project(projects, &transcribed.id)? else {
            return Err(SaveError::Conflict { current: 0 });
        };
        let rev = current.revision;
        if current.created_at != transcribed.created_at
            || current.video_path != transcribed.video_path
        {
            return Err(SaveError::Conflict { current: rev });
        }
        current.captions = cues.to_vec();
        current.show_captions = true;
        result = save_project_cas(projects, &ReaperProject::Video(current), Some(rev));
        if !matches!(result, Err(SaveError::Conflict { .. })) {
            break;
        }
    }
    result.map(|saved| saved.revision())
}

fn save_project_from_client(
    dir: &Path,
    project: &ReaperProject,
    expected: Option<u64>,
) -> Result<ReaperProject, SaveError> {
    let existing = match load_project(dir, project.id()) {
        Ok(p) => Some(p),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let expected = if expected.is_none() && project.revision() == 0 {
        existing.as_ref().map(|_| 0)
    } else {
        expected.or(Some(project.revision()))
    };
    let mut merged = project.clone();
    if let (ReaperProject::Video(ref mut vp), Some(ReaperProject::Video(ref prev))) =
        (&mut merged, existing.as_ref())
    {
        // Preserve server-owned background derivatives so an older client snapshot never erases them.
        if vp.proxy_path.is_none() {
            vp.proxy_path = prev.proxy_path.clone();
        }
        if vp.peaks_path.is_none() {
            vp.peaks_path = prev.peaks_path.clone();
        }
        if vp.poster_path.is_none() {
            vp.poster_path = prev.poster_path.clone();
        }
        if vp.preview_audio_path.is_none() {
            vp.preview_audio_path = prev.preview_audio_path.clone();
        }
        if vp.telemetry_path.is_none() {
            vp.telemetry_path = prev.telemetry_path.clone();
        }
        if vp.webcam_path == prev.webcam_path {
            if vp.camera_sync.is_none() {
                vp.camera_sync = prev.camera_sync.clone();
            }
            if vp.preview_video.is_none() {
                vp.preview_video = prev.preview_video.clone();
            }
            vp.camera_parts = prev.camera_parts.clone();
        }
        for tr in &mut vp.monitor_tracks {
            if tr.proxy_path.is_none() {
                if let Some(old_tr) = prev.monitor_tracks.iter().find(|o| o.name == tr.name) {
                    tr.proxy_path = old_tr.proxy_path.clone();
                }
            }
        }
    }
    save_project_cas(dir, &merged, expected)
}

fn project_save_error(err: SaveError, origin: Option<&str>) -> Response<io::Cursor<Vec<u8>>> {
    match err {
        SaveError::Conflict { current } => json_response(
            409,
            serde_json::json!({"error": "stale project revision", "current_revision": current})
                .to_string(),
            origin,
        ),
        SaveError::Io(e) if e.kind() == io::ErrorKind::NotFound => json_response(
            404,
            serde_json::json!({"error": e.to_string()}).to_string(),
            origin,
        ),
        SaveError::Io(e) => json_response(
            500,
            serde_json::json!({"error": e.to_string()}).to_string(),
            origin,
        ),
    }
}

/// Reads at most `limit` bytes, giving up once `deadline` passes between chunks.
fn read_bounded(
    reader: &mut dyn Read,
    limit: u64,
    deadline: Instant,
) -> Result<Vec<u8>, (u16, &'static str)> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        if Instant::now() > deadline {
            return Err((408, "the upload took too long"));
        }
        match reader.read(&mut chunk) {
            Ok(0) => return Ok(out),
            Ok(n) => {
                if (out.len() + n) as u64 > limit {
                    return Err((413, "the take is too large"));
                }
                out.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err((408, "the upload stalled"));
            }
            Err(_) => return Err((400, "the upload was interrupted")),
        }
    }
}

/// The socket a request arrived on, as a duplicate descriptor. tiny_http keeps its sockets
/// to itself and sets no read timeout, so a client that stops sending mid-upload would
/// hold the upload lane for good; a timeout set on the duplicate holds for the original,
/// since it is the same socket. Found among this process's descriptors by its addresses.
fn request_socket(peer: std::net::SocketAddr, local_port: u16) -> Option<std::net::TcpStream> {
    use rustix::process::{getpid, pidfd_getfd, pidfd_open, PidfdFlags, PidfdGetfdFlags};
    let me = pidfd_open(getpid(), PidfdFlags::empty()).ok()?;
    fs::read_dir("/proc/self/fd")
        .ok()?
        .flatten()
        .find_map(|entry| {
            let link = fs::read_link(entry.path()).ok()?;
            if !link.to_string_lossy().starts_with("socket:") {
                return None;
            }
            let fd = entry.file_name().to_str()?.parse().ok()?;
            let dup = pidfd_getfd(&me, fd, PidfdGetfdFlags::empty()).ok()?;
            let stream = std::net::TcpStream::from(dup);
            let ours =
                stream.peer_addr().ok()? == peer && stream.local_addr().ok()?.port() == local_port;
            ours.then_some(stream)
        })
}

/// Reads at most `max` bytes of a request body as `read_bounded` does, giving up after
/// `stall` without a byte.
fn read_upload(
    req: &mut Request,
    local_port: u16,
    stall: Duration,
    max: u64,
) -> Result<Vec<u8>, (u16, &'static str)> {
    let socket = req
        .remote_addr()
        .copied()
        .and_then(|peer| request_socket(peer, local_port));
    if let Some(s) = &socket {
        let _ = s.set_read_timeout(Some(stall));
    }
    let read = read_bounded(req.as_reader(), max, Instant::now() + UPLOAD_DEADLINE);
    if let Some(s) = &socket {
        let _ = s.set_read_timeout(None);
    }
    read
}

fn is_png_body(req: &Request) -> bool {
    header_value(req, "Content-Type")
        .and_then(|v| v.split(';').next())
        .is_some_and(|essence| essence.trim().eq_ignore_ascii_case("image/png"))
}

/// Copies (when asked) and saves a finished screenshot under a name that never overwrites.
fn png_export_response(
    dir: &Path,
    bytes: &[u8],
    safe_name: &str,
    copy: bool,
    origin: Option<&str>,
) -> Response<io::Cursor<Vec<u8>>> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return json_response(
            400,
            serde_json::json!({"error": "invalid PNG image data"}).to_string(),
            origin,
        );
    }
    let copied = copy && copy_png_bytes_to_clipboard(bytes).is_ok();
    match write_unique_png(dir, safe_name, bytes) {
        Ok(out) => json_response(
            200,
            serde_json::json!({"path": out.to_string_lossy(), "copied": copied}).to_string(),
            origin,
        ),
        Err(e) => json_response(500, serde_json::json!({"error": e}).to_string(), origin),
    }
}

/// `POST /api/export/png?filename=<name>&copy=1` with the PNG itself as the body, so the
/// studio sends bytes rather than a base64 data URL.
fn save_png_upload(
    dir: &Path,
    req: &mut Request,
    query: Option<&str>,
    local_port: u16,
    origin: Option<&str>,
) -> Response<io::Cursor<Vec<u8>>> {
    let fail = |status: u16, msg: &str| {
        json_response(
            status,
            serde_json::json!({"error": msg}).to_string(),
            origin,
        )
    };
    let raw_name = query
        .and_then(|q| extract_query_param(q, "filename"))
        .map_or_else(
            || format!("reaper-shot-{}.png", epoch_secs()),
            str::to_string,
        );
    let safe_name = match sanitize_filename(&raw_name) {
        Ok(name) => name,
        Err(e) => return fail(400, &e),
    };
    let copy = query
        .and_then(|q| extract_query_param(q, "copy"))
        .is_some_and(|v| v == "1" || v == "true");
    if req
        .body_length()
        .is_some_and(|n| n as u64 > PNG_UPLOAD_MAX_BYTES)
    {
        return fail(413, "the picture is too large");
    }
    match read_upload(req, local_port, UPLOAD_STALL, PNG_UPLOAD_MAX_BYTES) {
        Ok(bytes) => png_export_response(dir, &bytes, &safe_name, copy, origin),
        Err((413, _)) => fail(413, "the picture is too large"),
        Err((status, msg)) => fail(status, msg),
    }
}

fn voiceover_extension(content_type: Option<&str>) -> Option<&'static str> {
    let essence = content_type?.split(';').next()?.trim().to_ascii_lowercase();
    match essence.as_str() {
        "audio/webm" => Some("webm"),
        "audio/ogg" => Some("ogg"),
        _ => None,
    }
}

/// `POST /api/media/voiceover?project=<id>` with the take's bytes as the body.
fn save_voiceover(
    req: &mut Request,
    query: Option<&str>,
    local_port: u16,
    origin: Option<&str>,
) -> Response<io::Cursor<Vec<u8>>> {
    let fail = |status: u16, msg: &str| {
        json_response(
            status,
            serde_json::json!({"error": msg}).to_string(),
            origin,
        )
    };
    let Some(ext) = voiceover_extension(header_value(req, "Content-Type")) else {
        return fail(415, "Content-Type must be audio/webm or audio/ogg");
    };
    let Some(safe_id) = query
        .and_then(|q| extract_query_param(q, "project"))
        .and_then(|raw| validate_project_id(raw).ok())
    else {
        return fail(400, "missing or invalid project");
    };
    if !matches!(
        load_project(&projects_dir(), &safe_id),
        Ok(ReaperProject::Video(_))
    ) {
        return fail(404, "that recording no longer exists");
    }
    if req
        .body_length()
        .is_some_and(|n| n as u64 > VOICEOVER_MAX_BYTES)
    {
        return fail(413, "the take is too large");
    }
    let bytes = match read_upload(req, local_port, UPLOAD_STALL, VOICEOVER_MAX_BYTES) {
        Ok(bytes) if bytes.is_empty() => return fail(400, "the recording is empty"),
        Ok(bytes) => bytes,
        Err((status, msg)) => return fail(status, msg),
    };
    let out = media_dir().join(format!("{safe_id}.{}.{ext}", new_id("vo")));
    match write_file_durable(&out, &bytes) {
        Ok(()) => json_response(
            200,
            serde_json::json!({"path": out.to_string_lossy(), "bytes": bytes.len()}).to_string(),
            origin,
        ),
        Err(e) => fail(500, &e.to_string()),
    }
}

/// `DELETE /api/media/voiceover?project=<id>&file=<name>`: removes a take the person
/// discarded before it reached the project. A take the project still uses stays.
fn delete_voiceover(query: Option<&str>, origin: Option<&str>) -> Response<io::Cursor<Vec<u8>>> {
    let reply =
        |status: u16, body: serde_json::Value| json_response(status, body.to_string(), origin);
    let param = |key| query.and_then(|q| extract_query_param(q, key));
    let Some(safe_id) = param("project").and_then(|raw| validate_project_id(raw).ok()) else {
        return reply(
            400,
            serde_json::json!({"error": "missing or invalid project"}),
        );
    };
    let Some(name) = param("file") else {
        return reply(400, serde_json::json!({"error": "missing file"}));
    };
    let video = match load_project(&projects_dir(), &safe_id) {
        Ok(ReaperProject::Video(video)) => video,
        _ => {
            return reply(
                404,
                serde_json::json!({"error": "that recording no longer exists"}),
            )
        }
    };
    match reaper_core::project::remove_discarded_take(&media_dir(), &video, name) {
        Ok(TakeRemoval::Removed | TakeRemoval::AlreadyGone) => {
            reply(200, serde_json::json!({"ok": true}))
        }
        Ok(TakeRemoval::StillInProject) => reply(
            409,
            serde_json::json!({"error": "the take is still in the project"}),
        ),
        Ok(TakeRemoval::NotATake) => reply(
            400,
            serde_json::json!({"error": "not a take of this recording"}),
        ),
        Err(e) => reply(500, serde_json::json!({"error": e.to_string()})),
    }
}

fn audio_mix(
    state: &BridgeState,
    id: &str,
    override_config: Option<reaper_audio::AudioMixConfig>,
    origin: Option<&str>,
) -> Response<io::Cursor<Vec<u8>>> {
    let projects = projects_dir();
    let video = match load_project(&projects, id) {
        Ok(ReaperProject::Video(video)) => video,
        Ok(_) => {
            return json_response(
                400,
                r#"{"error":"audio mix requires a video project"}"#.into(),
                origin,
            )
        }
        Err(e) => return project_save_error(e.into(), origin),
    };
    let cfg = override_config.as_ref().unwrap_or(&video.audio_mix);
    let edl = reaper_scene::EditDecisionList::build_with_ramps(
        video.trim.start_ms,
        video.trim.end_ms,
        &video.trim.cuts,
        video.trim.speed,
        &video.trim.speed_ramps,
    );
    let media = media_dir();
    let name = format!("{}.opus", new_id("preview-mix"));
    let temp = media.join(format!(".{name}"));
    let output = media.join(name);
    let owned = reaper_core::project::owned_voiceovers(cfg);
    let loudness = match reaper_audio::render_studio_mix_with_tracks(
        Path::new(&video.video_path),
        &edl,
        &owned,
        &video.audio_tracks,
        &temp,
    ) {
        Ok(loudness) => loudness,
        Err(e) => {
            let _ = fs::remove_file(&temp);
            return json_response(
                400,
                serde_json::json!({"error": e.to_string()}).to_string(),
                origin,
            );
        }
    };
    if let Err(e) = fs::rename(&temp, &output) {
        let _ = fs::remove_file(&temp);
        return json_response(
            500,
            serde_json::json!({"error": format!("failed to publish preview mix: {e}")}).to_string(),
            origin,
        );
    }
    let revision = match publish_preview_mix(&projects, &video, cfg, &output) {
        Ok(revision) => revision,
        Err(e) => {
            let _ = fs::remove_file(&output);
            return project_save_error(e, origin);
        }
    };
    state.bump_catalog();
    json_ok(
        &serde_json::json!({
            "preview_audio_path": output,
            "revision": revision,
            "lufs": finite(loudness.integrated_lufs),
            "loudness": finite(loudness.integrated_lufs).map(|lufs| serde_json::json!({
                "integrated_lufs": lufs,
                "true_peak_dbtp": finite(loudness.true_peak_dbtp),
            })),
        }),
        origin,
    )
}

/// A measurement rounded to a tenth, or nothing when there was none.
fn finite(v: f64) -> Option<f64> {
    v.is_finite().then(|| (v * 10.0).round() / 10.0)
}

/// A note sent to `POST /api/notes`. With no `project_id` it goes to the take recording
/// now, and with no `ts_ms` it lands at that take's current moment.
#[derive(Debug, Deserialize)]
struct NotePayload {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    ts_ms: Option<u64>,
    #[serde(default = "default_note_kind")]
    kind: NoteKind,
    #[serde(default)]
    text: String,
    #[serde(default = "default_note_source")]
    source: String,
}

fn default_note_kind() -> NoteKind {
    NoteKind::Note
}

fn default_note_source() -> String {
    "api".into()
}

/// The take recording now: its project and how far in it is (pauses left out).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveTake {
    project_id: String,
    elapsed_ms: u64,
}

fn active_take(status: &RecordingStatus) -> Option<ActiveTake> {
    if !status.recording {
        return None;
    }
    Some(ActiveTake {
        project_id: status.active_project_id.clone()?,
        elapsed_ms: status.elapsed_ms,
    })
}

type NotesReply = Result<serde_json::Value, (u16, String)>;

/// The project a notes request is about and its notes file: the one named (a checked id
/// of a saved project or the take recording now) or else the take recording now.
fn notes_target(
    projects: &Path,
    requested: Option<&str>,
    active: Option<&ActiveTake>,
) -> Result<(String, PathBuf, bool), (u16, String)> {
    let id = match requested.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => validate_project_id(raw).map_err(|e| (400, e))?,
        None => active
            .map(|a| a.project_id.clone())
            .ok_or_else(|| (409, "no active recording".to_string()))?,
    };
    let recording = active.is_some_and(|a| a.project_id == id);
    if !recording && !project_file(projects, &id).is_ok_and(|p| p.is_file()) {
        return Err((404, "project not found".into()));
    }
    let path = notes::project_notes_path(projects, &id).map_err(|e| (400, e))?;
    Ok((id, path, recording))
}

fn add_note(projects: &Path, body: &str, active: Option<&ActiveTake>) -> NotesReply {
    let payload: NotePayload =
        serde_json::from_str(body).map_err(|e| (400, format!("invalid note: {e}")))?;
    let (id, path, recording) = notes_target(projects, payload.project_id.as_deref(), active)?;
    let ts_ms = match (payload.ts_ms, active) {
        (Some(ts), _) => ts,
        (None, Some(take)) if recording => take.elapsed_ms,
        _ => {
            return Err((
                400,
                "ts_ms is needed for a take that isn't recording".into(),
            ))
        }
    };
    let note = Note::new(ts_ms, payload.kind, &payload.text, &payload.source)
        .map_err(|e| (400, e.to_string()))?;
    notes::append_note(&path, &note).map_err(|e| {
        eprintln!("reaper-bridge: couldn't append a note for {id}: {e}");
        (500, "couldn't save the note".to_string())
    })?;
    Ok(serde_json::json!({"project_id": id, "recording": recording, "note": note}))
}

fn list_notes(projects: &Path, query: Option<&str>, active: Option<&ActiveTake>) -> NotesReply {
    let requested = query.and_then(|q| {
        extract_query_param(q, "project_id").or_else(|| extract_query_param(q, "project"))
    });
    let (id, path, recording) = notes_target(projects, requested, active)?;
    let list = notes::read_notes(&path).map_err(|e| {
        eprintln!("reaper-bridge: couldn't read the notes for {id}: {e}");
        (500, "couldn't read the notes".to_string())
    })?;
    Ok(serde_json::json!({
        "project_id": id,
        "recording": recording,
        "chapters": notes::chapters(&list),
        "notes": list,
    }))
}

fn notes_response(reply: NotesReply, origin: Option<&str>) -> Response<io::Cursor<Vec<u8>>> {
    match reply {
        Ok(value) => json_response(200, value.to_string(), origin),
        Err((status, error)) => json_response(
            status,
            serde_json::json!({ "error": error }).to_string(),
            origin,
        ),
    }
}

fn handle_request(mut req: Request, state: Arc<BridgeState>) {
    state.touch();
    let _in_flight = InFlight::enter(&state.in_flight);

    let Some(host) = header_value(&req, "Host") else {
        let _ = req.respond(json_response(
            403,
            serde_json::json!({"error": "missing Host header"}).to_string(),
            None,
        ));
        return;
    };
    if !is_valid_host(host, state.port) {
        let _ = req.respond(json_response(
            403,
            serde_json::json!({"error": "disallowed Host header"}).to_string(),
            None,
        ));
        return;
    }

    let raw_origin = header_value(&req, "Origin").map(str::to_string);
    let origin = raw_origin
        .as_deref()
        .filter(|o| is_allowed_origin(o, state.port))
        .map(str::to_string);
    let origin_ref = origin.as_deref();

    if *req.method() == Method::Options {
        let _ = req.respond(json_response(204, String::new(), origin_ref));
        return;
    }

    let full_url = req.url().to_string();
    let (path_str, query_opt) = match full_url.split_once('?') {
        Some((p, q)) => (p.to_string(), Some(q.to_string())),
        None => (full_url.clone(), None),
    };
    let method = req.method().clone();

    if method == Method::Get && path_str == "/api/health" {
        let _ = req.respond(json_response(200, r#"{"ok":true}"#.into(), origin_ref));
        return;
    }

    if method == Method::Get && path_str == "/api/version" {
        let resp = json_response(
            200,
            serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "pid": std::process::id(),
                "port": state.port,
            })
            .to_string(),
            origin_ref,
        );
        let _ = req.respond(resp);
        return;
    }

    // One-time browser bootstrap code: GET /?code=...[&project=...] -> Set-Cookie HttpOnly + 303 redirect
    if method == Method::Get && (path_str == "/" || path_str == "/index.html") {
        if let Some(code) = query_opt
            .as_deref()
            .and_then(|q| extract_query_param(q, "code"))
        {
            if state.consume_one_time_code(code) {
                let mut resp = Response::from_string(String::new()).with_status_code(303);
                let cookie = format!(
                    "reaper_session={}; HttpOnly; SameSite=Strict; Path=/",
                    state.session_secret
                );
                let redirect_target = query_opt
                    .as_deref()
                    .and_then(|q| extract_query_param(q, "project"))
                    .and_then(|raw| validate_project_id(raw).ok())
                    .map(|safe_id| format!("/?project={safe_id}"))
                    .unwrap_or_else(|| "/".to_string());
                add_header_str(&mut resp, b"Set-Cookie", cookie.as_bytes());
                add_header_str(&mut resp, b"Location", redirect_target.as_bytes());
                add_header_str(&mut resp, b"Cache-Control", b"no-store");
                let _ = req.respond(resp);
                return;
            }
            let _ = req.respond(json_response(
                401,
                serde_json::json!({"error": "invalid or expired sign-in code"}).to_string(),
                origin_ref,
            ));
            return;
        }
    }

    if matches!(method, Method::Get | Method::Head) && !path_str.starts_with("/api/") {
        serve_static(req, &path_str, origin_ref, method == Method::Head);
        return;
    }

    let is_mutating = matches!(method, Method::Post | Method::Put | Method::Delete);
    if is_mutating {
        let sec_fetch = header_value(&req, "Sec-Fetch-Site");
        if let Err(msg) = validate_browser_csrf(raw_origin.as_deref(), sec_fetch, state.port) {
            let _ = req.respond(json_response(
                403,
                serde_json::json!({"error": msg}).to_string(),
                origin_ref,
            ));
            return;
        }
    }

    // Exchange endpoint does not require an existing cookie, only a valid one-time code.
    if method == Method::Post && path_str == "/api/auth/exchange" {
        if !has_json_content_type(&req) {
            let _ = req.respond(json_response(
                415,
                serde_json::json!({"error": "Content-Type must be application/json"}).to_string(),
                origin_ref,
            ));
            return;
        }
        let mut buf = Vec::new();
        if req.as_reader().take(4096).read_to_end(&mut buf).is_err() {
            let _ = req.respond(json_response(
                400,
                serde_json::json!({"error": "unreadable body"}).to_string(),
                origin_ref,
            ));
            return;
        }
        let parsed = serde_json::from_slice::<ExchangeCodePayload>(&buf);
        match parsed {
            Ok(payload) if state.consume_one_time_code(&payload.code) => {
                let mut resp =
                    json_response(200, serde_json::json!({"ok": true}).to_string(), origin_ref);
                let cookie = format!(
                    "reaper_session={}; HttpOnly; SameSite=Strict; Path=/",
                    state.session_secret
                );
                add_header_str(&mut resp, b"Set-Cookie", cookie.as_bytes());
                let _ = req.respond(resp);
            }
            _ => {
                let _ = req.respond(json_response(
                    401,
                    serde_json::json!({"error": "invalid or expired code"}).to_string(),
                    origin_ref,
                ));
            }
        }
        return;
    }

    let is_media_get = method == Method::Get && path_str.starts_with("/api/media/");
    let is_events_get = method == Method::Get && path_str == "/api/events";
    if !is_authorized(&req, &state, is_media_get || is_events_get) {
        let _ = req.respond(json_response(
            401,
            serde_json::json!({"error": "missing or invalid authentication"}).to_string(),
            origin_ref,
        ));
        return;
    }

    if method == Method::Get && path_str == "/api/events" {
        let _ = stream_events(req, &state, origin_ref);
        return;
    }

    if is_media_get {
        let name = path_str.trim_start_matches("/api/media/");
        serve_media(req, name, origin_ref);
        return;
    }

    if method == Method::Post && path_str == "/api/media/voiceover" {
        let resp = save_voiceover(&mut req, query_opt.as_deref(), state.port, origin_ref);
        let _ = req.respond(resp);
        return;
    }

    if method == Method::Post && path_str == "/api/export/png" && is_png_body(&req) {
        let resp = save_png_upload(
            &screenshots_dir(),
            &mut req,
            query_opt.as_deref(),
            state.port,
            origin_ref,
        );
        let _ = req.respond(resp);
        return;
    }

    if (method == Method::Post || method == Method::Put) && !has_json_content_type(&req) {
        let _ = req.respond(json_response(
            415,
            serde_json::json!({"error": "Content-Type must be application/json"}).to_string(),
            origin_ref,
        ));
        return;
    }

    let max_body: u64 = if path_str == "/api/media/webcam"
        || path_str == "/api/export/png"
        || path_str == "/api/ocr"
    {
        32 * 1024 * 1024
    } else {
        2 * 1024 * 1024
    };
    let mut limited = Vec::new();
    if req
        .as_reader()
        .take(max_body + 1)
        .read_to_end(&mut limited)
        .is_err()
    {
        let _ = req.respond(json_response(
            400,
            serde_json::json!({"error": "unreadable body"}).to_string(),
            origin_ref,
        ));
        return;
    }
    if (limited.len() as u64) > max_body {
        let _ = req.respond(json_response(
            413,
            serde_json::json!({"error": "request payload too large"}).to_string(),
            origin_ref,
        ));
        return;
    }
    let body = String::from_utf8_lossy(&limited).into_owned();
    let if_match = parse_if_match(&req);

    let resp = match (method, path_str.as_str()) {
        (Method::Post, "/api/auth/code") => match state.mint_one_time_code() {
            Ok(code) => json_response(
                200,
                serde_json::json!({"code": code, "expires_in": CODE_TTL_SECS}).to_string(),
                origin_ref,
            ),
            Err(e) => json_response(500, serde_json::json!({"error": e}).to_string(), origin_ref),
        },
        (Method::Get, "/api/capabilities") => json_ok(&state.ctrl.capabilities(), origin_ref),
        (Method::Get, "/api/windows") => json_ok(&state.ctrl.windows(), origin_ref),
        (Method::Get, "/api/cameras") => json_ok(&list_cameras(), origin_ref),
        (Method::Get, "/api/audio") => json_ok(&state.ctrl.audio_inventory(), origin_ref),
        (Method::Get, "/api/audio/level") => {
            let query = req.url().split_once('?').map_or("", |(_, q)| q);
            let want_live =
                query.split('&').any(|pair| pair == "live=1") || state.ctrl.status().recording;
            let asked = extract_query_param(query, "device");
            let source = state
                .ctrl
                .recording_mic()
                .or_else(|| asked.and_then(meter_source).map(str::to_string));
            json_ok(
                &read_audio_level_snapshot(&state.mic_meter, want_live, source.as_deref()),
                origin_ref,
            )
        }
        (Method::Get, "/api/wallpaper") => match detect_current_wallpaper() {
            Some(wp) => match import_backdrop_image_to_media(&wp) {
                Ok(media_path) => json_ok(
                    &serde_json::json!({ "path": media_path, "source": wp.to_string_lossy() }),
                    origin_ref,
                ),
                Err(e) => json_response(500, serde_json::json!({"error": e}).to_string(), origin_ref),
            },
            None => json_response(
                404,
                serde_json::json!({"error": "No wallpaper found. Reaper reads the current one from awww or swww."}).to_string(),
                origin_ref,
            ),
        },
        (Method::Post, "/api/dialog/pick-audio") => json_ok(&pick_audio(), origin_ref),
        (Method::Post, "/api/dialog/pick-image") => json_ok(&pick_image(), origin_ref),
        (Method::Post, "/api/clipboard/copy-file") => {
            match serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("path").and_then(|p| p.as_str()).map(str::to_owned))
                .filter(|p| !p.is_empty())
            {
                Some(path) => match copy_file_uri_to_clipboard(Path::new(&path), &clipboard_roots()) {
                    Ok(()) => json_ok(&serde_json::json!({"ok": true}), origin_ref),
                    Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
                },
                None => json_response(
                    400,
                    serde_json::json!({"error": "missing path"}).to_string(),
                    origin_ref,
                ),
            }
        }
        (Method::Post, "/api/screenshot/scroll-stitch") => {
            match parse_scroll_frames(&body, &scroll_frame_roots()) {
                Ok(paths) => {
                    let id = new_id("shot");
                    let dest = media_dir().join(format!("{id}.png"));
                    let saved = stitch_png_files(&paths, &dest).map_err(|e| (400, e)).and_then(
                        |(w, h)| {
                            let proj = ScreenshotProject {
                                id: id.clone(),
                                revision: 1,
                                title: "Scroll Capture".into(),
                                created_at: now_iso(),
                                image_path: dest.to_string_lossy().into_owned(),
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
                            save_project_cas(&projects_dir(), &ReaperProject::Screenshot(proj), None)
                                .map_err(|e| (500, e.to_string()))
                        },
                    );
                    match saved {
                        Ok(saved) => {
                            state.bump_catalog();
                            json_ok(&saved, origin_ref)
                        }
                        Err((status, e)) => {
                            let _ = fs::remove_file(&dest);
                            json_response(status, serde_json::json!({"error": e}).to_string(), origin_ref)
                        }
                    }
                }
                Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
            }
        }
        (Method::Post, p) if p.starts_with("/api/projects/") && p.ends_with("/transcribe") => {
            let id = p
                .trim_start_matches("/api/projects/")
                .trim_end_matches("/transcribe");
            let projects = projects_dir();
            let draft = serde_json::from_str::<TranscribePayload>(&body)
                .unwrap_or_default()
                .draft;
            match load_project(&projects, id) {
                Ok(ReaperProject::Video(v)) => match transcribe_video_project(&v) {
                    Ok(cues) if cues.is_empty() => json_response(
                        422,
                        serde_json::json!({"error": "No speech was recognized; your captions were left unchanged"})
                            .to_string(),
                        origin_ref,
                    ),
                    Ok(cues) if draft => json_ok(
                        &serde_json::json!({"captions": cues, "draft": true}),
                        origin_ref,
                    ),
                    Ok(cues) => match publish_captions(&projects, &v, &cues) {
                        Ok(revision) => {
                            state.bump_catalog();
                            json_ok(
                                &serde_json::json!({"captions": cues, "revision": revision}),
                                origin_ref,
                            )
                        }
                        Err(e) => project_save_error(e, origin_ref),
                    },
                    Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
                },
                Ok(_) => json_response(
                    400,
                    serde_json::json!({"error": "transcribe requires a video project"}).to_string(),
                    origin_ref,
                ),
                Err(e) => json_response(404, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
            }
        }
        (Method::Get, "/api/export/status") => {
            let ev = state
                .export_tracker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .event();
            json_ok(&ev, origin_ref)
        }
        (Method::Post, "/api/export/video/start") => match serde_json::from_str::<ExportPayload>(&body) {
            Ok(payload) => match load_project(&projects_dir(), &payload.project_id) {
                Ok(ReaperProject::Video(v)) => {
                    if let Some(exp_rev) = payload.expected_revision {
                        if v.revision != exp_rev {
                            let _ = req.respond(json_response(
                                409,
                                serde_json::json!({
                                    "error": "stale project revision before export",
                                    "current_revision": v.revision
                                })
                                .to_string(),
                                origin_ref,
                            ));
                            return;
                        }
                    }
                    let (job, cancel) = match state.begin_export(&v.id) {
                        Ok(claimed) => claimed,
                        Err(refusal) => {
                            let error = match refusal {
                                ExportRefusal::Recording => "cannot run export while a recording is active",
                                ExportRefusal::Busy => {
                                    "Another export is still running; wait for it or cancel it first"
                                }
                            };
                            let _ = req.respond(json_response(
                                409,
                                serde_json::json!({"error": error}).to_string(),
                                origin_ref,
                            ));
                            return;
                        }
                    };
                    state
                        .export_tracker
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .describe(job, v.revision, payload.options.preset);
                    let st_bg = Arc::clone(&state);
                    let opts_bg = payload.options;
                    let accept_gaps = payload.accept_fallback_gaps;
                    let project_id = v.id.clone();
                    let revision = v.revision;
                    let preset = opts_bg.preset;
                    std::thread::spawn(move || {
                        let checked = export_video_checked(&v, &opts_bg, accept_gaps, &cancel, |progress| {
                            st_bg
                                .export_tracker
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .update(job, progress);
                        });
                        st_bg
                            .export_tracker
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .finish_checked(job, checked);
                    });
                    json_response(
                        202,
                        serde_json::json!({
                            "job": job,
                            "active": true,
                            "project_id": project_id,
                            "revision": revision,
                            "preset": preset,
                        })
                        .to_string(),
                        origin_ref,
                    )
                }
                _ => json_response(404, serde_json::json!({"error": "video project not found"}).to_string(), origin_ref),
            },
            Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
        },
        (Method::Post, "/api/export/cancel") => {
            let asked = serde_json::from_str::<CancelPayload>(&body).ok().and_then(|c| c.job);
            let job = state
                .export_tracker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .request_cancel(asked);
            json_ok(&serde_json::json!({"cancelled": job.is_some(), "job": job}), origin_ref)
        }
        (Method::Get, "/api/status") => json_ok(&state.ctrl.status(), origin_ref),
        (Method::Post, "/api/notes") => notes_response(
            add_note(&projects_dir(), &body, active_take(&state.ctrl.status()).as_ref()),
            origin_ref,
        ),
        (Method::Get, "/api/notes") => notes_response(
            list_notes(
                &projects_dir(),
                query_opt.as_deref(),
                active_take(&state.ctrl.status()).as_ref(),
            ),
            origin_ref,
        ),
        (Method::Get, "/api/appearance") => json_ok(
            &serde_json::json!({"mode": state_home().as_deref().and_then(desktop_appearance)}),
            origin_ref,
        ),
        (Method::Get, "/api/projects") => json_ok(&list_projects_full(&projects_dir()), origin_ref),
        (Method::Get, "/api/presets") => json_ok(&presets::list_presets(&presets::presets_dir()), origin_ref),
        (Method::Post, "/api/presets") => match serde_json::from_str::<presets::NewPreset>(&body) {
            Ok(new) => match presets::save_preset(&presets::presets_dir(), new) {
                Ok(saved) => json_ok(&saved, origin_ref),
                Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
            },
            Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
        },
        (Method::Delete, p) if p.starts_with("/api/presets/") => {
            let id = p.trim_start_matches("/api/presets/");
            match presets::delete_preset(&presets::presets_dir(), id) {
                Ok(deleted) => json_ok(&serde_json::json!({"deleted": deleted}), origin_ref),
                Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
            }
        }
        (Method::Get, p)
            if p.starts_with("/api/projects/")
                && (p.ends_with("/captions.srt") || p.ends_with("/captions.vtt")) =>
        {
            let vtt = p.ends_with(".vtt");
            let id = p
                .trim_start_matches("/api/projects/")
                .trim_end_matches(if vtt { "/captions.vtt" } else { "/captions.srt" });
            match validate_project_id(id).map(|safe| (load_project(&projects_dir(), &safe), safe)) {
                Ok((Ok(ReaperProject::Video(vp)), safe)) => {
                    let edl = reaper_audio::EditDecisionList::build_with_ramps(
                        vp.trim.start_ms,
                        vp.trim.end_ms,
                        &vp.trim.cuts,
                        vp.trim.speed,
                        &vp.trim.speed_ramps,
                    );
                    let (body, mime, ext) = if vtt {
                        (export_captions_vtt(&vp.captions, &edl), "text/vtt; charset=utf-8", "vtt")
                    } else {
                        (
                            export_captions_srt(&vp.captions, &edl),
                            "application/x-subrip; charset=utf-8",
                            "srt",
                        )
                    };
                    let mut r = Response::from_string(body).with_status_code(200);
                    add_header_str(&mut r, b"Content-Type", mime.as_bytes());
                    let disp = format!("attachment; filename=\"{safe}.{ext}\"");
                    add_header_str(&mut r, b"Content-Disposition", disp.as_bytes());
                    add_header_str(&mut r, b"X-Content-Type-Options", b"nosniff");
                    add_header_str(&mut r, b"Cache-Control", b"no-store");
                    add_cors_headers(&mut r, origin_ref);
                    r
                }
                Ok((Ok(_), _)) => json_response(
                    400,
                    serde_json::json!({"error": "captions export requires a video project"})
                        .to_string(),
                    origin_ref,
                ),
                Ok((Err(e), _)) => {
                    json_response(404, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref)
                }
                Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
            }
        }
        (Method::Get, p) if p.starts_with("/api/projects/") && p.ends_with("/peaks") => {
            let id = p
                .trim_start_matches("/api/projects/")
                .trim_end_matches("/peaks");
            match load_project(&projects_dir(), id) {
                Ok(ReaperProject::Video(vp)) => json_response(
                    200,
                    project_peaks_json(&vp, &media_dir()).unwrap_or_else(|| "null".into()),
                    origin_ref,
                ),
                Ok(_) => json_response(200, "null".into(), origin_ref),
                Err(e) => json_response(404, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
            }
        }
        (Method::Get, p) if p.starts_with("/api/projects/") && p.ends_with("/filmstrip") => {
            let id = p
                .trim_start_matches("/api/projects/")
                .trim_end_matches("/filmstrip");
            match load_project(&projects_dir(), id) {
                Ok(ReaperProject::Video(vp)) => {
                    let (status, body) = project_filmstrip_response(&vp, &media_dir());
                    json_response(status, body, origin_ref)
                }
                Ok(_) => json_response(200, "null".into(), origin_ref),
                Err(e) => json_response(404, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
            }
        }
        (Method::Get, p) if p.starts_with("/api/projects/") && p.ends_with("/telemetry") => {
            let id = p
                .trim_start_matches("/api/projects/")
                .trim_end_matches("/telemetry");
            match load_project_telemetry(&projects_dir(), id) {
                Ok(Some(tel)) => json_ok(&tel, origin_ref),
                Ok(None) => json_response(200, "null".into(), origin_ref),
                Err(e) => json_response(404, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
            }
        }
        (Method::Get, p) if p.starts_with("/api/projects/") => {
            let id = p.trim_start_matches("/api/projects/");
            match load_project(&projects_dir(), id) {
                Ok(proj) => {
                    let mut r = json_ok(&proj, origin_ref);
                    let etag = format!("\"{}\"", proj.revision());
                    add_header_str(&mut r, b"ETag", etag.as_bytes());
                    r
                }
                Err(e) => json_response(404, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
            }
        }
        (Method::Get, "/api/studio/sync") => {
            let (seq, open_seq, open_project) = state.snapshot_sync();
            json_response(
                200,
                serde_json::json!({
                    "seq": seq,
                    "open_seq": open_seq,
                    "open_project": open_project,
                })
                .to_string(),
                origin_ref,
            )
        }
        (Method::Post, "/api/studio/open") => {
            match serde_json::from_str::<StudioOpenPayload>(&body) {
                Ok(payload) => match payload.project_id.filter(|s| !s.is_empty()) {
                    Some(raw_id) => match validate_project_id(&raw_id) {
                        Ok(safe_id) => {
                            state.request_open_project(Some(safe_id));
                            json_response(200, serde_json::json!({"ok": true}).to_string(), origin_ref)
                        }
                        Err(e) => json_response(
                            400,
                            serde_json::json!({"error": e}).to_string(),
                            origin_ref,
                        ),
                    },
                    None => {
                        state.request_open_project(None);
                        json_response(200, serde_json::json!({"ok": true}).to_string(), origin_ref)
                    }
                },
                Err(e) => json_response(
                    400,
                    serde_json::json!({"error": format!("invalid json: {e}")}).to_string(),
                    origin_ref,
                ),
            }
        }
        (Method::Post | Method::Put, "/api/projects") => match serde_json::from_str::<ReaperProject>(&body) {
            Ok(proj) => match save_project_from_client(&projects_dir(), &proj, if_match) {
                Ok(saved) => {
                    state.bump_catalog();
                    let mut r = json_ok(&saved, origin_ref);
                    let etag = format!("\"{}\"", saved.revision());
                    add_header_str(&mut r, b"ETag", etag.as_bytes());
                    r
                }
                Err(SaveError::Conflict { current }) => json_response(
                    409,
                    serde_json::json!({"error": "stale project revision", "current_revision": current}).to_string(),
                    origin_ref,
                ),
                Err(SaveError::Io(e)) => json_response(
                    500,
                    serde_json::json!({"error": e.to_string()}).to_string(),
                    origin_ref,
                ),
            },
            Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
        },
        (Method::Delete, "/api/media/voiceover") => delete_voiceover(query_opt.as_deref(), origin_ref),
        (Method::Delete, p) if p.starts_with("/api/projects/") => {
            let id = p.trim_start_matches("/api/projects/");
            match delete_project(&projects_dir(), id) {
                Ok(()) => {
                    state.bump_catalog();
                    json_response(200, serde_json::json!({"ok": true}).to_string(), origin_ref)
                }
                Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
            }
        }
        (Method::Post, "/api/screenshot") => match serde_json::from_str::<ScreenshotOptions>(&body) {
            Ok(opts) => {
                let res = {
                    let _hidden = state.overlay.hide();
                    state.ctrl.take_screenshot(opts)
                };
                match res {
                    Ok(shot) => {
                        state.bump_catalog();
                        json_ok(&shot, origin_ref)
                    }
                    Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
                }
            }
            Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
        },
        (Method::Post, "/api/record/start") => match serde_json::from_str::<RecordStartOptions>(&body) {
            Ok(opts) => match state.start_recording(opts) {
                Ok(st) => json_ok(&st, origin_ref),
                Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
            },
            Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
        },
        (Method::Post, "/api/record/stop") => match state.stop_recording() {
            Ok(vid) => {
                state.request_open_project(Some(vid.id.clone()));
                json_ok(&vid, origin_ref)
            }
            Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
        },
        (Method::Post, "/api/record/pause") => {
            #[derive(serde::Deserialize)]
            struct PauseRequest {
                paused: Option<bool>,
            }
            let result = if body.trim().is_empty() {
                state.ctrl.toggle_pause()
            } else {
                serde_json::from_str::<PauseRequest>(&body)
                    .map_err(|error| error.to_string())
                    .and_then(|request| state.ctrl.set_paused(request.paused))
            };
            match result {
                Ok(st) => json_ok(&st, origin_ref),
                Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
            }
        },
        (Method::Post, "/api/record/click") => {
            let button = serde_json::from_str::<ClickPayload>(&body).ok().and_then(|p| p.button);
            match state.ctrl.record_click(button) {
                Ok(()) => json_response(200, serde_json::json!({"ok": true}).to_string(), origin_ref),
                Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
            }
        }
        (Method::Post, "/api/replay/start") => match serde_json::from_str::<ReplayOptions>(&body) {
            Ok(opts) => match state.ctrl.start_replay(opts) {
                Ok(st) => json_ok(&st, origin_ref),
                Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
            },
            Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
        },
        (Method::Post, "/api/replay/save") => match state.ctrl.save_replay() {
            Ok(dir) => json_response(200, serde_json::json!({"ok": true, "dir": dir}).to_string(), origin_ref),
            Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
        },
        (Method::Post, "/api/replay/stop") => match state.ctrl.stop_replay() {
            Ok(st) => json_ok(&st, origin_ref),
            Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
        },
        (Method::Post, "/api/media/webcam") => match serde_json::from_str::<SaveWebcamPayload>(&body) {
            Ok(payload) => match validate_project_id(&payload.project_id) {
                Ok(safe_id) => match decode_data_url(&payload.data_url) {
                    Ok(bytes) => {
                        let out = media_dir().join(format!("{safe_id}.webcam.webm"));
                        match fs::write(&out, &bytes) {
                            Ok(()) => json_response(
                                200,
                                serde_json::json!({"webcam_path": out.to_string_lossy()}).to_string(),
                                origin_ref,
                            ),
                            Err(e) => json_response(500, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
                        }
                    }
                    Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
                },
                Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
            },
            Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
        },
        (Method::Post, "/api/ocr") => match serde_json::from_str::<OcrPayload>(&body) {
            Ok(payload) => {
                let mut temp_ocr_file: Option<PathBuf> = None;
                let target_path: Option<PathBuf> = if let Some(ref durl) = payload.data_url {
                    match decode_data_url(durl) {
                        Ok(bytes) if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => {
                            let tmp = runtime_dir().join(format!("ocr-{}.png", new_id("tmp")));
                            if fs::write(&tmp, &bytes).is_ok() {
                                let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
                                temp_ocr_file = Some(tmp.clone());
                                Some(tmp)
                            } else {
                                None
                            }
                        }
                        _ => None,
                    }
                } else if let Some(ref raw_path) = payload.image_path {
                    let path = std::path::Path::new(raw_path);
                    let canon_media = media_dir().canonicalize().unwrap_or_else(|_| media_dir());
                    path.canonicalize()
                        .ok()
                        .filter(|p| p.starts_with(&canon_media))
                } else {
                    None
                };
                let resp = match target_path {
                    Some(safe_path) => {
                        let requested = payload.lang.as_deref().unwrap_or(reaper_core::ocr::DEFAULT_LANGUAGE);
                        let from_file = temp_ocr_file.is_none();
                        let outcome = reaper_core::ocr::parse_language(requested).and_then(|lang| {
                            let result = reaper_core::ocr::recognize(&safe_path, &lang, reaper_core::ocr::OCR_BUDGET)?;
                            Ok((lang, result))
                        });
                        match outcome {
                            Ok((lang, Some(result))) => {
                                let text = result.text.clone();
                                let mut copied = false;
                                if payload.copy.unwrap_or(true) && !text.is_empty() {
                                    let mut cmd = if reaper_core::capture::is_systemd_user_active() {
                                        let mut scoped = Command::new("systemd-run");
                                        scoped.args([
                                            "--user", "--scope", "--collect", "--quiet",
                                            "--description=Reaper Clipboard", "--", "wl-copy",
                                        ]);
                                        scoped
                                    } else {
                                        Command::new("wl-copy")
                                    };
                                    if let Ok(mut child) = cmd
                                        .stdin(std::process::Stdio::piped())
                                        .stdout(std::process::Stdio::null())
                                        .stderr(std::process::Stdio::null())
                                        .spawn()
                                    {
                                        if let Some(mut stdin) = child.stdin.take() {
                                            let _ = std::io::Write::write_all(
                                                &mut stdin,
                                                text.as_bytes(),
                                            );
                                        }
                                        copied = child.wait().is_ok_and(|s| s.success());
                                    }
                                }
                                let sidecar = (from_file && payload.sidecar.unwrap_or(false))
                                    .then(|| reaper_core::ocr::write_sidecar(&safe_path, &lang, &result))
                                    .and_then(|written| written.map_err(|e| eprintln!("reaper-bridge: OCR sidecar: {e}")).ok());
                                let mut body = serde_json::json!({"text": text, "copied": copied, "lang": lang});
                                if payload.words.unwrap_or(false) {
                                    body["words"] = serde_json::to_value(&result.words).unwrap_or_default();
                                }
                                if let Some(path) = sidecar {
                                    body["sidecar"] = serde_json::Value::String(path.to_string_lossy().into_owned());
                                }
                                json_response(200, body.to_string(), origin_ref)
                            }
                            Ok((_, None)) => json_response(
                                500,
                                serde_json::json!({"error": "tesseract unavailable"}).to_string(),
                                origin_ref,
                            ),
                            Err(e @ reaper_core::ocr::OcrError::BadLanguage(_)) => json_response(
                                400,
                                serde_json::json!({"error": e.to_string()}).to_string(),
                                origin_ref,
                            ),
                            Err(e) => json_response(
                                500,
                                serde_json::json!({"error": e.to_string()}).to_string(),
                                origin_ref,
                            ),
                        }
                    }
                    None => json_response(
                        400,
                        serde_json::json!({"error": "invalid media path"}).to_string(),
                        origin_ref,
                    ),
                };
                if let Some(tmp) = temp_ocr_file {
                    let _ = fs::remove_file(tmp);
                }
                resp
            }
            Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
        },
        (Method::Post, "/api/screenshot/copy") => match serde_json::from_str::<CopyPathPayload>(&body) {
            Ok(payload) => {
                let path = std::path::Path::new(&payload.image_path);
                let canon_media = media_dir().canonicalize().unwrap_or_else(|_| media_dir());
                match path.canonicalize().ok().filter(|p| p.starts_with(&canon_media)) {
                    Some(safe_path) => match reaper_core::capture::copy_png_to_clipboard(&safe_path) {
                        Ok(()) => json_response(200, serde_json::json!({"copied": true}).to_string(), origin_ref),
                        Err(e) => json_response(500, serde_json::json!({"error": e}).to_string(), origin_ref),
                    },
                    None => json_response(400, serde_json::json!({"error": "invalid media path"}).to_string(), origin_ref),
                }
            }
            Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
        },
        (Method::Post, "/api/reveal") => match serde_json::from_str::<RevealPayload>(&body) {
            Ok(payload) => {
                let target_dir = if let Some(ref folder) = payload.folder {
                    match folder.as_str() {
                        "exports" => {
                            let dir = exports_dir();
                            let _ = fs::create_dir_all(&dir);
                            Ok(dir)
                        }
                        "screenshots" => {
                            let dir = screenshots_dir();
                            let _ = fs::create_dir_all(&dir);
                            Ok(dir)
                        }
                        "media" => {
                            let dir = media_dir();
                            let _ = fs::create_dir_all(&dir);
                            Ok(dir)
                        }
                        _ => Err((400, "unknown folder target")),
                    }
                } else if let Some(ref raw_path) = payload.path {
                    let roots = [media_dir(), exports_dir(), screenshots_dir(), projects_dir()];
                    resolve_reveal_dir_in(raw_path, &roots)
                } else {
                    Err((400, "missing path or folder"))
                };
                match target_dir {
                    Ok(dir) => match spawn_reveal_file_manager(&dir) {
                        Ok(()) => json_response(
                            200,
                            serde_json::json!({"ok": true, "dir": dir.to_string_lossy()})
                                .to_string(),
                            origin_ref,
                        ),
                        Err(e) => json_response(
                            500,
                            serde_json::json!({"error": e}).to_string(),
                            origin_ref,
                        ),
                    },
                    Err((code, msg)) => json_response(
                        code,
                        serde_json::json!({"error": msg}).to_string(),
                        origin_ref,
                    ),
                }
            }
            Err(e) => json_response(
                400,
                serde_json::json!({"error": e.to_string()}).to_string(),
                origin_ref,
            ),
        },
        (Method::Post, "/api/export/png") => match serde_json::from_str::<SavePngPayload>(&body) {
            Ok(payload) => {
                let raw_name = payload
                    .filename
                    .unwrap_or_else(|| format!("reaper-shot-{}.png", epoch_secs()));
                match sanitize_filename(&raw_name) {
                    Ok(safe_name) => match decode_data_url(&payload.data_url) {
                        Ok(bytes) => png_export_response(
                            &screenshots_dir(),
                            &bytes,
                            &safe_name,
                            payload.copy.unwrap_or(false),
                            origin_ref,
                        ),
                        Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
                    },
                    Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
                }
            }
            Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
        },
        (Method::Post, "/api/audio/mix") => {
            match serde_json::from_str::<AudioMixPayload>(&body) {
                Ok(payload) => audio_mix(&state, &payload.project_id, payload.config, origin_ref),
                Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
            }
        }
        (Method::Post, p) if p.starts_with("/api/projects/") && p.ends_with("/audio-mix") => {
            let id = p
                .trim_start_matches("/api/projects/")
                .trim_end_matches("/audio-mix");
            let config = if body.trim().is_empty() {
                Ok(None)
            } else {
                serde_json::from_str(&body).map(Some)
            };
            match config {
                Ok(config) => audio_mix(&state, id, config, origin_ref),
                Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
            }
        }
        (Method::Post, p) if p.starts_with("/api/projects/") && p.ends_with("/preview") => {
            let id = p
                .trim_start_matches("/api/projects/")
                .trim_end_matches("/preview");
            match validate_project_id(id) {
                Ok(id) => {
                    let started = state.ctrl.ensure_preview_video(&id);
                    json_ok(&serde_json::json!({"started": started}), origin_ref)
                }
                Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
            }
        }
        (Method::Post, p) if p.starts_with("/api/projects/") && p.ends_with("/analyze") => {
            let id = p
                .trim_start_matches("/api/projects/")
                .trim_end_matches("/analyze");
            let opts = if body.trim().is_empty() {
                Ok(AnalyzeOptions::default())
            } else {
                serde_json::from_str::<AnalyzeOptions>(&body)
            };
            match opts {
                Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
                Ok(opts) => match load_project(&projects_dir(), id) {
                    Ok(ReaperProject::Video(v)) if opts.apply && if_match.is_some_and(|rev| rev != v.revision) => {
                        project_save_error(SaveError::Conflict { current: v.revision }, origin_ref)
                    }
                    Ok(ReaperProject::Video(mut v)) => match analyze_video_project(&v, &opts) {
                        Ok(report) => {
                            if opts.apply {
                                v.trim.cuts = report.cuts.iter().map(|c| [c.start_ms, c.end_ms]).collect();
                                if v.chapters.is_empty() && !report.chapters.is_empty() {
                                    v.chapters = report.chapters.clone();
                                }
                                let expected = v.revision;
                                if let Err(e) = save_project_cas(&projects_dir(), &ReaperProject::Video(v), Some(expected)) {
                                    let _ = req.respond(project_save_error(e, origin_ref));
                                    return;
                                }
                                state.bump_catalog();
                            }
                            json_ok(&report, origin_ref)
                        }
                        Err(e) => json_response(500, serde_json::json!({"error": e}).to_string(), origin_ref),
                    },
                    _ => json_response(404, serde_json::json!({"error": "video project not found"}).to_string(), origin_ref),
                },
            }
        }
        (Method::Post, p) if p.starts_with("/api/projects/") && p.ends_with("/auto-zoom") => {
            let id = p
                .trim_start_matches("/api/projects/")
                .trim_end_matches("/auto-zoom");
            let parsed = serde_json::from_str::<serde_json::Value>(&body).unwrap_or_default();
            let scale = parsed["scale"].as_f64().unwrap_or(1.65).clamp(1.2, 4.0);
            match load_project(&projects_dir(), id) {
                Ok(ReaperProject::Video(v)) if if_match.is_some_and(|rev| rev != v.revision) => {
                    project_save_error(SaveError::Conflict { current: v.revision }, origin_ref)
                }
                Ok(ReaperProject::Video(mut v)) => {
                    let expected = v.revision;
                    let samples = load_project_telemetry(&projects_dir(), &v.id)
                        .ok()
                        .flatten()
                        .map(|t| t.samples)
                        .unwrap_or_default();
                    v.zooms = generate_auto_zooms(&samples, v.duration_ms, scale);
                    match save_project_cas(&projects_dir(), &ReaperProject::Video(v), Some(expected)) {
                        Ok(saved) => {
                            state.bump_catalog();
                            json_ok(&saved, origin_ref)
                        }
                        Err(e) => project_save_error(e, origin_ref),
                    }
                }
                _ => json_response(404, serde_json::json!({"error": "video project not found"}).to_string(), origin_ref),
            }
        }
        (Method::Post, p) if p.starts_with("/api/projects/") && p.ends_with("/demo-script") => {
            let id = p
                .trim_start_matches("/api/projects/")
                .trim_end_matches("/demo-script");
            let parsed = match serde_json::from_str::<serde_json::Value>(&body) {
                Ok(v) => v,
                Err(e) => {
                    let _ = req.respond(json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref));
                    return;
                }
            };
            let mut samples: Vec<CursorSample> = match serde_json::from_value(parsed["samples"].clone()) {
                Ok(s) => s,
                Err(e) => {
                    let _ = req.respond(json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref));
                    return;
                }
            };
            let mut keystrokes: Vec<KeystrokeEvent> = if parsed["keystrokes"].is_array() {
                serde_json::from_value(parsed["keystrokes"].clone()).unwrap_or_default()
            } else {
                Vec::new()
            };
            let zoom_scale = parsed["zoom_scale"].as_f64().unwrap_or(2.0);
            match load_project(&projects_dir(), id) {
                Ok(ReaperProject::Video(v)) if if_match.is_some_and(|rev| rev != v.revision) => {
                    project_save_error(SaveError::Conflict { current: v.revision }, origin_ref)
                }
                Ok(ReaperProject::Video(mut vp)) => {
                    let expected = vp.revision;
                    for s in &mut samples {
                        s.x = s.x.clamp(0.0, 1.0);
                        s.y = s.y.clamp(0.0, 1.0);
                        s.t_ms = s.t_ms.min(vp.duration_ms);
                    }
                    samples.sort_by_key(|s| s.t_ms);
                    for k in &mut keystrokes {
                        k.t_ms = k.t_ms.min(vp.duration_ms);
                    }
                    keystrokes.sort_by_key(|k| k.t_ms);
                    let tel_path = media_dir().join(format!("{}-{}.kcap.json", vp.id, new_id("demo")));
                    let sidecar = TelemetrySidecar {
                pause_acknowledgements: Vec::new(),
                surface_exposure: Vec::new(),
                        version: 1,
                        width: vp.width,
                        height: vp.height,
                        fps: vp.fps,
                        duration_ms: vp.duration_ms,
                        samples: samples.clone(),
                        keystrokes: keystrokes.clone(),
                    };
                    let Ok(json_str) = serde_json::to_string_pretty(&sidecar) else {
                        let _ = req.respond(json_response(500, r#"{"error":"serialize telemetry failed"}"#.into(), origin_ref));
                        return;
                    };
                    if let Err(e) = write_file_durable(&tel_path, json_str.as_bytes()) {
                        let _ = req.respond(json_response(500, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref));
                        return;
                    }
                    let previous_telemetry = vp.telemetry_path.clone();
                    vp.telemetry_path = Some(tel_path.to_string_lossy().into_owned());
                    vp.zooms = generate_auto_zooms(&samples, vp.duration_ms, zoom_scale);
                    if !keystrokes.is_empty() {
                        vp.show_keystrokes = true;
                    }
                    let zoom_count = vp.zooms.len();
                    match save_project_cas(&projects_dir(), &ReaperProject::Video(vp), Some(expected)) {
                        Ok(saved) => {
                            reaper_core::project::remove_replaced_demo_telemetry(
                                saved.id(),
                                previous_telemetry.as_deref(),
                                &tel_path,
                            );
                            state.bump_catalog();
                            json_ok(
                                &serde_json::json!({
                                    "ok": true,
                                    "revision": saved.revision(),
                                    "telemetry_path": tel_path,
                                    "zoom_count": zoom_count,
                                    "keystroke_count": keystrokes.len(),
                                }),
                                origin_ref,
                            )
                        }
                        Err(e) => {
                            let _ = fs::remove_file(&tel_path);
                            project_save_error(e, origin_ref)
                        }
                    }
                }
                _ => json_response(404, serde_json::json!({"error": "video project not found"}).to_string(), origin_ref),
            }
        }
        (Method::Post, p) if p.starts_with("/api/projects/") && p.ends_with("/render-frame") => {
            let id = p
                .trim_start_matches("/api/projects/")
                .trim_end_matches("/render-frame");
            let parsed = serde_json::from_str::<serde_json::Value>(&body).unwrap_or_default();
            match load_project(&projects_dir(), id) {
                Ok(ReaperProject::Video(vp)) => {
                    let t_ms = parsed["t_ms"]
                        .as_u64()
                        .unwrap_or(vp.duration_ms / 2)
                        .min(vp.duration_ms);
                    match reaper_core::export::extract_source_frame(&vp, t_ms) {
                        Err(e) => json_response(500, serde_json::json!({"error": e}).to_string(), origin_ref),
                        Ok(out_path) => json_ok(
                            &serde_json::json!({
                                "frame_path": out_path.to_string_lossy(),
                                "t_ms": t_ms,
                                "composited": false,
                            }),
                            origin_ref,
                        ),
                    }
                }
                _ => json_response(404, serde_json::json!({"error": "video project not found"}).to_string(), origin_ref),
            }
        }
        (Method::Post, p) if p.starts_with("/api/projects/") && p.ends_with("/patch") => {
            let id = p
                .trim_start_matches("/api/projects/")
                .trim_end_matches("/patch");
            match serde_json::from_str::<AgentVideoPatch>(&body) {
                Ok(patch) => match load_project(&projects_dir(), id) {
                    Ok(ReaperProject::Video(v)) if if_match.is_some_and(|rev| rev != v.revision) => {
                        project_save_error(SaveError::Conflict { current: v.revision }, origin_ref)
                    }
                    Ok(ReaperProject::Video(mut v)) => {
                        let expected = v.revision;
                        apply_agent_patch(&mut v, patch);
                        match save_project_cas(&projects_dir(), &ReaperProject::Video(v), Some(expected)) {
                            Ok(saved) => {
                                state.bump_catalog();
                                json_ok(&saved, origin_ref)
                            }
                            Err(e) => project_save_error(e, origin_ref),
                        }
                    }
                    _ => json_response(404, serde_json::json!({"error": "video project not found"}).to_string(), origin_ref),
                },
                Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
            }
        }
        (Method::Post, "/api/agent/compose") => match serde_json::from_str::<AgentComposePayload>(&body) {
            Ok(spec) => {
                if !std::path::Path::new(&spec.video_path).exists() {
                    json_response(400, serde_json::json!({"error": "video_path does not exist"}).to_string(), origin_ref)
                } else {
                    let dur = spec.duration_ms.unwrap_or(10_000).max(500);
                    let mut proj = VideoProject {
                        id: new_id("vid"),
                        revision: 1,
                        title: spec.title,
                        created_at: now_iso(),
                        video_path: spec.video_path,
                        proxy_path: None,
                        peaks_path: None,
                        poster_path: None,
                        webcam_path: None,
                        webcam_offset_ms: None,
                        preview_video: None,
                        camera_parts: Vec::new(),
                        camera_sync: None,
                        telemetry_path: None,
                        cursor_baked_in: false,
                        audio_tracks: vec![],
                        first_frame_mono_us: None,
                        width: spec.width.unwrap_or(1920),
                        height: spec.height.unwrap_or(1080),
                        fps: spec.fps.unwrap_or(60),
                        duration_ms: dur,
                        backdrop: spec.backdrop.unwrap_or_default(),
                        frame: spec.frame.unwrap_or_default(),
                        trim: VideoTrimRange {
                            start_ms: 0,
                            end_ms: dur,
                            cuts: Vec::new(),
                            speed: spec.speed.unwrap_or(1.0).clamp(0.5, 4.0),
                            speed_ramps: Vec::new(),
                        },
                        zooms: spec.zooms,
                        chapters: spec.chapters,
                        transition: spec.transition.unwrap_or_else(|| "fade".into()),
                        smooth_cursor: true,
                        click_ripples: true,
                        show_keystrokes: false,
                        cursor_scale: 1.15,
                        cursor_style: "default".into(),
                        captions: Vec::new(),
                        show_captions: false,
                        caption_style: CaptionStyle::default(),
                        webcam: spec.webcam.unwrap_or_default(),
                        audio_mix: reaper_audio::AudioMixConfig::default(),
                        preview_audio_path: None,
                        monitor_tracks: Vec::new(),
                        monitor_switches: Vec::new(),
                        monitor_transition_ms: 320,
                        telemetry: None,
                        format: None,
                        watermark: None,
                        min_reader: 0,
                        annotations: Vec::new(),
                        extra: serde_json::Map::new(),
                    };
                    if spec.auto_cut {
                        if let Ok(rep) = analyze_video_project(&proj, &AnalyzeOptions::default()) {
                            proj.trim.cuts = rep.cuts.iter().map(|c| [c.start_ms, c.end_ms]).collect();
                            if proj.chapters.is_empty() {
                                proj.chapters = rep.chapters;
                            }
                        }
                    }
                    let proj = match save_project_cas(&projects_dir(), &ReaperProject::Video(proj), None) {
                        Ok(ReaperProject::Video(saved)) => saved,
                        Ok(_) => {
                            let _ = req.respond(json_response(500, r#"{"error":"saved project has wrong type"}"#.into(), origin_ref));
                            return;
                        }
                        Err(e) => {
                            let _ = req.respond(project_save_error(e, origin_ref));
                            return;
                        }
                    };
                    state.bump_catalog();
                    let rendered = if let Some(preset) = spec.export_preset {
                        if state.ctrl.status().recording {
                            let _ = req.respond(json_response(
                                409,
                                serde_json::json!({"error": "cannot run export while a recording is active", "project": proj}).to_string(),
                                origin_ref,
                            ));
                            return;
                        }
                        let Some((job, cancel)) = state
                            .export_tracker
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .begin(&proj.id)
                        else {
                            let _ = req.respond(json_response(
                                409,
                                serde_json::json!({"error": "Another export is still running; wait for it or cancel it first", "project": proj}).to_string(),
                                origin_ref,
                            ));
                            return;
                        };
                        let export_res = export_video_with_progress(
                            &proj,
                            &ExportOptions {
                                preset,
                                fps: proj.fps,
                                max_height: None,
                                max_size_mb: None,
                                output_name: spec.output_name,
                                canvas_height: None,
                                video_bitrate: None,
                                watermark: None,
                            },
                            &cancel,
                            |progress| {
                                state
                                    .export_tracker
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .update(job, progress);
                            },
                        );
                        state
                            .export_tracker
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .finish(job, &export_res);
                        match export_res {
                            Ok(r) => Some(r),
                            Err(e) => {
                                let _ = req.respond(json_response(
                                    500,
                                    serde_json::json!({"error": e, "project": proj}).to_string(),
                                    origin_ref,
                                ));
                                return;
                            }
                        }
                    } else {
                        None
                    };
                    json_response(
                        200,
                        serde_json::json!({"project": proj, "export": rendered}).to_string(),
                        origin_ref,
                    )
                }
            }
            Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
        },
        (Method::Post, "/api/export/video") => match serde_json::from_str::<ExportPayload>(&body) {
            Ok(payload) => match load_project(&projects_dir(), &payload.project_id) {
                Ok(ReaperProject::Video(v)) => {
                    if let Some(exp_rev) = payload.expected_revision {
                        if v.revision != exp_rev {
                            let _ = req.respond(json_response(
                                409,
                                serde_json::json!({
                                    "error": "stale project revision before export",
                                    "current_revision": v.revision
                                })
                                .to_string(),
                                origin_ref,
                            ));
                            return;
                        }
                    }
                    let (job, cancel) = match state.begin_export(&v.id) {
                        Ok(claimed) => claimed,
                        Err(refusal) => {
                            let error = match refusal {
                                ExportRefusal::Recording => "cannot run NVENC export while a recording is active",
                                ExportRefusal::Busy => {
                                    "Another export is still running; wait for it or cancel it first"
                                }
                            };
                            let _ = req.respond(json_response(
                                409,
                                serde_json::json!({"error": error}).to_string(),
                                origin_ref,
                            ));
                            return;
                        }
                    };
                    let checked = export_video_checked(
                        &v,
                        &payload.options,
                        payload.accept_fallback_gaps,
                        &cancel,
                        |progress| {
                            state
                                .export_tracker
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .update(job, progress);
                        },
                    );
                    let gaps = match &checked {
                        Err(ExportFailure::NeedsConsent { gaps, .. }) => Some(gaps.clone()),
                        _ => None,
                    };
                    let export_res = checked.map_err(|e| e.message());
                    state
                        .export_tracker
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .finish(job, &export_res);
                    match export_res {
                        Err(e) if gaps.is_some() => json_response(
                            409,
                            serde_json::json!({"error": e, "fallback_gaps": gaps}).to_string(),
                            origin_ref,
                        ),
                        Ok(res) => json_ok(&res, origin_ref),
                        Err(e) if e == EXPORT_CANCELLED => {
                            json_response(499, serde_json::json!({"error": e, "cancelled": true}).to_string(), origin_ref)
                        }
                        Err(e) => json_response(500, serde_json::json!({"error": e}).to_string(), origin_ref),
                    }
                }
                _ => json_response(404, serde_json::json!({"error": "video project not found"}).to_string(), origin_ref),
            },
            Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
        },
        _ => json_response(404, serde_json::json!({"error": "not found"}).to_string(), origin_ref),
    };
    let _ = req.respond(resp);
}

fn respond_busy(req: Request, port: u16) {
    let origin = header_value(&req, "Origin").filter(|origin| is_allowed_origin(origin, port));
    let mut response = json_response(503, r#"{"error":"bridge busy"}"#.into(), origin);
    add_header_str(&mut response, b"Retry-After", b"1");
    let _ = req.respond(response);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port: u16 = std::env::var("REAPER_BRIDGE_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1421);
    let _lock = acquire_single_instance_lock(port).map_err(|e| {
        eprintln!("reaper-bridge: {e}");
        e
    })?;
    let addr = format!("127.0.0.1:{port}");
    let server = Arc::new(Server::http(&addr).map_err(|e| format!("bind {addr}: {e}"))?);
    let api_token = generate_token()?;
    let session_secret = load_or_create_session_secret()?;
    let token_path = write_token_file(&api_token);
    eprintln!(
        "reaper-bridge {} listening on http://{addr} (token: {})",
        env!("CARGO_PKG_VERSION"),
        token_path
            .as_ref()
            .map_or_else(|| "env".into(), |p| p.display().to_string())
    );

    let state = Arc::new(BridgeState {
        ctrl: RecorderController::new(),
        overlay: Arc::new(OverlayCapture::from_runtime_dir()),
        recording_overlay: Mutex::new(None),
        port,
        api_token,
        session_secret,
        pending_codes: Mutex::new(HashMap::new()),
        last_activity_secs: AtomicU64::new(epoch_secs()),
        in_flight: AtomicUsize::new(0),
        catalog_seq: AtomicU64::new(1),
        open_state: Mutex::new(OpenState::default()),
        status_events: Mutex::new(StatusEvents::default()),
        export_tracker: Mutex::new(ExportTracker::starting_at(epoch_millis())),
        admission: Mutex::new(()),
        mic_meter: MicMeter::new(),
    });

    {
        let st_cb = Arc::clone(&state);
        state
            .ctrl
            .set_on_catalog_change(Arc::new(move || st_cb.bump_catalog()));
    }

    let recovered = state.ctrl.reclaim_orphaned_recordings();
    if !recovered.is_empty() {
        eprintln!(
            "reaper-bridge: recovered {} interrupted take(s)",
            recovered.len()
        );
    }
    let swept = reaper_core::export::sweep_stale_temp_files(
        &std::env::temp_dir(),
        Duration::from_secs(24 * 3600),
    );
    {
        let supervisor = Arc::clone(&state);
        std::thread::spawn(move || {
            let mut sleep_guard: Option<SleepGuard> = None;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let recording = supervisor.ctrl.status().recording;
                if recording != sleep_guard.is_some() {
                    sleep_guard = recording.then(|| SleepGuard::start(&supervisor));
                }
            }
        });
    }
    let orphaned_takes = reaper_core::project::sweep_orphaned_takes(&projects_dir(), &media_dir());
    if orphaned_takes > 0 {
        eprintln!("reaper-bridge: removed {orphaned_takes} orphaned voice-over take(s)");
    }
    if swept > 0 {
        eprintln!("reaper-bridge: swept {swept} stale temp export artifact(s)");
    }

    if let Ok(mut signals) = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
    ]) {
        let state_sig = Arc::clone(&state);
        let server_sig = Arc::clone(&server);
        let _ = std::thread::Builder::new()
            .name("shutdown-signal".into())
            .spawn(move || {
                if signals.forever().next().is_some() {
                    eprintln!("reaper-bridge: received shutdown signal, finalizing cleanly");
                    if state_sig.ctrl.status().recording {
                        let _ = state_sig.stop_recording();
                    }
                    let _ = state_sig.ctrl.stop_replay();
                    state_sig
                        .recording_overlay
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    server_sig.unblock();
                }
            });
    }

    let limits = RequestLimits::default();
    let capture_watch = Arc::downgrade(&state);
    std::thread::Builder::new()
        .name("capture-overlay".into())
        .spawn(move || {
            while let Some(state) = capture_watch.upgrade() {
                state.restore_overlay_on_recording_exit();
                drop(state);
                std::thread::sleep(EVENT_INTERVAL);
            }
        })?;
    if let Some(idle_secs) = std::env::var("REAPER_IDLE_EXIT_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&v| v > 0)
    {
        let watch = Arc::clone(&state);
        let heavy = Arc::clone(&limits.heavy);
        let server_watch = Arc::clone(&server);
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(15));
            let st = watch.ctrl.status();
            if st.recording
                || st.replay_active
                || matches!(st.phase.as_str(), "starting" | "stopping")
                || watch.in_flight.load(Ordering::SeqCst) > 0
                || reaper_core::background_jobs_running() > 0
            {
                watch.touch();
                continue;
            }
            let active_jobs = heavy.active();
            let last = watch.last_activity_secs.load(Ordering::Relaxed);
            if watchdog_should_exit(*active_jobs, last, epoch_secs(), idle_secs) {
                eprintln!("reaper-bridge: idle for {idle_secs}s, exiting cleanly");
                server_watch.unblock();
                break;
            }
        });
    }

    serve_requests(&server, &state, &limits);
    Ok(())
}

fn watchdog_should_exit(active_jobs: usize, last_activity: u64, now: u64, idle_secs: u64) -> bool {
    active_jobs == 0 && now.saturating_sub(last_activity) >= idle_secs
}

#[derive(Default)]
struct RequestLimits {
    heavy: Arc<Admission>,
    media: Arc<Admission>,
    events: Arc<Admission>,
    uploads: Arc<Admission>,
}

fn serve_requests(server: &Server, state: &Arc<BridgeState>, limits: &RequestLimits) {
    let (tx, rx) = mpsc::sync_channel::<Request>(64);
    let shared_rx = Arc::new(Mutex::new(rx));
    for _ in 0..WORKER_COUNT {
        let rx_c = Arc::clone(&shared_rx);
        let st_c = Arc::clone(state);
        std::thread::spawn(move || loop {
            let next = {
                let guard = rx_c
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.recv()
            };
            match next {
                Ok(req) => handle_request(req, Arc::clone(&st_c)),
                Err(_) => break,
            }
        });
    }

    for req in server.incoming_requests() {
        let (admission, limit, activity) = match request_lane(req.method(), req.url()) {
            RequestLane::Heavy => (&limits.heavy, MAX_HEAVY_JOBS, Some(state)),
            RequestLane::Media => (&limits.media, MAX_MEDIA_CLIENTS, None),
            RequestLane::Events => (&limits.events, MAX_EVENT_CLIENTS, None),
            RequestLane::Upload => (&limits.uploads, MAX_UPLOADS, Some(state)),
            RequestLane::Control => {
                if let Err(mpsc::TrySendError::Full(req)) = tx.try_send(req) {
                    respond_busy(req, state.port);
                }
                continue;
            }
        };
        if let Some(permit) = admission.try_acquire(limit, activity) {
            let state = Arc::clone(state);
            let _ = std::thread::Builder::new().spawn(move || {
                let _permit = permit;
                handle_request(req, state);
            });
        } else {
            respond_busy(req, state.port);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_logind_sleep_signals_reach_the_checkpoint() {
        let signal = "/org/freedesktop/login1: org.freedesktop.login1.Manager.PrepareForSleep";
        assert_eq!(prepare_for_sleep(&format!("{signal} (true,)")), Some(true));
        assert_eq!(
            prepare_for_sleep(&format!("{signal} (false,)")),
            Some(false)
        );
        assert_eq!(
            prepare_for_sleep("/org/freedesktop/login1: org.freedesktop.login1.Manager.PrepareForShutdown (true,)"),
            None
        );
        assert_eq!(
            prepare_for_sleep(
                "Monitoring signals from all objects owned by org.freedesktop.login1"
            ),
            None
        );
    }

    #[test]
    fn the_desktop_appearance_comes_from_the_adapter_then_kuwai() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("reaper-appearance-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(dir.join("reaper")).unwrap();
        std::fs::create_dir_all(dir.join("kuwai")).unwrap();
        assert_eq!(desktop_appearance(&dir), None);
        std::fs::write(dir.join("kuwai/theme"), "light\n").unwrap();
        assert_eq!(desktop_appearance(&dir), Some("light"));
        std::fs::write(dir.join("reaper/appearance.json"), r#"{"mode":"dark"}"#).unwrap();
        assert_eq!(desktop_appearance(&dir), Some("dark"));
        std::fs::write(dir.join("reaper/appearance.json"), r#"{"mode":"sepia"}"#).unwrap();
        assert_eq!(desktop_appearance(&dir), Some("light"));
        std::fs::write(dir.join("kuwai/theme"), "<b>dark</b>").unwrap();
        assert_eq!(desktop_appearance(&dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hashed_assets_are_immutable_and_the_page_revalidates() {
        assert_eq!(
            static_cache_control("/assets/index-CGlu3gsH.js"),
            b"public, max-age=31536000, immutable"
        );
        assert_eq!(static_cache_control("/"), b"no-cache");
        assert_eq!(static_cache_control("/index.html"), b"no-cache");
    }

    #[test]
    fn an_export_and_a_recording_start_never_both_get_in() {
        let state = test_state(0);
        let starting = state.admission.lock().unwrap();
        assert!(
            matches!(state.begin_export("vid-a"), Err(ExportRefusal::Recording)),
            "refused at once while a recording is starting"
        );
        drop(starting);
        let Ok((job, _cancel)) = state.begin_export("vid-a") else {
            unreachable!("export admitted once nothing is starting");
        };
        assert!(matches!(
            state.begin_export("vid-b"),
            Err(ExportRefusal::Busy)
        ));
        let opts: RecordStartOptions =
            serde_json::from_str(r#"{"source": "screen"}"#).expect("options");
        let refused = state.start_recording(opts);
        assert_eq!(
            refused.unwrap_err(),
            "cannot start recording while an export is active"
        );
        state
            .export_tracker
            .lock()
            .unwrap()
            .finish(job, &Err("test".into()));
    }

    fn test_state(port: u16) -> BridgeState {
        BridgeState {
            ctrl: RecorderController::new(),
            overlay: Arc::new(OverlayCapture::default()),
            recording_overlay: Mutex::new(None),
            port,
            api_token: "test-token".into(),
            session_secret: "test-session".into(),
            pending_codes: Mutex::new(HashMap::new()),
            last_activity_secs: AtomicU64::new(0),
            in_flight: AtomicUsize::new(0),
            catalog_seq: AtomicU64::new(1),
            open_state: Mutex::new(OpenState::default()),
            status_events: Mutex::new(StatusEvents::default()),
            export_tracker: Mutex::new(ExportTracker::default()),
            admission: Mutex::new(()),
            mic_meter: MicMeter::new(),
        }
    }

    #[test]
    fn watchdog_waits_for_heavy_permits_and_counts_idle_from_completion() {
        let state = Arc::new(test_state(1421));
        let heavy = Arc::new(Admission::default());
        assert!(watchdog_should_exit(0, 0, 120, 30));

        let permit = heavy.try_acquire(1, Some(&state)).unwrap();
        let entered = state.last_activity_secs.load(Ordering::Relaxed);
        assert!(entered > 0);
        assert!(!watchdog_should_exit(
            *heavy.active(),
            entered,
            entered + 120,
            30
        ));

        state.last_activity_secs.store(0, Ordering::Relaxed);
        drop(permit);
        let completed = state.last_activity_secs.load(Ordering::Relaxed);
        assert!(completed >= entered);
        assert!(!watchdog_should_exit(
            *heavy.active(),
            completed,
            completed + 29,
            30
        ));
        assert!(watchdog_should_exit(
            *heavy.active(),
            completed,
            completed + 30,
            30
        ));
    }

    #[test]
    fn an_upload_that_stops_sending_is_dropped_and_the_socket_gets_no_lasting_timeout() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap();
        let mut tcp = std::net::TcpStream::connect(addr).unwrap();
        write!(
            tcp,
            "POST /api/media/voiceover?project=p HTTP/1.1\r\nHost: {addr}\r\nContent-Type: audio/webm\r\nContent-Length: 100000\r\n\r\n{}",
            "x".repeat(10)
        )
        .unwrap();
        let mut req = server
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .expect("the request arrives");
        let started = Instant::now();
        let read = read_upload(
            &mut req,
            addr.port(),
            Duration::from_millis(300),
            VOICEOVER_MAX_BYTES,
        );
        assert_eq!(read.unwrap_err(), (408, "the upload stalled"));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "a stalled upload held the lane for {:?}",
            started.elapsed()
        );
        let peer = req.remote_addr().copied().unwrap();
        let socket = request_socket(peer, addr.port()).expect("the request's socket is found");
        assert_eq!(socket.read_timeout().unwrap(), None);
        drop(tcp);
    }

    #[test]
    fn voiceover_uploads_are_bounded_in_size_and_time() {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ok = io::Cursor::new(vec![7u8; 1000]);
        assert_eq!(read_bounded(&mut ok, 1000, deadline).unwrap().len(), 1000);
        let mut big = io::Cursor::new(vec![7u8; 1001]);
        assert_eq!(read_bounded(&mut big, 1000, deadline).unwrap_err().0, 413);

        struct Drip(usize);
        impl Read for Drip {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                std::thread::sleep(Duration::from_millis(5));
                self.0 += 1;
                buf[0] = 1;
                Ok(1)
            }
        }
        let mut drip = Drip(0);
        let late = Instant::now() + Duration::from_millis(40);
        assert_eq!(read_bounded(&mut drip, 1 << 20, late).unwrap_err().0, 408);
        assert!(drip.0 < 50, "a slow client is cut off at the deadline");

        assert_eq!(
            voiceover_extension(Some("audio/webm;codecs=opus")),
            Some("webm")
        );
        assert_eq!(voiceover_extension(Some("Audio/Ogg")), Some("ogg"));
        assert_eq!(voiceover_extension(Some("application/json")), None);
        assert_eq!(voiceover_extension(Some("text/plain")), None);
        assert_eq!(voiceover_extension(None), None);
    }

    #[test]
    fn heavy_admission_leaves_control_health_available() {
        use std::net::TcpStream;
        let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
        let addr = server.server_addr().to_ip().unwrap();
        let state = Arc::new(test_state(addr.port()));
        let limits = RequestLimits::default();
        let heavy: Vec<_> = (0..MAX_HEAVY_JOBS)
            .map(|_| limits.heavy.try_acquire(MAX_HEAVY_JOBS, None).unwrap())
            .collect();
        let events: Vec<_> = (0..MAX_EVENT_CLIENTS)
            .map(|_| limits.events.try_acquire(MAX_EVENT_CLIENTS, None).unwrap())
            .collect();
        let media: Vec<_> = (0..MAX_MEDIA_CLIENTS)
            .map(|_| limits.media.try_acquire(MAX_MEDIA_CLIENTS, None).unwrap())
            .collect();
        let uploads: Vec<_> = (0..MAX_UPLOADS)
            .map(|_| limits.uploads.try_acquire(MAX_UPLOADS, None).unwrap())
            .collect();
        assert_eq!(
            request_lane(&Method::Post, "/api/media/voiceover?project=p"),
            RequestLane::Upload
        );
        assert_eq!(
            request_lane(&Method::Post, "/api/projects/fixture/analyze"),
            RequestLane::Heavy
        );
        assert_eq!(
            request_lane(&Method::Post, "/api/projects/fixture/audio-mix"),
            RequestLane::Heavy
        );
        for path in ["/api/record/stop", "/api/record/pause", "/api/reveal"] {
            assert_eq!(request_lane(&Method::Post, path), RequestLane::Control);
        }
        let api = Arc::clone(&server);
        let thread_state = Arc::clone(&state);
        let worker = std::thread::spawn(move || serve_requests(&api, &thread_state, &limits));
        let request = |line: &str| {
            let mut tcp = TcpStream::connect(addr).unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            write!(
                tcp,
                "{line} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            let mut reply = String::new();
            tcp.read_to_string(&mut reply).unwrap();
            reply
        };
        let open_lock = state.open_state.lock().unwrap();
        let event_lock = state.status_events.lock().unwrap();
        assert!(request("POST /api/export/video").starts_with("HTTP/1.1 503"));
        assert!(request("POST /api/audio/mix").starts_with("HTTP/1.1 503"));
        assert!(request("GET /api/media/fixture.mp4").starts_with("HTTP/1.1 503"));
        assert!(request("GET /api/events").starts_with("HTTP/1.1 503"));
        assert!(request("POST /api/media/voiceover?project=p").starts_with("HTTP/1.1 503"));
        let reply = request("GET /api/health");
        assert!(reply.starts_with("HTTP/1.1 200") && reply.contains(r#"{"ok":true}"#));
        drop((open_lock, event_lock, events, media, heavy, uploads));
        assert!(request("POST /api/export/video").starts_with("HTTP/1.1 401"));
        server.unblock();
        worker.join().unwrap();
    }

    #[test]
    fn event_stream_flushes_catalog_updates_and_releases_slot_on_disconnect() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpStream;
        let server = Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap();
        let state = Arc::new(test_state(addr.port()));
        let mut tcp = TcpStream::connect(addr).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        write!(
            tcp,
            "GET /api/events HTTP/1.1\r\nHost: {addr}\r\nX-Reaper-Token: test-token\r\n\r\n"
        )
        .unwrap();
        let req = server
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        let worker_state = Arc::clone(&state);
        let (finished, finish) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let admission = Arc::new(Admission::default());
            let permit = admission.try_acquire(1, None).unwrap();
            handle_request(req, worker_state);
            drop(permit);
            let _ = finished.send(admission.try_acquire(1, None).is_some());
        });
        let mut response = BufReader::new(tcp);
        let mut line = String::new();
        let mut headers = String::new();
        loop {
            line.clear();
            assert_ne!(response.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            headers.push_str(&line);
        }
        assert!(headers.starts_with("HTTP/1.1 200"));
        assert!(headers.contains("Content-Type: text/event-stream"));
        let chunk = |reader: &mut BufReader<TcpStream>| {
            let mut hex = String::new();
            reader.read_line(&mut hex).unwrap();
            let len = usize::from_str_radix(hex.trim(), 16).unwrap();
            let mut data = vec![0; len + 2];
            reader.read_exact(&mut data).unwrap();
            String::from_utf8(data).unwrap()
        };
        let first = chunk(&mut response);
        assert!(first.contains("event: status\n") && first.contains("event: catalog\n"));
        state.request_open_project(Some("fixture".into()));
        let update = chunk(&mut response);
        assert!(
            update.contains("event: catalog\n") && update.contains(r#""open_project":"fixture""#)
        );
        assert!(!update.contains("event: status\n"));
        drop(response);
        assert!(finish.recv_timeout(Duration::from_secs(3)).unwrap());
        worker.join().unwrap();
    }

    #[test]
    fn preview_mix_rebases_over_unrelated_edits_and_cannot_overwrite_or_resurrect() {
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let dir = Scratch(std::env::temp_dir().join(new_id("reaper-mix-test")));
        fs::create_dir(&dir.0).unwrap();
        let staged: VideoProject = serde_json::from_value(serde_json::json!({
            "id": "fixture", "title": "Before", "created_at": "test", "video_path": "/missing-source",
            "width": 320, "height": 180, "fps": 24, "duration_ms": 1000,
            "backdrop": BackdropConfig::default(), "frame": FrameStyle::default(),
            "trim": {"start_ms": 0, "end_ms": 1000}, "zooms": [],
            "smooth_cursor": true, "click_ripples": true, "show_keystrokes": false, "cursor_scale": 1
        })).unwrap();
        let ReaperProject::Video(rendered) =
            save_project_cas(&dir.0, &ReaperProject::Video(staged), None).unwrap()
        else {
            unreachable!();
        };
        let mut edited = rendered.clone();
        edited.title = "New Studio edit".into();
        let new = save_project_cas(
            &dir.0,
            &ReaperProject::Video(edited),
            Some(rendered.revision),
        )
        .unwrap();
        let first_path = dir.0.join("first.opus");
        let second_path = dir.0.join("second.opus");
        let override_mix = reaper_audio::AudioMixConfig {
            mic_gain: 0.3,
            system_gain: 0.6,
            ..rendered.audio_mix.clone()
        };
        let winner = publish_preview_mix(&dir.0, &rendered, &override_mix, &first_path).unwrap();
        assert_eq!(winner, new.revision() + 1);
        assert!(matches!(
            publish_preview_mix(&dir.0, &rendered, &rendered.audio_mix, &second_path),
            Err(SaveError::Conflict { current }) if current == winner,
        ));
        let ReaperProject::Video(saved) = load_project(&dir.0, &rendered.id).unwrap() else {
            unreachable!();
        };
        assert_eq!(saved.title, "New Studio edit");
        assert_eq!(saved.preview_audio_path.as_deref(), first_path.to_str());
        assert_eq!(saved.revision, winner);
        assert_eq!(saved.audio_mix.mic_gain, override_mix.mic_gain);
        assert_eq!(saved.audio_mix.system_gain, override_mix.system_gain);
        fs::remove_file(reaper_core::project::project_file(&dir.0, &rendered.id).unwrap()).unwrap();
        assert!(matches!(
            publish_preview_mix(&dir.0, &saved, &saved.audio_mix, &second_path),
            Err(SaveError::Io(e)) if e.kind() == io::ErrorKind::NotFound,
        ));
        assert!(load_project(&dir.0, &rendered.id).is_err());
    }

    #[test]
    fn host_and_csrf_guards_block_rebinding_and_sibling_localhost_ports() {
        assert!(is_valid_host("127.0.0.1:1421", 1421));
        assert!(is_valid_host("localhost:1421", 1421));
        assert!(!is_valid_host("evil.local:1421", 1421));
        assert!(!is_valid_host("127.0.0.1:3000", 1421));

        assert!(
            validate_browser_csrf(Some("http://127.0.0.1:1421"), Some("same-origin"), 1421).is_ok()
        );
        assert!(
            validate_browser_csrf(Some("http://127.0.0.1:3000"), Some("same-site"), 1421).is_err()
        );
        assert!(
            validate_browser_csrf(Some("https://evil.example"), Some("cross-site"), 1421).is_err()
        );
        assert!(validate_browser_csrf(None, Some("cross-site"), 1421).is_err());
        assert!(validate_browser_csrf(None, None, 1421).is_ok());
    }

    #[test]
    fn one_time_code_is_single_use_and_rejects_replay() {
        let state = BridgeState {
            ctrl: RecorderController::new(),
            port: 1421,
            api_token: "tok".into(),
            session_secret: "sess".into(),
            pending_codes: Mutex::new(HashMap::new()),
            last_activity_secs: AtomicU64::new(0),
            in_flight: AtomicUsize::new(0),
            catalog_seq: AtomicU64::new(1),
            open_state: Mutex::new(OpenState::default()),
            status_events: Mutex::new(StatusEvents::default()),
            export_tracker: Mutex::new(ExportTracker::default()),
            admission: Mutex::new(()),
            mic_meter: MicMeter::new(),
            overlay: Arc::new(OverlayCapture::default()),
            recording_overlay: Mutex::new(None),
        };
        let code = state.mint_one_time_code().unwrap();
        assert!(state.consume_one_time_code(&code));
        assert!(!state.consume_one_time_code(&code));
        assert!(!state.consume_one_time_code("wrong-code"));

        state.request_open_project(Some("vid-123".into()));
        let (_, seq1, pid1) = state.snapshot_sync();
        assert_eq!(seq1, 1);
        assert_eq!(pid1.as_deref(), Some("vid-123"));
        // Focus-only open must preserve pending project selection
        state.request_open_project(None);
        let (_, seq2, pid2) = state.snapshot_sync();
        assert_eq!(seq2, 1);
        assert_eq!(pid2.as_deref(), Some("vid-123"));
    }

    #[test]
    fn static_asset_mimes_include_fonts_and_wasm() {
        assert_eq!(mime_for_asset("geist-latin.woff2"), "font/woff2");
        assert_eq!(mime_for_asset("instrument.woff"), "font/woff");
        assert_eq!(mime_for_asset("reaper_scene.wasm"), "application/wasm");
        assert_eq!(
            mime_for_asset("index.js"),
            "application/javascript; charset=utf-8"
        );
        assert_eq!(mime_for_asset("index.css"), "text/css; charset=utf-8");
    }

    #[test]
    fn cookie_extraction_reads_session_cleanly() {
        assert_eq!(
            extract_cookie("foo=bar; reaper_session=abc123; baz=qux", "reaper_session"),
            Some("abc123")
        );
        assert_eq!(extract_cookie("foo=bar", "reaper_session"), None);
    }

    #[test]
    fn reveal_dir_confines_paths_to_allowed_roots() {
        let base = std::env::temp_dir().join(format!("reaper-reveal-{}", std::process::id()));
        let allowed = base.join("allowed");
        let outside = base.join("outside");
        let _ = fs::create_dir_all(&allowed);
        let _ = fs::create_dir_all(&outside);
        let inside_file = allowed.join("clip.mp4");
        let outside_file = outside.join("secret.txt");
        let _ = fs::write(&inside_file, b"ok");
        let _ = fs::write(&outside_file, b"nope");

        let roots = [allowed.clone()];
        let canon_allowed = allowed.canonicalize().unwrap_or(allowed.clone());
        let resolved = resolve_reveal_dir_in(&inside_file.to_string_lossy(), &roots);
        assert_eq!(resolved, Ok(canon_allowed.clone()));

        let deleted_inside = allowed.join("gone-export.mp4");
        assert_eq!(
            resolve_reveal_dir_in(&deleted_inside.to_string_lossy(), &roots),
            Ok(canon_allowed)
        );
        assert_eq!(
            resolve_reveal_dir_in(&outside_file.to_string_lossy(), &roots),
            Err((400, "path outside allowed Reaper folders"))
        );
        assert_eq!(
            resolve_reveal_dir_in("/etc/passwd", &roots),
            Err((400, "path outside allowed Reaper folders"))
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn write_unique_png_never_overwrites_existing_files() {
        let dir = std::env::temp_dir().join(format!("reaper-png-unique-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let png = b"\x89PNG\r\n\x1a\nfake-payload";
        let first = write_unique_png(&dir, "shot.png", png);
        assert!(first.is_ok());
        let second = write_unique_png(&dir, "shot.png", png);
        assert!(second.is_ok());
        assert_ne!(first, second);
        assert!(second
            .ok()
            .is_some_and(|p| p.file_name().is_some_and(|n| n == "shot-2.png")));
        assert!(write_unique_png(&dir, "evil.desktop", b"not-png").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_exported_png_takes_the_session_mode_not_the_services() {
        let dir = scratch("png-mode");
        let png = b"\x89PNG\r\n\x1a\nfake-payload";
        for (umask, want) in [(0o022, 0o644), (0o027, 0o640), (0o077, 0o600)] {
            let out =
                write_unique_png_as(&dir.0, "Reaper_20270101_000000.png", png, umask).unwrap();
            assert_eq!(
                fs::metadata(&out).unwrap().permissions().mode() & 0o777,
                want
            );
            assert_eq!(fs::read(&out).unwrap(), png);
        }
    }

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(tag: &str) -> Scratch {
        let dir = Scratch(std::env::temp_dir().join(new_id(tag)));
        fs::create_dir_all(&dir.0).unwrap();
        dir
    }

    fn progress(frame: u64) -> ExportProgress {
        ExportProgress {
            frame,
            total_frames: 100,
            percent: frame as f64,
            elapsed_ms: 10,
            eta_ms: Some(10),
            stage: "rendering".into(),
            bytes: 0,
        }
    }

    #[test]
    fn export_tracker_serializes_jobs_and_ignores_stale_updates() {
        let mut t = ExportTracker::default();
        assert_eq!(t.request_cancel(None), None);
        let (job, cancel) = t.begin("a").unwrap();
        assert!(
            t.begin("b").is_none(),
            "a second export must not overlap the first"
        );
        assert_eq!(t.event()["active"], true);
        assert_eq!(t.event()["project_id"], "a");

        t.update(job + 1, progress(90));
        assert_eq!(t.event()["progress"]["frame"], 0);
        t.update(job, progress(40));
        assert_eq!(t.event()["progress"]["frame"], 40);

        assert_eq!(t.request_cancel(None), Some(job));
        assert!(cancel.load(Ordering::Relaxed));
        let seq = t.seq;
        t.finish(job, &Err(EXPORT_CANCELLED.into()));
        assert!(t.seq > seq);
        let ev = t.event();
        assert_eq!(ev["active"], false);
        assert_eq!(ev["outcome"], "cancelled");
        assert_eq!(
            t.request_cancel(None),
            None,
            "cancel after finish is a no-op"
        );
        t.update(job, progress(99));
        assert_eq!(t.event()["progress"]["frame"], 40);

        let (next, next_cancel) = t.begin("b").unwrap();
        assert_ne!(next, job);
        assert!(!next_cancel.load(Ordering::Relaxed));
        assert_eq!(t.event()["outcome"], serde_json::Value::Null);
        t.finish(job, &Err("late failure from the old job".into()));
        assert_eq!(t.event()["active"], true);
        t.finish(
            next,
            &Ok(reaper_core::ExportResult {
                output_path: "/out.mp4".into(),
                size_bytes: 1,
                preset: ExportPreset::Share,
                fallback: false,
            }),
        );
        let ev = t.event();
        assert_eq!(ev["outcome"], "done");
        assert_eq!(ev["output_path"], "/out.mp4");
        let (failed, _) = t.begin("c").unwrap();
        t.finish(failed, &Err("encoder exploded".into()));
        assert_eq!(t.event()["outcome"], "failed");
        assert_eq!(t.event()["error"], "encoder exploded");
        assert_eq!(t.event()["output_path"], serde_json::Value::Null);
    }

    fn serve_one(state: &Arc<BridgeState>, server: &Server, raw: &str) -> String {
        use std::net::TcpStream;
        let addr = server.server_addr().to_ip().unwrap();
        let mut tcp = TcpStream::connect(addr).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        write!(tcp, "{}", raw.replace("{addr}", &addr.to_string())).unwrap();
        let req = server
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        handle_request(req, Arc::clone(state));
        let mut reply = String::new();
        let _ = tcp.read_to_string(&mut reply);
        reply
    }

    #[test]
    fn export_cancel_endpoint_signals_only_a_running_export() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let state = Arc::new(test_state(server.server_addr().to_ip().unwrap().port()));
        let cancel = "POST /api/export/cancel HTTP/1.1\r\nHost: {addr}\r\nX-Reaper-Token: test-token\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
        let idle = serve_one(&state, &server, cancel);
        assert!(idle.starts_with("HTTP/1.1 200"), "{idle}");
        assert!(idle.contains(r#""cancelled":false"#));

        let (job, flag) = state
            .export_tracker
            .lock()
            .unwrap()
            .begin("fixture")
            .unwrap();
        let other = format!(r#"{{"job":{}}}"#, job + 1);
        let stale = cancel
            .replace(
                "Content-Length: 2",
                &format!("Content-Length: {}", other.len()),
            )
            .replace("\r\n\r\n{}", &format!("\r\n\r\n{other}"));
        let missed = serve_one(&state, &server, &stale);
        assert!(missed.contains(r#""cancelled":false"#), "{missed}");
        assert!(
            !flag.load(Ordering::Relaxed),
            "a cancel for another job stops nothing"
        );
        let running = serve_one(&state, &server, cancel);
        assert!(running.contains(r#""cancelled":true"#), "{running}");
        assert!(running.contains(&format!(r#""job":{job}"#)));
        assert!(flag.load(Ordering::Relaxed));

        let unauthenticated = serve_one(
            &state,
            &server,
            "POST /api/export/cancel HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        );
        assert!(unauthenticated.starts_with("HTTP/1.1 401"));
        assert_eq!(
            request_lane(&Method::Post, "/api/export/cancel"),
            RequestLane::Control,
            "cancel must never queue behind the export it stops"
        );
        assert_eq!(
            request_lane(&Method::Post, "/api/screenshot/scroll-stitch"),
            RequestLane::Heavy
        );
    }

    #[test]
    fn png_exports_arrive_as_bytes_and_never_overwrite() {
        let base = scratch("reaper-png-upload-test");
        let png = [b"\x89PNG\r\n\x1a\n".as_slice(), &[0u8; 32]].concat();
        let saved = png_export_response(&base.0, &png, "shot.png", false, None);
        assert_eq!(saved.status_code().0, 200);
        let again = png_export_response(&base.0, &png, "shot.png", false, None);
        assert_eq!(again.status_code().0, 200);
        assert_eq!(fs::read(base.0.join("shot.png")).unwrap(), png);
        assert_eq!(fs::read(base.0.join("shot-2.png")).unwrap(), png);
        let junk = png_export_response(&base.0, b"GIF89a", "junk.png", false, None);
        assert_eq!(junk.status_code().0, 400);
        assert!(!base.0.join("junk.png").exists());

        let server = Server::http("127.0.0.1:0").unwrap();
        let state = Arc::new(test_state(server.server_addr().to_ip().unwrap().port()));
        let traversal = serve_one(
            &state,
            &server,
            "POST /api/export/png?filename=..%2Fescape.png HTTP/1.1\r\nHost: {addr}\r\nX-Reaper-Token: test-token\r\nContent-Type: image/png\r\nContent-Length: 8\r\nConnection: close\r\n\r\n\x7fPNGJUNK",
        );
        assert!(traversal.starts_with("HTTP/1.1 400"), "{traversal}");
        let unauthenticated = serve_one(
            &state,
            &server,
            "POST /api/export/png?filename=a.png HTTP/1.1\r\nHost: {addr}\r\nContent-Type: image/png\r\nContent-Length: 4\r\nConnection: close\r\n\r\nJUNK",
        );
        assert!(
            unauthenticated.starts_with("HTTP/1.1 401"),
            "{unauthenticated}"
        );
        let oversized = format!(
            "POST /api/export/png?filename=a.png HTTP/1.1\r\nHost: {{addr}}\r\nX-Reaper-Token: test-token\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            PNG_UPLOAD_MAX_BYTES + 1
        );
        let oversized = {
            use std::net::{Shutdown, TcpStream};
            let addr = server.server_addr().to_ip().unwrap();
            let mut tcp = TcpStream::connect(addr).unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            write!(tcp, "{}", oversized.replace("{addr}", &addr.to_string())).unwrap();
            tcp.shutdown(Shutdown::Write).unwrap();
            let req = server
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .unwrap();
            handle_request(req, Arc::clone(&state));
            let mut reply = String::new();
            let _ = tcp.read_to_string(&mut reply);
            reply
        };
        assert!(oversized.starts_with("HTTP/1.1 413"), "{oversized}");
        assert_eq!(
            request_lane(&Method::Post, "/api/export/png?filename=a.png&copy=1"),
            RequestLane::Upload,
            "copying a screenshot never waits behind a video export"
        );
    }

    #[test]
    fn clipboard_copy_file_is_confined_to_reaper_folders() {
        let base = scratch("reaper-clip-test");
        let exports = base.0.join("exports");
        let outside = base.0.join("outside");
        fs::create_dir_all(&exports).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let secret = outside.join("secret.mp4");
        fs::write(&secret, b"x").unwrap();
        let link = exports.join("link.mp4");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let roots = vec![exports.clone()];
        for bad in [
            secret.clone(),
            link,
            exports.join("../outside/secret.mp4"),
            exports.clone(),
            PathBuf::from("relative.mp4"),
            PathBuf::from("/etc/passwd"),
        ] {
            assert!(
                copy_file_uri_to_clipboard(&bad, &roots).is_err(),
                "{} must be refused before wl-copy runs",
                bad.display()
            );
        }
        assert_eq!(
            file_uri(Path::new("/home/me/My Clip #1 (ü).mp4")),
            "file:///home/me/My%20Clip%20%231%20%28%C3%BC%29.mp4"
        );
    }

    #[test]
    fn scroll_stitch_frames_are_confined_capped_and_typed() {
        let base = scratch("reaper-scroll-test");
        let root = base.0.join("frames");
        let outside = base.0.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let a = root.join("frame-01.png");
        let b = root.join("frame-02.png");
        fs::write(&a, b"png").unwrap();
        fs::write(&b, b"png").unwrap();
        let secret = outside.join("secret.png");
        fs::write(&secret, b"png").unwrap();
        let link = root.join("frame-03.png");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let fifo_like = root.join("notes.txt");
        fs::write(&fifo_like, b"text").unwrap();
        let roots = vec![root.clone()];
        let body = |paths: &[&Path]| {
            serde_json::json!({ "frames": paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>() })
                .to_string()
        };

        assert_eq!(
            parse_scroll_frames(&body(&[&a, &b]), &roots).unwrap(),
            vec![a.canonicalize().unwrap(), b.canonicalize().unwrap()]
        );
        for bad in [
            body(&[&a, &secret]),
            body(&[&a, &link]),
            body(&[&a, &root.join("../outside/secret.png")]),
            body(&[&a, &fifo_like]),
            body(&[&a, Path::new("/etc/passwd")]),
            body(&[&a]),
            r#"{"frames": "frame-01.png"}"#.to_string(),
            r#"{"frames": ["/tmp/a.png", 7]}"#.to_string(),
            r#"{}"#.to_string(),
            "not json".to_string(),
        ] {
            assert!(
                parse_scroll_frames(&bad, &roots).is_err(),
                "{bad} must be refused"
            );
        }
        let many: Vec<&Path> =
            std::iter::repeat_n(a.as_path(), reaper_core::scroll::MAX_SCROLL_FRAMES + 1).collect();
        assert!(parse_scroll_frames(&body(&many), &roots).is_err_and(|e| e.contains("at most")));
    }

    #[test]
    fn backdrop_import_reuses_one_copy_and_refuses_non_images() {
        let base = scratch("reaper-backdrop-test");
        let media = base.0.join("media");
        fs::create_dir_all(&media).unwrap();
        let wall = base.0.join("wall.JPG");
        fs::write(&wall, b"jpeg-bytes").unwrap();
        let first = import_backdrop_image_to(&media, &wall).unwrap();
        let second = import_backdrop_image_to(&media, &wall).unwrap();
        assert_eq!(first, second);
        assert!(first.extension().is_some_and(|e| e == "jpg"));
        assert_eq!(fs::read(&first).unwrap(), b"jpeg-bytes");
        assert_eq!(
            fs::read_dir(&media).unwrap().count(),
            1,
            "no .part files left behind"
        );
        let script = base.0.join("evil.sh");
        fs::write(&script, b"#!/bin/sh").unwrap();
        assert!(import_backdrop_image_to(&media, &script).is_err());
        assert!(import_backdrop_image_to(&media, &base.0.join("missing.png")).is_err());

        assert_eq!(
            wallpaper_from_query(&format!(
                "eDP-1: 1920x1080, scale: 1, currently displaying: image: {}\n",
                wall.display()
            )),
            Some(wall.clone())
        );
        assert_eq!(
            wallpaper_from_query("DP-1: currently displaying: color: 000000"),
            None
        );
        assert_eq!(wallpaper_from_query("DP-1: image: relative.png"), None);
    }

    fn peaks_fixture(id: &str, video: &Path, peaks_path: Option<&Path>) -> VideoProject {
        let raw = serde_json::json!({
            "id": id,
            "title": "fixture",
            "created_at": "2026-01-01T00:00:00Z",
            "video_path": video,
            "peaks_path": peaks_path,
            "telemetry_path": null,
            "width": 1920,
            "height": 1080,
            "fps": 60,
            "duration_ms": 1000,
            "backdrop": BackdropConfig::default(),
            "frame": FrameStyle::default(),
            "trim": {"start_ms": 0, "end_ms": 1000, "cuts": []},
            "zooms": [],
            "smooth_cursor": true,
            "click_ripples": true,
            "show_keystrokes": false,
            "cursor_scale": 1.0
        });
        serde_json::from_value(raw).unwrap()
    }

    #[test]
    fn project_peaks_are_confined_to_media_and_never_rewrite_the_project() {
        let base = scratch("reaper-peaks-test");
        let media = base.0.join("media");
        fs::create_dir_all(&media).unwrap();
        let outside = base.0.join("secret.json");
        fs::write(&outside, "[0.5, 0.25]").unwrap();
        let missing_video = base.0.join("missing.mp4");

        let escaped = peaks_fixture("vid_a", &missing_video, Some(&outside));
        assert_eq!(project_peaks_json(&escaped, &media), None);

        fs::write(media.join("vid_a.peaks.json"), "[0.1, 0.9]").unwrap();
        assert_eq!(
            project_peaks_json(&escaped, &media).as_deref(),
            Some("[0.1, 0.9]")
        );

        fs::write(media.join("vid_b.peaks.json"), "not json").unwrap();
        let garbage = peaks_fixture("vid_b", &missing_video, None);
        assert_eq!(project_peaks_json(&garbage, &media), None);

        let traversal = peaks_fixture("../vid", &missing_video, None);
        assert_eq!(project_peaks_json(&traversal, &media), None);

        assert_eq!(
            request_lane(&Method::Get, "/api/projects/vid_a/peaks"),
            RequestLane::Heavy,
            "on-demand peak decoding must not tie up a control worker"
        );
        assert_eq!(
            request_lane(&Method::Get, "/api/projects/vid_a/captions.srt"),
            RequestLane::Control
        );
    }

    #[test]
    fn a_filmstrip_is_made_on_the_heavy_lane_and_a_take_without_video_gets_null() {
        let base = scratch("reaper-filmstrip-test");
        let media = base.0.join("media");
        fs::create_dir_all(&media).unwrap();
        let none = peaks_fixture("vid_f", &base.0.join("missing.mp4"), None);
        assert_eq!(
            project_filmstrip_response(&none, &media),
            (200, "null".into())
        );
        let traversal = peaks_fixture("../vid", &base.0.join("missing.mp4"), None);
        assert_eq!(project_filmstrip_response(&traversal, &media).1, "null");
        assert_eq!(
            request_lane(&Method::Get, "/api/projects/vid_f/filmstrip"),
            RequestLane::Heavy,
            "a filmstrip pass must not tie up a control worker"
        );
    }

    #[test]
    fn mic_meter_levels_are_bounded_and_smoothed() {
        let silence = [0u8; 800];
        assert_eq!(mic_block_levels(&silence, 0.0, 0.0), (0.0, 0.0));
        let loud: Vec<u8> = (0..400)
            .flat_map(|i| (if i % 2 == 0 { i16::MAX } else { i16::MIN }).to_le_bytes())
            .collect();
        let (lvl, pk) = mic_block_levels(&loud, 0.0, 0.0);
        assert!(lvl > 0.5 && lvl <= 1.0, "{lvl}");
        assert!((pk - 1.0).abs() < 1e-6, "{pk}");
        let (decay_lvl, decay_pk) = mic_block_levels(&silence, lvl, pk);
        assert!(decay_lvl < lvl && decay_pk < pk && decay_pk > 0.0);
    }

    #[test]
    fn the_meter_follows_the_recorded_microphone() -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("reaper-meter-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let log = dir.join("targets.log");
        let fake = dir.join("pw-cat");
        fs::write(
            &fake,
            format!(
                "#!/bin/sh\necho \"$3\" >> '{}'\nwhile :; do head -c 800 /dev/zero; sleep 0.05; done\n",
                log.display()
            ),
        )?;
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755))?;
        let program: &'static str = Box::leak(fake.to_string_lossy().into_owned().into_boxed_str());
        let meter = MicMeter::with_program(program);
        let targets = || fs::read_to_string(&log).unwrap_or_default();
        let wait_for = |want: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !targets().lines().any(|l| l == want) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        let _ = meter.read(true, None);
        wait_for("@DEFAULT_AUDIO_SOURCE@");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !targets().contains("alsa_input.usb-boya") && Instant::now() < deadline {
            let _ = meter.read(true, Some("alsa_input.usb-boya"));
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            targets().lines().collect::<Vec<_>>(),
            ["@DEFAULT_AUDIO_SOURCE@", "alsa_input.usb-boya"],
            "the meter moves to the recorded microphone without backing off"
        );
        meter.last_poll_ms.store(0, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(5);
        while meter.running.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn only_node_names_reach_the_meter() {
        assert_eq!(
            meter_source("alsa_input.usb-BOYA_mic-00.analog-stereo"),
            Some("alsa_input.usb-BOYA_mic-00.analog-stereo")
        );
        for bad in ["", "default_input", "--volume=9", "a b", "a;b", "x/../y"] {
            assert_eq!(meter_source(bad), None, "{bad}");
        }
    }

    #[test]
    fn mic_meter_backs_off_when_the_recorder_is_missing() {
        let meter = MicMeter::with_program("reaper-test-no-such-pw-cat");
        let (lvl, pk, _) = meter.read(true, None);
        assert_eq!((lvl, pk), (0.0, 0.0));
        let deadline = Instant::now() + Duration::from_secs(5);
        while meter.running.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !meter.running.load(Ordering::SeqCst),
            "meter thread must exit"
        );
        assert!(meter.retry_after_ms.load(Ordering::Relaxed) > MicMeter::now_ms());
        let (_, _, live) = meter.read(true, None);
        assert!(!live, "a failing recorder is not respawned on every poll");
        assert!(!meter.running.load(Ordering::SeqCst));
    }

    #[test]
    fn audio_volume_probe_is_cached_between_rapid_polls() {
        let meter = MicMeter::with_program("reaper-test-no-such-pw-cat");
        let calls = std::cell::Cell::new(0);
        let probe = || {
            calls.set(calls.get() + 1);
            AudioVolumes {
                mic_volume: 0.5,
                mic_muted: false,
                system_volume: 0.8,
                system_muted: false,
            }
        };
        for _ in 0..5 {
            let v = meter.volumes(None, probe);
            assert_eq!(v.mic_volume, 0.5);
        }
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn a_transcription_is_saved_unless_the_studio_asks_for_a_draft() {
        let parse = |body: &str| {
            serde_json::from_str::<TranscribePayload>(body)
                .unwrap_or_default()
                .draft
        };
        assert!(!parse("{}"));
        assert!(!parse(""));
        assert!(!parse("not json"));
        assert!(parse(r#"{"draft":true}"#));
    }

    #[test]
    fn a_cancel_names_its_job_and_never_stops_the_next_one() {
        let mut t = ExportTracker::starting_at(1_700_000_000_000);
        let (first, first_flag) = t.begin("a").unwrap();
        assert!(
            first > 1_700_000_000_000,
            "job numbers start from the bridge's start time"
        );
        t.describe(first, 7, ExportPreset::Sharp);
        let ev = t.event();
        assert_eq!(ev["revision"], 7);
        assert_eq!(ev["preset"], "sharp");
        t.finish(first, &Err("encoder exploded".into()));
        let (second, second_flag) = t.begin("b").unwrap();
        assert_eq!(t.event()["revision"], serde_json::Value::Null);
        assert_eq!(
            t.request_cancel(Some(first)),
            None,
            "a late cancel for the old job"
        );
        assert!(!second_flag.load(Ordering::Relaxed));
        assert!(!first_flag.load(Ordering::Relaxed));
        assert_eq!(t.request_cancel(Some(second)), Some(second));
        assert!(second_flag.load(Ordering::Relaxed));
    }

    #[test]
    fn an_export_that_needs_consent_names_what_it_would_leave_out() {
        let mut t = ExportTracker::default();
        let (job, _) = t.begin("a").unwrap();
        let gaps = vec![reaper_core::render_plan::FallbackGap {
            id: "tilt",
            label: "3D tilt",
        }];
        t.finish_checked(
            job,
            Err(ExportFailure::NeedsConsent {
                gpu_error: None,
                gaps,
            }),
        );
        let ev = t.event();
        assert_eq!(ev["active"], false);
        assert_eq!(ev["outcome"], "needs_consent");
        assert_eq!(ev["fallback_gaps"][0]["label"], "3D tilt");
        let (next, _) = t.begin("a").unwrap();
        t.finish_checked(
            next,
            Ok(reaper_core::ExportResult {
                output_path: "/out.mp4".into(),
                size_bytes: 42,
                preset: ExportPreset::Share,
                fallback: true,
            }),
        );
        let ev = t.event();
        assert_eq!(ev["outcome"], "done");
        assert_eq!(ev["size_bytes"], 42);
        assert_eq!(ev["fallback"], true);
        assert_eq!(ev["fallback_gaps"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn export_cancel_closes_once_the_export_reports_done() {
        let mut tracker = ExportTracker::default();
        let (job, flag) = tracker.begin("fixture").unwrap();
        tracker.update(job, progress(50));
        assert_eq!(tracker.request_cancel(None), Some(job));
        flag.store(false, Ordering::Relaxed);
        let mut done = progress(100);
        done.stage = "done".into();
        tracker.update(job, done);
        assert_eq!(tracker.request_cancel(None), None);
        assert!(!flag.load(Ordering::Relaxed));
    }

    mod notes_api {
        use super::*;

        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        fn scratch(tag: &str) -> Scratch {
            let dir = std::env::temp_dir().join(format!(
                "reaper-notes-api-{tag}-{}-{}",
                std::process::id(),
                new_id("t")
            ));
            fs::create_dir_all(dir.join("projects")).unwrap();
            Scratch(dir)
        }

        fn take() -> ActiveTake {
            ActiveTake {
                project_id: "rec-live".into(),
                elapsed_ms: 12_500,
            }
        }

        #[test]
        fn a_note_lands_on_the_take_recording_now() {
            let dir = scratch("live");
            let projects = dir.0.join("projects");
            let live = take();
            let reply = add_note(
                &projects,
                r#"{"kind":"chapter","text":"Setup","source":"shuush"}"#,
                Some(&live),
            )
            .unwrap();
            assert_eq!(reply["project_id"], "rec-live");
            assert_eq!(reply["recording"], true);
            assert_eq!(reply["note"]["ts_ms"], 12_500);
            add_note(
                &projects,
                r#"{"ts_ms":3000,"kind":"todo","text":"fix the typo"}"#,
                Some(&live),
            )
            .unwrap();
            add_note(&projects, r#"{"text":"plain"}"#, Some(&live)).unwrap();
            let body = fs::read_to_string(projects.join("rec-live.notes.jsonl")).unwrap();
            assert_eq!(body.lines().count(), 3);
            assert!(body.contains(r#""source":"api""#));

            let listed = list_notes(&projects, None, Some(&live)).unwrap();
            let kinds: Vec<&str> = listed["notes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n["kind"].as_str().unwrap())
                .collect();
            assert_eq!(kinds, ["todo", "chapter", "note"]);
            assert_eq!(
                listed["chapters"],
                serde_json::json!([{"t_ms": 12500, "title": "Setup"}])
            );
            let by_id = list_notes(&projects, Some("project=rec-live"), Some(&live)).unwrap();
            assert_eq!(by_id["notes"], listed["notes"]);
        }

        #[test]
        fn a_saved_project_takes_notes_only_with_a_time() {
            let dir = scratch("saved");
            let projects = dir.0.join("projects");
            fs::write(projects.join("rec-old.reaper.json"), "{}").unwrap();
            let missing_time = add_note(&projects, r#"{"project_id":"rec-old","text":"x"}"#, None);
            assert_eq!(missing_time.unwrap_err().0, 400);
            let ok = add_note(
                &projects,
                r#"{"project_id":"rec-old","ts_ms":900,"kind":"marker"}"#,
                Some(&take()),
            )
            .unwrap();
            assert_eq!(ok["recording"], false);
            let listed = list_notes(&projects, Some("project_id=rec-old"), None).unwrap();
            assert_eq!(listed["notes"][0]["ts_ms"], 900);
            assert_eq!(
                add_note(&projects, r#"{"project_id":"rec-none","ts_ms":1}"#, None)
                    .unwrap_err()
                    .0,
                404
            );
            assert_eq!(
                add_note(&projects, r#"{"text":"x"}"#, None).unwrap_err().0,
                409
            );
            assert_eq!(list_notes(&projects, None, None).unwrap_err().0, 409);
            assert_eq!(
                add_note(
                    &projects,
                    r#"{"text":"x","source":"Bad Source"}"#,
                    Some(&take())
                )
                .unwrap_err()
                .0,
                400
            );
            assert_eq!(
                add_note(&projects, r#"{"kind":"shout"}"#, Some(&take()))
                    .unwrap_err()
                    .0,
                400
            );
        }

        #[test]
        fn a_project_id_can_never_reach_outside_the_projects_folder() {
            let dir = scratch("traversal");
            let projects = dir.0.join("projects");
            fs::write(dir.0.join("victim.reaper.json"), "{}").unwrap();
            let hostile = [
                "../victim",
                "..",
                "../../etc/passwd",
                "a/b",
                "/etc/passwd",
                ".hidden",
                "rec.evil",
                "%2e%2e%2fvictim",
                "rec\\..\\x",
                "rec\u{0}x",
            ];
            for id in hostile {
                let body =
                    serde_json::json!({"project_id": id, "ts_ms": 1, "text": "x"}).to_string();
                let err = add_note(&projects, &body, Some(&take())).unwrap_err();
                assert_eq!(err.0, 400, "{id:?} -> {err:?}");
                let err = list_notes(&projects, Some(&format!("project={id}")), None).unwrap_err();
                assert!(matches!(err.0, 400 | 409), "{id:?} -> {err:?}");
            }
            let left: Vec<_> = fs::read_dir(&dir.0)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                left.len(),
                2,
                "nothing written beside the projects: {left:?}"
            );
            assert_eq!(fs::read_dir(&projects).unwrap().count(), 0);
        }

        #[test]
        fn the_notes_endpoint_needs_the_token() {
            use std::net::TcpStream;
            let server = Server::http("127.0.0.1:0").unwrap();
            let addr = server.server_addr().to_ip().unwrap();
            let state = Arc::new(test_state(addr.port()));
            let ask = |token: &str| {
                let mut tcp = TcpStream::connect(addr).unwrap();
                tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let body = r#"{"text":"hi"}"#;
                write!(
                    tcp,
                    "POST /api/notes HTTP/1.1\r\nHost: {addr}\r\nX-Reaper-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                let req = server
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap()
                    .unwrap();
                handle_request(req, Arc::clone(&state));
                let mut reply = String::new();
                let _ = tcp.read_to_string(&mut reply);
                reply
            };
            assert!(ask("wrong").starts_with("HTTP/1.1 401"));
            let idle = ask("test-token");
            assert!(idle.starts_with("HTTP/1.1 409"), "{idle}");
            assert!(idle.contains("no active recording"));
        }
    }
}
