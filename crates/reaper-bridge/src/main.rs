use base64::Engine;
use reaper_core::ai_cut::{
    analyze_video_project, apply_agent_patch, download_whisper_model, list_stt_capabilities,
    transcribe_video_project, AgentVideoPatch, AnalyzeOptions,
};
use reaper_core::cameras::list_cameras;
use reaper_core::capture::{
    copy_png_bytes_to_clipboard, ensure_missing_monitor_proxies, MediaPrepProgress,
    RecordStartOptions, RecorderController, RecordingStatus, ReplayOptions, ScreenshotOptions,
};
use reaper_core::export::{
    export_video_with_progress, ExportOptions, ExportPreset, ExportProgress, EXPORT_CANCELLED,
};
use reaper_core::project::{
    data_dir, delete_preset, delete_project, export_captions_srt, export_captions_vtt, exports_dir,
    list_presets, list_projects_full, load_project, load_project_telemetry, media_dir, new_id,
    now_iso, presets_dir, projects_dir, proxy_cache_dir, sanitize_filename, save_preset,
    save_project_cas, screenshots_dir, validate_project_id, write_file_durable, BackdropConfig,
    CaptionStyle, ChapterMarker, FrameStyle, ReaperProject, SaveError, ScreenshotProject,
    StudioPreset, VideoProject, VideoTrimRange, WebcamConfig,
};
use reaper_core::scroll::stitch_png_files;
use reaper_core::telemetry::{
    generate_auto_zooms, CursorSample, KeystrokeEvent, TelemetrySidecar, ZoomKeyframe,
};
use rustix::{fs as unix_fs, net};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tiny_http::{Header, Method, Request, Response, Server};

const WORKER_COUNT: usize = 8;
const MAX_HEAVY_JOBS: usize = 2;
const MAX_MEDIA_CLIENTS: usize = 4;
const MAX_EVENT_CLIENTS: usize = 4;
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
    use std::io::Write;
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
            .open(&out)
        {
            Ok(mut f) => {
                f.write_all(bytes).map_err(|e| e.to_string())?;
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
    let mut cmd = if Command::new("systemctl")
        .args(["--user", "is-system-running"])
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|o| {
            matches!(
                String::from_utf8_lossy(&o.stdout).trim(),
                "running" | "degraded"
            )
        }) {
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

struct MicMeter {
    program: &'static str,
    level_bits: Arc<AtomicU32>,
    peak_bits: Arc<AtomicU32>,
    last_poll_ms: Arc<AtomicU64>,
    retry_after_ms: Arc<AtomicU64>,
    running: Arc<AtomicBool>,
    volumes: Mutex<Option<(Instant, AudioVolumes)>>,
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
        let spawned = std::thread::Builder::new()
            .name("mic-meter".into())
            .spawn(move || {
                let started = Self::now_ms();
                Self::supervise(program, &level_bits, &peak_bits, &last_poll_ms);
                let ended = Self::now_ms();
                if ended.saturating_sub(started) < MIC_METER_MIN_RUN_MS {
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

    fn supervise(
        program: &str,
        level_bits: &Arc<AtomicU32>,
        peak_bits: &Arc<AtomicU32>,
        last_poll_ms: &AtomicU64,
    ) {
        let Ok(mut child) = reaper_core::capture::pdeathsig_command(program)
            .args([
                "--record",
                "--target",
                "@DEFAULT_AUDIO_SOURCE@",
                "--format",
                "s16",
                "--rate",
                "8000",
                "--channels",
                "1",
                "-",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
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
    }

    fn read(&self, active: bool) -> (f32, f32, bool) {
        if active {
            self.ensure_started();
        }
        let is_live = self.running.load(Ordering::Relaxed);
        let lvl = f32::from_bits(self.level_bits.load(Ordering::Relaxed));
        let pk = f32::from_bits(self.peak_bits.load(Ordering::Relaxed));
        (lvl, pk, is_live)
    }

    fn volumes(&self, probe: impl FnOnce() -> AudioVolumes) -> AudioVolumes {
        let mut cached = self
            .volumes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((at, v)) = *cached {
            if at.elapsed() < AUDIO_VOLUME_TTL {
                return v;
            }
        }
        let v = probe();
        *cached = Some((Instant::now(), v));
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

fn read_audio_level_snapshot(meter: &MicMeter, want_live: bool) -> serde_json::Value {
    let v = meter.volumes(|| {
        let (mic_volume, mic_muted) = wpctl_volume("@DEFAULT_AUDIO_SOURCE@");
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
        meter.read(want_live)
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
    Control,
}

fn request_lane(method: &Method, url: &str) -> RequestLane {
    let path = url.split('?').next().unwrap_or(url);
    match method {
        Method::Get if path == "/api/events" => RequestLane::Events,
        Method::Get
            if path.starts_with("/api/media/") || path.starts_with("/api/exports/file/") =>
        {
            RequestLane::Media
        }
        Method::Post if path == "/api/export/cancel" || path == "/api/export/video/start" => {
            RequestLane::Control
        }
        Method::Post
            if path.starts_with("/api/export/")
                || path == "/api/audio/mix"
                || path == "/api/stt/models/download"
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
        Method::Get if path.starts_with("/api/projects/") && path.ends_with("/peaks") => {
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
    progress: Option<ExportProgress>,
    outcome: Option<&'static str>,
    error: Option<String>,
    output_path: Option<String>,
    cancel: Option<Arc<AtomicBool>>,
}

impl ExportTracker {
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
        self.outcome = None;
        self.error = None;
        self.output_path = None;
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
            }
            Err(e) if e == EXPORT_CANCELLED => self.outcome = Some("cancelled"),
            Err(e) => {
                self.outcome = Some("failed");
                self.error = Some(e.clone());
            }
        }
    }

    fn request_cancel(&self) -> Option<u64> {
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
            "progress": self.progress,
            "outcome": self.outcome,
            "error": self.error,
            "output_path": self.output_path,
        })
    }
}

#[derive(Default)]
struct PrepTracker {
    seq: u64,
    jobs: HashMap<String, (MediaPrepProgress, Instant)>,
}

impl PrepTracker {
    fn update(&mut self, progress: MediaPrepProgress) {
        self.seq = self.seq.saturating_add(1);
        let now = Instant::now();
        self.jobs
            .retain(|_, (p, at)| !p.done || now.duration_since(*at) < Duration::from_secs(12));
        self.jobs
            .insert(progress.project_id.clone(), (progress, now));
    }

    fn has_active(&self) -> bool {
        self.jobs.values().any(|(p, _)| !p.done)
    }

    fn event(&self) -> serde_json::Value {
        let now = Instant::now();
        let active_jobs: HashMap<&String, &MediaPrepProgress> = self
            .jobs
            .iter()
            .filter(|(_, (p, at))| !p.done || now.duration_since(*at) < Duration::from_secs(12))
            .map(|(k, (p, _))| (k, p))
            .collect();
        serde_json::json!({
            "seq": self.seq,
            "jobs": active_jobs,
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
    catalog_seq: AtomicU64,
    open_state: Mutex<OpenState>,
    status_events: Mutex<StatusEvents>,
    export_tracker: Mutex<ExportTracker>,
    prep_tracker: Mutex<PrepTracker>,
    mic_meter: MicMeter,
    proxy_backfill_started: Mutex<HashSet<String>>,
}

#[derive(Debug, Clone, Serialize)]
struct ExportedFileEntry {
    name: String,
    path: String,
    size_bytes: u64,
    modified_ms: u64,
    ext: String,
}

fn list_exported_files() -> (String, Vec<ExportedFileEntry>) {
    let dir = exports_dir();
    let dir_str = dir.to_string_lossy().into_owned();
    let Ok(entries) = fs::read_dir(&dir) else {
        return (dir_str, Vec::new());
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if !matches!(
            ext.as_str(),
            "mp4" | "mov" | "webm" | "gif" | "mkv" | "png" | "jpg" | "jpeg" | "srt" | "vtt"
        ) {
            continue;
        }
        let modified_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64);
        files.push(ExportedFileEntry {
            name: name.to_string(),
            path: path.to_string_lossy().into_owned(),
            size_bytes: meta.len(),
            modified_ms,
            ext,
        });
    }
    files.sort_by(|a, b| {
        b.modified_ms
            .cmp(&a.modified_ms)
            .then_with(|| a.name.cmp(&b.name))
    });
    (dir_str, files)
}

fn delete_exported_file(raw_name: &str) -> Result<(), (u16, String)> {
    let clean = sanitize_filename(raw_name).map_err(|e| (400, e))?;
    let dir = exports_dir();
    let Ok(canon_dir) = dir.canonicalize() else {
        return Err((404, "exports directory not found".into()));
    };
    let candidate = dir.join(&clean);
    let Ok(canon) = candidate.canonicalize() else {
        return Err((404, "export file not found".into()));
    };
    if !canon.starts_with(&canon_dir) || !canon.is_file() {
        return Err((403, "path outside exports directory".into()));
    }
    fs::remove_file(&canon).map_err(|e| (500, format!("failed to delete export: {e}")))
}

impl BridgeState {
    fn start_recording(&self, opts: RecordStartOptions) -> Result<RecordingStatus, String> {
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
    if let Ok(clean) = sanitize_filename(raw_name) {
        if !media_dir().join(&clean).is_file() && proxy_cache_dir().join(&clean).is_file() {
            serve_file_from_dir(req, raw_name, &proxy_cache_dir(), origin);
            return;
        }
    }
    serve_file_from_dir(req, raw_name, &media_dir(), origin);
}

fn serve_file_from_dir(req: Request, raw_name: &str, base_dir: &Path, origin: Option<&str>) {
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
    let path = base_dir.join(&clean);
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
    let (mut last_status, mut last_catalog, mut last_export, mut last_prep) =
        (None, None, None, None);
    loop {
        let mut events = String::new();
        let mut fast_tick = false;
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
            if tracker.active {
                fast_tick = true;
            }
            if last_export != Some(tracker.seq) && tracker.seq > 0 {
                let data = tracker.event();
                let _ = write!(events, "event: export\ndata: {data}\n\n");
                last_export = Some(tracker.seq);
            }
            drop(tracker);
            let prep = state
                .prep_tracker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if prep.has_active() {
                fast_tick = true;
            }
            if last_prep != Some(prep.seq) && prep.seq > 0 {
                let data = prep.event();
                let _ = write!(events, "event: media_prep\ndata: {data}\n\n");
                last_prep = Some(prep.seq);
            }
        }
        if events.is_empty() {
            events.push_str(": keepalive\n\n");
        }
        write!(writer, "{:x}\r\n{events}\r\n", events.len())?;
        writer.flush()?;
        state.touch();
        std::thread::sleep(if fast_tick {
            Duration::from_millis(120)
        } else {
            EVENT_INTERVAL
        });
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
        if vp.webcam_offset_ms.is_none() {
            vp.webcam_offset_ms = prev.webcam_offset_ms;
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
    let metrics = match reaper_audio::render_studio_mix_with_metrics(
        Path::new(&video.video_path),
        &edl,
        cfg,
        &video.audio_tracks,
        &temp,
    ) {
        Ok(m) => m,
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
            "lufs": metrics.integrated_lufs.is_finite().then_some(metrics.integrated_lufs),
            "loudness": {
                "integrated_lufs": metrics.integrated_lufs,
                "true_peak_dbtp": metrics.true_peak_dbtp,
            },
        }),
        origin,
    )
}

fn handle_request(mut req: Request, state: Arc<BridgeState>) {
    state.touch();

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
    let is_export_file_get = method == Method::Get && path_str.starts_with("/api/exports/file/");
    let is_events_get = method == Method::Get && path_str == "/api/events";
    if !is_authorized(
        &req,
        &state,
        is_media_get || is_export_file_get || is_events_get,
    ) {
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

    if is_export_file_get {
        let name = path_str.trim_start_matches("/api/exports/file/");
        serve_file_from_dir(req, name, &exports_dir(), origin_ref);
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
            let want_live = req
                .url()
                .split_once('?')
                .is_some_and(|(_, q)| q.split('&').any(|pair| pair == "live=1"))
                || state.ctrl.status().recording;
            json_ok(&read_audio_level_snapshot(&state.mic_meter, want_live), origin_ref)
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
            match load_project(&projects, id) {
                Ok(ReaperProject::Video(v)) => match transcribe_video_project(&v) {
                    Ok(cues) if cues.is_empty() => json_response(
                        422,
                        serde_json::json!({"error": "No speech was recognized; your captions were left unchanged"})
                            .to_string(),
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
                    if state.ctrl.status().recording {
                        let _ = req.respond(json_response(
                            409,
                            serde_json::json!({"error": "cannot run export while a recording is active"}).to_string(),
                            origin_ref,
                        ));
                        return;
                    }
                    let Some((job, cancel)) = state
                        .export_tracker
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .begin(&v.id)
                    else {
                        let _ = req.respond(json_response(
                            409,
                            serde_json::json!({"error": "Another export is still running; wait for it or cancel it first"})
                                .to_string(),
                            origin_ref,
                        ));
                        return;
                    };
                    let st_bg = Arc::clone(&state);
                    let opts_bg = payload.options;
                    let project_id = v.id.clone();
                    std::thread::spawn(move || {
                        let export_res = export_video_with_progress(&v, &opts_bg, &cancel, |progress| {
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
                            .finish(job, &export_res);
                    });
                    json_response(
                        202,
                        serde_json::json!({
                            "job": job,
                            "active": true,
                            "project_id": project_id,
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
            let job = state
                .export_tracker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .request_cancel();
            json_ok(&serde_json::json!({"cancelled": job.is_some(), "job": job}), origin_ref)
        }
        (Method::Get, "/api/status") => json_ok(&state.ctrl.status(), origin_ref),
        (Method::Get, "/api/stt/models") => json_ok(&list_stt_capabilities(), origin_ref),
        (Method::Post, "/api/stt/models/download") => {
            #[derive(Deserialize)]
            struct DownloadModelPayload {
                model_id: String,
            }
            match serde_json::from_str::<DownloadModelPayload>(&body) {
                Ok(p) => match download_whisper_model(&p.model_id) {
                    Ok(model) => json_ok(
                        &serde_json::json!({
                            "model": model,
                            "capabilities": list_stt_capabilities(),
                        }),
                        origin_ref,
                    ),
                    Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
                },
                Err(e) => json_response(400, serde_json::json!({"error": e.to_string()}).to_string(), origin_ref),
            }
        }
        (Method::Get, "/api/presets") => {
            let list = list_presets(&presets_dir());
            json_ok(&list, origin_ref)
        }
        (Method::Post, "/api/presets") => match serde_json::from_str::<StudioPreset>(&body) {
            Ok(mut preset) => {
                if preset.id.trim().is_empty() {
                    preset.id = new_id("preset");
                }
                match save_preset(&presets_dir(), &preset) {
                    Ok(()) => json_ok(&preset, origin_ref),
                    Err(e) => json_response(
                        400,
                        serde_json::json!({ "error": e }).to_string(),
                        origin_ref,
                    ),
                }
            }
            Err(e) => json_response(
                400,
                serde_json::json!({ "error": e.to_string() }).to_string(),
                origin_ref,
            ),
        },
        (Method::Delete, p) if p.starts_with("/api/presets/") => {
            let id = p.trim_start_matches("/api/presets/");
            match delete_preset(&presets_dir(), id) {
                Ok(deleted) => json_ok(&serde_json::json!({ "deleted": deleted }), origin_ref),
                Err(e) => json_response(
                    400,
                    serde_json::json!({ "error": e }).to_string(),
                    origin_ref,
                ),
            }
        }
        (Method::Get, "/api/prep") => {
            let payload = state
                .prep_tracker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .event();
            json_ok(&payload, origin_ref)
        }
        (Method::Get, "/api/exports") => {
            let (dir, files) = list_exported_files();
            json_ok(&serde_json::json!({ "dir": dir, "files": files }), origin_ref)
        }
        (Method::Delete, p) if p.starts_with("/api/exports/") => {
            let name = p.trim_start_matches("/api/exports/");
            match delete_exported_file(name) {
                Ok(()) => {
                    state.bump_catalog();
                    json_ok(&serde_json::json!({ "deleted": true }), origin_ref)
                }
                Err((code, msg)) => {
                    json_response(code, serde_json::json!({ "error": msg }).to_string(), origin_ref)
                }
            }
        }
        (Method::Get, "/api/projects") => {
            let projects = list_projects_full(&projects_dir());
            for proj in &projects {
                if let ReaperProject::Video(vp) = proj {
                    if vp.monitor_tracks.len() > 1 {
                        let missing: Vec<(String, PathBuf)> = vp
                            .monitor_tracks
                            .iter()
                            .filter(|tr| {
                                tr.proxy_path.is_none()
                                    && tr.video_path != vp.video_path
                                    && Path::new(&tr.video_path).is_file()
                            })
                            .map(|tr| (tr.name.clone(), PathBuf::from(&tr.video_path)))
                            .collect();
                        if !missing.is_empty() {
                            let should_start = state
                                .proxy_backfill_started
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .insert(vp.id.clone());
                            if should_start {
                                let st_cb = Arc::clone(&state);
                                let st_prep = Arc::clone(&state);
                                ensure_missing_monitor_proxies(
                                    vp.id.clone(),
                                    missing,
                                    Some(Arc::new(move || st_cb.bump_catalog())),
                                    Some(Arc::new(move |progress| {
                                        st_prep
                                            .prep_tracker
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                                            .update(progress);
                                    })),
                                );
                            }
                        }
                    }
                }
            }
            json_ok(&projects, origin_ref)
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
        (Method::Post, "/api/record/pause") => match state.ctrl.toggle_pause() {
            Ok(st) => json_ok(&st, origin_ref),
            Err(e) => json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref),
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
                        let out = std::process::Command::new("tesseract")
                            .arg(&safe_path)
                            .arg("stdout")
                            .arg("--psm")
                            .arg("3")
                            .output();
                        match out {
                            Ok(o) if o.status.success() => {
                                let text = String::from_utf8_lossy(&o.stdout).trim().to_string();
                                let mut copied = false;
                                if payload.copy.unwrap_or(true) && !text.is_empty() {
                                    let mut cmd = if Command::new("systemctl")
                                        .args(["--user", "is-system-running"])
                                        .stderr(Stdio::null())
                                        .output()
                                        .is_ok_and(|o| matches!(String::from_utf8_lossy(&o.stdout).trim(), "running" | "degraded"))
                                    {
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
                                json_response(
                                    200,
                                    serde_json::json!({"text": text, "copied": copied}).to_string(),
                                    origin_ref,
                                )
                            }
                            Ok(o) => json_response(
                                500,
                                serde_json::json!({"error": String::from_utf8_lossy(&o.stderr).trim()}).to_string(),
                                origin_ref,
                            ),
                            Err(e) => json_response(
                                500,
                                serde_json::json!({"error": format!("tesseract unavailable: {e}")}).to_string(),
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
                        Ok(bytes) => {
                            if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                                json_response(
                                    400,
                                    serde_json::json!({"error": "invalid PNG image data"}).to_string(),
                                    origin_ref,
                                )
                            } else {
                                let copied = if payload.copy.unwrap_or(false) {
                                    copy_png_bytes_to_clipboard(&bytes).is_ok()
                                } else {
                                    false
                                };
                                match write_unique_png(&screenshots_dir(), &safe_name, &bytes) {
                                    Ok(out) => json_response(
                                        200,
                                        serde_json::json!({"path": out.to_string_lossy(), "copied": copied}).to_string(),
                                        origin_ref,
                                    ),
                                    Err(e) => json_response(500, serde_json::json!({"error": e}).to_string(), origin_ref),
                                }
                            }
                        }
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
                    vp.telemetry_path = Some(tel_path.to_string_lossy().into_owned());
                    vp.zooms = generate_auto_zooms(&samples, vp.duration_ms, zoom_scale);
                    if !keystrokes.is_empty() {
                        vp.show_keystrokes = true;
                    }
                    let zoom_count = vp.zooms.len();
                    match save_project_cas(&projects_dir(), &ReaperProject::Video(vp), Some(expected)) {
                        Ok(saved) => {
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
                    let safe_id = match validate_project_id(&vp.id) {
                        Ok(s) => s,
                        Err(e) => {
                            let _ = req.respond(json_response(400, serde_json::json!({"error": e}).to_string(), origin_ref));
                            return;
                        }
                    };
                    let out_path = media_dir().join(format!("{safe_id}.frame-{t_ms}.png"));
                    let ok = reaper_core::capture::pdeathsig_command("ffmpeg")
                        .args([
                            "-y",
                            "-loglevel",
                            "error",
                            "-ss",
                            &format!("{:.3}", t_ms as f64 / 1000.0),
                            "-i",
                        ])
                        .arg(&vp.video_path)
                        .args(["-frames:v", "1"])
                        .arg(&out_path)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .is_ok_and(|s| s.success());
                    if !ok || !out_path.exists() {
                        json_response(500, r#"{"error":"failed to extract frame"}"#.into(), origin_ref)
                    } else {
                        json_ok(
                            &serde_json::json!({
                                "frame_path": out_path.to_string_lossy(),
                                "t_ms": t_ms,
                            }),
                            origin_ref,
                        )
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
                        masks: Vec::new(),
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
                    if state.ctrl.status().recording {
                        let _ = req.respond(json_response(
                            409,
                            serde_json::json!({"error": "cannot run NVENC export while a recording is active"}).to_string(),
                            origin_ref,
                        ));
                        return;
                    }
                    let Some((job, cancel)) = state
                        .export_tracker
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .begin(&v.id)
                    else {
                        let _ = req.respond(json_response(
                            409,
                            serde_json::json!({"error": "Another export is still running; wait for it or cancel it first"})
                                .to_string(),
                            origin_ref,
                        ));
                        return;
                    };
                    let export_res =
                        export_video_with_progress(&v, &payload.options, &cancel, |progress| {
                            state
                                .export_tracker
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .update(job, progress);
                        });
                    state
                        .export_tracker
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .finish(job, &export_res);
                    match export_res {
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
        catalog_seq: AtomicU64::new(1),
        open_state: Mutex::new(OpenState::default()),
        status_events: Mutex::new(StatusEvents::default()),
        export_tracker: Mutex::new(ExportTracker::default()),
        prep_tracker: Mutex::new(PrepTracker::default()),
        mic_meter: MicMeter::new(),
        proxy_backfill_started: Mutex::new(HashSet::new()),
    });

    {
        let st_cb = Arc::clone(&state);
        state
            .ctrl
            .set_on_catalog_change(Arc::new(move || st_cb.bump_catalog()));
        let st_prep = Arc::clone(&state);
        state.ctrl.set_on_media_prep(Arc::new(move |progress| {
            st_prep
                .prep_tracker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .update(progress);
        }));
    }

    let recovered = state.ctrl.recover_orphaned_recordings();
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
    if swept > 0 {
        eprintln!("reaper-bridge: swept {swept} stale temp export artifact(s)");
    }
    let (proxy_max_bytes, proxy_ttl) = reaper_core::storage::configured_proxy_cache_limits();
    let cache_report =
        reaper_core::storage::sweep_proxy_cache(&proxy_cache_dir(), proxy_max_bytes, proxy_ttl);
    if cache_report.removed_files > 0 {
        eprintln!(
            "reaper-bridge: swept {} cached proxy file(s), freed {} MiB",
            cache_report.removed_files,
            cache_report.freed_bytes / (1024 * 1024)
        );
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
            catalog_seq: AtomicU64::new(1),
            open_state: Mutex::new(OpenState::default()),
            status_events: Mutex::new(StatusEvents::default()),
            export_tracker: Mutex::new(ExportTracker::default()),
            prep_tracker: Mutex::new(PrepTracker::default()),
            mic_meter: MicMeter::new(),
            proxy_backfill_started: Mutex::new(HashSet::new()),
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
        let reply = request("GET /api/health");
        assert!(reply.starts_with("HTTP/1.1 200") && reply.contains(r#"{"ok":true}"#));
        drop((open_lock, event_lock, events, media, heavy));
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
            catalog_seq: AtomicU64::new(1),
            open_state: Mutex::new(OpenState::default()),
            status_events: Mutex::new(StatusEvents::default()),
            export_tracker: Mutex::new(ExportTracker::default()),
            prep_tracker: Mutex::new(PrepTracker::default()),
            mic_meter: MicMeter::new(),
            overlay: Arc::new(OverlayCapture::default()),
            recording_overlay: Mutex::new(None),
            proxy_backfill_started: Mutex::new(HashSet::new()),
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
        assert_eq!(t.request_cancel(), None);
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

        assert_eq!(t.request_cancel(), Some(job));
        assert!(cancel.load(Ordering::Relaxed));
        let seq = t.seq;
        t.finish(job, &Err(EXPORT_CANCELLED.into()));
        assert!(t.seq > seq);
        let ev = t.event();
        assert_eq!(ev["active"], false);
        assert_eq!(ev["outcome"], "cancelled");
        assert_eq!(t.request_cancel(), None, "cancel after finish is a no-op");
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
    fn mic_meter_backs_off_when_the_recorder_is_missing() {
        let meter = MicMeter::with_program("reaper-test-no-such-pw-cat");
        let (lvl, pk, _) = meter.read(true);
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
        let (_, _, live) = meter.read(true);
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
            let v = meter.volumes(probe);
            assert_eq!(v.mic_volume, 0.5);
        }
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn export_cancel_closes_once_the_export_reports_done() {
        let mut tracker = ExportTracker::default();
        let (job, flag) = tracker.begin("fixture").unwrap();
        tracker.update(job, progress(50));
        assert_eq!(tracker.request_cancel(), Some(job));
        flag.store(false, Ordering::Relaxed);
        let mut done = progress(100);
        done.stage = "done".into();
        tracker.update(job, done);
        assert_eq!(tracker.request_cancel(), None);
        assert!(!flag.load(Ordering::Relaxed));
    }
}
