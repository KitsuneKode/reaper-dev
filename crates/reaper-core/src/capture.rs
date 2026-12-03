use crate::hypr::{
    active_window, cursor_position, find_window_by_address, focused_monitor, list_monitors,
    list_visible_windows, HyprClient, HyprMonitor, Rect,
};
use crate::project::{
    exports_dir, media_dir, new_id, now_iso, projects_dir, save_project, save_project_cas,
    write_file_durable, BackdropConfig, CaptionStyle, FrameStyle, MonitorSwitch, MonitorTrack,
    ReaperProject, ScreenshotProject, VideoProject, VideoTrimRange, WebcamConfig,
};
use crate::telemetry::{generate_auto_zooms, CursorSample, KeystrokeEvent, TelemetrySidecar};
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
    pub source: Option<CaptureSource>,
    pub fps: u32,
    pub preset: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
}

#[derive(Debug, Clone)]
struct TimedCursorSample {
    realtime_us: u64,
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
    paused_offset_ms: u64,
    label: String,
}

#[derive(Debug, Clone)]
struct TimedMonitorSwitch {
    realtime_us: u64,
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
}

struct ActiveRecording {
    project_id: String,
    video_path: PathBuf,
    telemetry_path: PathBuf,
    log_path: PathBuf,
    marker_path: PathBuf,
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
        clear_marker_if_matches(&self.marker_path, &self.project_id);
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

fn now_realtime_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

impl ActiveRecording {
    fn stop_children(&mut self, primary_exited: bool) {
        self.stop_telemetry.store(true, Ordering::Relaxed);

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

        let deadline = Instant::now() + Duration::from_millis(2500);
        for monitor in &mut self.extra_monitors {
            reap_child(&mut monitor.child, deadline);
            let _ = fs::remove_file(&monitor.ipc_socket);
            let _ = fs::remove_file(&monitor.log_path);
        }
        reap_child(&mut self.child, deadline);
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

    fn next_ipc_id(&self) -> u64 {
        self.ipc_seq.fetch_add(1, Ordering::Relaxed) + 1
    }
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
    replay: Mutex<Option<ActiveReplay>>,
    on_catalog_change: Mutex<Option<CatalogCallback>>,
}

impl Default for RecorderController {
    fn default() -> Self {
        Self::new()
    }
}

fn lock_unpoison<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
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
        .is_some_and(|n| n != 0)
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

fn is_systemd_user_active() -> bool {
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
    monitors.iter().find(|(_, r)| {
        let bx = r.x as f64;
        let by = r.y as f64;
        let bw = r.width.max(1) as f64;
        let bh = r.height.max(1) as f64;
        px >= bx && px <= bx + bw && py >= by && py <= by + bh
    })
}

#[allow(clippy::too_many_arguments)]
fn spawn_hypr_event_listener(
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    paused_total_ms: Arc<AtomicU64>,
    bounds: Rect,
    tracked_monitors: Vec<(String, Rect)>,
    initial_monitor: Option<String>,
    samples: Arc<Mutex<Vec<TimedCursorSample>>>,
    keystrokes: Arc<Mutex<Vec<TimedKeystroke>>>,
    monitor_switches: Arc<Mutex<Vec<TimedMonitorSwitch>>>,
    cursor_shape_state: Arc<Mutex<Option<String>>>,
) {
    let Some(sock_path) = hypr_socket2_path() else {
        return;
    };
    thread::spawn(move || {
        let mut current_monitor = initial_monitor;
        while !stop.load(Ordering::Relaxed) {
            let Ok(stream) = UnixStream::connect(&sock_path) else {
                thread::sleep(Duration::from_millis(200));
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            while !stop.load(Ordering::Relaxed) {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if paused.load(Ordering::Relaxed) {
                            continue;
                        }
                        let trimmed = line.trim();
                        if let Some(rest) = trimmed.strip_prefix("focusedmon>>") {
                            if let Some(mon_name) = rest.split(',').next().map(str::trim) {
                                if !mon_name.is_empty()
                                    && tracked_monitors.iter().any(|(n, _)| n == mon_name)
                                {
                                    let changed = current_monitor.as_deref() != Some(mon_name);
                                    if changed {
                                        if let Some(prev) =
                                            current_monitor.replace(mon_name.to_string())
                                        {
                                            if let Ok(mut list) = monitor_switches.lock() {
                                                list.push(TimedMonitorSwitch {
                                                    realtime_us: now_realtime_us(),
                                                    paused_offset_ms: paused_total_ms
                                                        .load(Ordering::Relaxed),
                                                    from_monitor: prev,
                                                    to_monitor: mon_name.to_string(),
                                                });
                                            }
                                        }
                                    }
                                }
                            }
                            continue;
                        }
                        if let Some(win_info) = trimmed.strip_prefix("activewindow>>") {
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
                                    (bounds, current_monitor.clone())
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
                            if !clean.is_empty() {
                                if let Ok(mut list) = keystrokes.lock() {
                                    list.push(TimedKeystroke {
                                        realtime_us: now_realtime_us(),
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
        .find(|p| {
            fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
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
        c.binary == identity.binary && c.size == identity.size && c.modified_ns == identity.modified_ns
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

fn stop_orphaned_recorder(pid: u32) {
    let signal = |sig: &str| {
        let _ = Command::new("kill")
            .args([sig, &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    };
    signal("-INT");
    let deadline = Instant::now() + Duration::from_secs(10);
    while is_gsr_pid_alive(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    if is_gsr_pid_alive(pid) {
        signal("-KILL");
        let deadline = Instant::now() + Duration::from_secs(2);
        while is_gsr_pid_alive(pid) && Instant::now() < deadline {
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
}

fn recover_orphaned_recordings_in(
    mdir: &Path,
    pdir: &Path,
    marker_path: &Path,
    spawn_jobs: bool,
    reclaim_live: bool,
) -> Vec<String> {
    let mut recovered = Vec::new();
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
            let _ = fs::remove_file(&path);
            continue;
        };
        if is_gsr_pid_alive(meta.pid) {
            if !reclaim_live {
                continue;
            }
            stop_orphaned_recorder(meta.pid);
            if is_gsr_pid_alive(meta.pid) {
                continue;
            }
        }
        let _ = fs::remove_file(&meta.ipc_socket);
        let ts_path = first_frame_path(&meta.video_path);
        if !meta.video_path.exists()
            || fs::metadata(&meta.video_path).map(|m| m.len()).unwrap_or(0) == 0
        {
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(&ts_path);
            clear_marker_if_matches(marker_path, &meta.project_id);
            continue;
        }
        let Some((w, h, dur_ms)) = probe_video_metadata(&meta.video_path) else {
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(&ts_path);
            clear_marker_if_matches(marker_path, &meta.project_id);
            continue;
        };
        let proj = VideoProject {
            id: meta.project_id.clone(),
            revision: 1,
            title: format!("Recovered Take {}", chrono::Local::now().format("%H:%M")),
            created_at: meta.created_at,
            video_path: meta.video_path.to_string_lossy().into_owned(),
            proxy_path: None,
            peaks_path: None,
            poster_path: None,
            webcam_path: None,
            camera_sync: None,
            telemetry_path: meta
                .telemetry_path
                .is_file()
                .then(|| meta.telemetry_path.to_string_lossy().into_owned()),
            cursor_baked_in: meta.cursor_baked_in,
            audio_tracks: meta.audio_tracks,
            first_frame_mono_us: parse_first_frame_ts(&ts_path).map(|(mono, _)| mono),
            width: w,
            height: h,
            fps: meta.fps,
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
            webcam: WebcamConfig::default(),
            audio_mix: reaper_audio::AudioMixConfig::default(),
            preview_audio_path: None,
            monitor_tracks: Vec::new(),
            monitor_switches: Vec::new(),
            monitor_transition_ms: 320,
            telemetry: None,
            format: None,
            watermark: None,
        };
        if save_project(pdir, &ReaperProject::Video(proj.clone())).is_ok() {
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(&ts_path);
            clear_marker_if_matches(marker_path, &meta.project_id);
            if spawn_jobs {
                spawn_post_capture_jobs(proj.id.clone(), meta.video_path.clone(), None);
            }
            recovered.push(proj.id);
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
        let cache = crate::project::data_dir().join("cache").join("ffmpeg-encoders.json");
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
            if exited && !self.stopping.swap(true, Ordering::SeqCst) {
                active.take()
            } else {
                None
            }
        };
        if let Some(rec) = crashed {
            let _stop_guard = ResetFlag(&self.stopping);
            let _ = self.finish_recording(rec, true);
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
        match guard.as_ref() {
            Some(rec) => RecordingStatus {
                recording: true,
                paused: rec.paused_at.is_some(),
                replay_active,
                phase: if stopping_now {
                    "stopping".into()
                } else if rec.paused_at.is_some() {
                    "paused".into()
                } else {
                    "recording".into()
                },
                elapsed_ms: rec.current_elapsed_ms(),
                active_project_id: Some(rec.project_id.clone()),
                source: Some(rec.source),
                fps: rec.fps,
                preset: rec.preset.clone(),
            },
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
                source: None,
                fps: 60,
                preset: "share".into(),
            },
        }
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

        let inv = list_audio_inventory();
        validate_and_select_audio(&mut opts, &inv)?;

        let mdir = media_dir();
        let id = new_id("vid");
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
                    region_rect = scale_logical_rect_for_monitor(&logical_bounds, &mons);
                    capture_dims = (
                        region_rect.width.max(2) as u32,
                        region_rect.height.max(2) as u32,
                    );
                    "region".into()
                }
                CaptureSource::Region => {
                    let out = Command::new("slurp")
                        .output()
                        .map_err(|e| format!("slurp failed: {e}"))?;
                    if !out.status.success() {
                        return Err("selection cancelled".into());
                    }
                    let geom = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    let r = parse_slurp_rect(&geom)
                        .ok_or_else(|| "invalid selection geometry".to_string())?;
                    logical_bounds = r;
                    region_rect = scale_logical_rect_for_monitor(&logical_bounds, &mons);
                    capture_dims = (
                        region_rect.width.max(2) as u32,
                        region_rect.height.max(2) as u32,
                    );
                    "region".into()
                }
            }
        };

        let cursor_baked_in = is_software_cursor_active();
        let (args, audio_tracks) = build_gsr_args_with_ipc(
            &window_arg,
            &opts,
            &video_path,
            region_rect,
            Some(&ipc_socket),
        );

        let stderr_file =
            File::create(&log_path).map_err(|e| format!("cannot open recorder log: {e}"))?;
        let unit_name = format!("reaper-rec-{id}");
        let mut child = spawn_gsr_process(&unit_name, &args, stderr_file)?;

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
            for mon in &mons {
                if primary_monitor_name.as_deref() == Some(mon.name.as_str()) {
                    continue;
                }
                let safe_mon: String = mon
                    .name
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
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
                        });
                    }
                }
            }
        }

        let sidecar_meta = ActiveRecordingSidecar {
            project_id: id.clone(),
            video_path: video_path.clone(),
            telemetry_path: telemetry_path.clone(),
            ipc_socket: ipc_socket.clone(),
            pid: child.id(),
            fps: opts.fps,
            width: capture_dims.0,
            height: capture_dims.1,
            cursor_baked_in,
            audio_tracks: audio_tracks.clone(),
            created_at: now_iso(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&sidecar_meta) {
            let _ = write_file_durable(&sidecar_path, json.as_bytes());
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

        if opts.track_cursor {
            let initial_shape =
                active_window().map(|w| infer_cursor_shape(&w.class, false).to_string());
            let cursor_shape_state = Arc::new(Mutex::new(initial_shape));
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

            spawn_hypr_event_listener(
                Arc::clone(&stop_flag),
                Arc::clone(&paused_flag),
                Arc::clone(&paused_total_ms),
                logical_bounds,
                tracked_monitors,
                primary_monitor_name.clone(),
                Arc::clone(&samples),
                Arc::clone(&keystrokes),
                Arc::clone(&monitor_switches),
                Arc::clone(&cursor_shape_state),
            );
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
        let marker_path = recording_marker_path();
        let started_epoch = started_realtime_us / 1_000_000;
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
        let sanitized_target: String = target_label
            .chars()
            .filter(|c| *c != '\t' && *c != '\n' && *c != '\r')
            .collect();
        let marker_content = format!(
            "{id}\t{started_epoch}\t{sanitized_target}\t{}\n",
            child.id()
        );
        let _ = write_file_durable(&marker_path, marker_content.as_bytes());
        *guard = Some(ActiveRecording {
            project_id: id,
            video_path,
            telemetry_path,
            log_path,
            marker_path,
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
            paused_total_ms,
            paused_flag,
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
            stop_telemetry: stop_flag,
            samples,
            keystrokes,
            monitor_switches,
            ipc_seq: AtomicU64::new(0),
        });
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
        let nx = ((px - rec.logical_bounds.x as f64) / rec.logical_bounds.width.max(1) as f64)
            .clamp(0.0, 1.0);
        let ny = ((py - rec.logical_bounds.y as f64) / rec.logical_bounds.height.max(1) as f64)
            .clamp(0.0, 1.0);
        let click_shape = active_window()
            .map(|w| infer_cursor_shape(&w.class, true).to_string())
            .or_else(|| Some("pointer".into()));
        if let Ok(mut list) = rec.samples.lock() {
            list.push(TimedCursorSample {
                realtime_us: now_realtime_us(),
                paused_offset_ms: rec.paused_total_ms.load(Ordering::Relaxed),
                x: nx,
                y: ny,
                clicked: true,
                button: Some(button.unwrap_or_else(|| "left".into())),
                monitor: rec.primary_monitor_name.clone(),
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
        let first_frame_ts = parse_first_frame_ts(&first_frame_path(&rec.video_path));
        let mut saved_extra_tracks = Vec::new();
        for em in std::mem::take(&mut rec.extra_monitors) {
            let ts_path = first_frame_path(&em.video_path);
            let first_frame_offset_ms =
                first_frame_offset_ms(first_frame_ts, parse_first_frame_ts(&ts_path));
            let _ = fs::remove_file(ts_path);
            if fs::metadata(&em.video_path).is_ok_and(|m| m.len() > 1024) {
                saved_extra_tracks.push(MonitorTrack {
                    name: em.name,
                    x: em.rect.x,
                    y: em.rect.y,
                    width: em.width,
                    height: em.height,
                    video_path: em.video_path.to_string_lossy().into_owned(),
                    proxy_path: None,
                    first_frame_offset_ms,
                });
            } else {
                let _ = fs::remove_file(&em.video_path);
            }
        }
        let has_video = fs::metadata(&rec.video_path).is_ok_and(|m| m.len() > 0);
        let metadata = has_video
            .then(|| probe_video_metadata(&rec.video_path))
            .flatten();
        if !has_video || (interrupted && metadata.is_none()) {
            let log_tail = fs::read_to_string(&rec.log_path).unwrap_or_default();
            let _ = fs::remove_file(&rec.log_path);
            let _ = fs::remove_file(&rec.sidecar_path);
            let _ = fs::remove_file(first_frame_path(&rec.video_path));
            if let Some(camera) = rec.camera.take() {
                camera.discard();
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

        let (probed_w, probed_h, probed_ms) =
            metadata.unwrap_or((rec.width, rec.height, elapsed_ms.max(500)));
        let duration_ms = probed_ms.max(500);

        let raw_samples = lock_unpoison(&rec.samples).clone();
        let mut samples: Vec<CursorSample> = raw_samples
            .into_iter()
            .map(|s| {
                let rel_ms = s.realtime_us.saturating_sub(anchor_realtime_us) / 1000;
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
                let rel_ms = k.realtime_us.saturating_sub(anchor_realtime_us) / 1000;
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
        };
        if let Ok(json) = serde_json::to_string_pretty(&sidecar) {
            let _ = write_file_durable(&rec.telemetry_path, json.as_bytes());
        }
        let zooms = if rec.auto_zoom {
            generate_auto_zooms(&samples, duration_ms, 1.65)
        } else {
            Vec::new()
        };

        let (saved_webcam, camera_sync) = match rec
            .camera
            .take()
            .and_then(|camera| camera.finish(anchor_realtime_us))
        {
            Some((path, sync)) => (Some(path.to_string_lossy().into_owned()), Some(sync)),
            None => (None, None),
        };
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
                    video_path: rec.video_path.to_string_lossy().into_owned(),
                    proxy_path: None,
                    first_frame_offset_ms: None,
                });
            }
            monitor_tracks.extend(saved_extra_tracks);
        }
        let raw_switches = lock_unpoison(&rec.monitor_switches).clone();
        let mut monitor_switches: Vec<MonitorSwitch> = raw_switches
            .into_iter()
            .map(|sw| {
                let rel_ms = sw.realtime_us.saturating_sub(anchor_realtime_us) / 1000;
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
            camera_sync,
            telemetry_path: Some(rec.telemetry_path.to_string_lossy().into_owned()),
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
            chapters: Vec::new(),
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
        };
        save_project(&projects_dir(), &ReaperProject::Video(proj.clone()))
            .map_err(|e| e.to_string())?;
        let _ = fs::remove_file(&rec.sidecar_path);
        let _ = fs::remove_file(first_frame_path(&rec.video_path));

        // Kick off non-blocking background proxy + peaks + poster generation
        spawn_post_capture_jobs(
            rec.project_id.clone(),
            rec.video_path.clone(),
            self.catalog_callback(),
        );

        Ok(proj)
    }

    pub fn toggle_pause(&self) -> Result<RecordingStatus, String> {
        let mut guard = lock_unpoison(&self.active);
        let rec = guard
            .as_mut()
            .ok_or_else(|| "no active recording".to_string())?;
        let next_paused = rec.paused_at.is_none();
        let ipc_ok = rec.ipc_socket.exists()
            && send_gsr_ipc(
                &rec.ipc_socket,
                rec.next_ipc_id(),
                "set-paused",
                Some(serde_json::json!(next_paused)),
                Duration::from_secs(2),
            )
            .is_ok();
        if !ipc_ok && !signal_child(&rec.child, rustix::process::Signal::USR2) {
            return Err("recorder process is no longer running".into());
        }
        for em in &rec.extra_monitors {
            let _ = send_gsr_ipc(
                &em.ipc_socket,
                rec.next_ipc_id(),
                "set-paused",
                Some(serde_json::json!(next_paused)),
                Duration::from_secs(2),
            );
        }
        if let Some(p_at) = rec.paused_at.take() {
            let delta = p_at.elapsed().as_millis() as u64;
            let total = rec.paused_total_ms.fetch_add(delta, Ordering::Relaxed) + delta;
            rec.paused_flag.store(false, Ordering::Relaxed);
            if let Some(camera) = &mut rec.camera {
                camera.resume(total, delta);
            }
        } else {
            let screen_ms = rec.current_elapsed_ms();
            if let Some(camera) = &mut rec.camera {
                camera.pause(screen_ms);
            }
            rec.paused_at = Some(Instant::now());
            rec.paused_flag.store(true, Ordering::Relaxed);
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
        let mut args = vec![
            "-w".into(),
            target_mon,
            "-f".into(),
            opts.fps.clamp(30, 120).to_string(),
            "-r".into(),
            secs.to_string(),
            "-replay-storage".into(),
            "ram".into(),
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

        let mut child = pdeathsig_command("gpu-screen-recorder")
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
    let clamped_fps = opts.fps.clamp(24, 120);
    let keyint = clamped_fps.to_string();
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

fn probe_video_metadata(path: &Path) -> Option<(u32, u32, u64)> {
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

/// `ffmpeg` at low priority, so a proxy encode leaves the Studio responsive.
fn background_ffmpeg() -> Command {
    let mut cmd = pdeathsig_command("nice");
    cmd.args(["-n", "10", "ffmpeg"]);
    cmd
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
    let read = child.stdout.take().map(|mut stdout| runs.read_s16(&mut stdout));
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
    let proxy_path = media_dir().join(format!("{project_id}.proxy.mp4"));
    let nvenc_ok = background_ffmpeg()
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(video_path)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "0:a?",
            "-vf",
            "scale=-2:min(ih\\,1080),format=yuv420p",
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p1",
            "-cq",
            "23",
            "-g",
            "30",
            "-movflags",
            "+faststart",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
        ])
        .arg(&proxy_path)
        .status()
        .is_ok_and(|s| s.success());
    if nvenc_ok && proxy_path.exists() {
        return Some(proxy_path);
    }
    let vaapi_dev = std::fs::read_dir("/dev/dri").ok().and_then(|rd| {
        rd.flatten()
            .find(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("renderD"))
            })
            .map(|e| e.path())
    });
    if let Some(dev) = vaapi_dev {
        let vaapi_ok = background_ffmpeg()
            .args(["-y", "-loglevel", "error", "-vaapi_device"])
            .arg(&dev)
            .args(["-i"])
            .arg(video_path)
            .args([
                "-map",
                "0:v:0",
                "-map",
                "0:a?",
                "-vf",
                "scale=-2:min(ih\\,1080),format=nv12,hwupload",
                "-c:v",
                "h264_vaapi",
                "-qp",
                "23",
                "-g",
                "30",
                "-movflags",
                "+faststart",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
            ])
            .arg(&proxy_path)
            .status()
            .is_ok_and(|s| s.success());
        if vaapi_ok && proxy_path.exists() {
            return Some(proxy_path);
        }
    }
    let sw_ok = background_ffmpeg()
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(video_path)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "0:a?",
            "-vf",
            "scale=-2:min(ih\\,1080),format=yuv420p",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-crf",
            "23",
            "-g",
            "30",
            "-movflags",
            "+faststart",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
        ])
        .arg(&proxy_path)
        .status()
        .is_ok_and(|s| s.success());
    if sw_ok && proxy_path.exists() {
        Some(proxy_path)
    } else {
        None
    }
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
    let mut child = Command::new("wl-copy")
        .args(["--type", "image/png"])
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
        assert!(args.windows(2).any(|w| w[0] == "-keyint" && w[1] == "60"));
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
            });
        }
        let companion_pids: Vec<_> = std::iter::once(webcam_pid)
            .chain(companions.iter().map(|monitor| monitor.child.id()))
            .collect();
        let stop_telemetry = Arc::new(AtomicBool::new(false));
        let ctrl = RecorderController::new();
        *lock_unpoison(&ctrl.active) = Some(ActiveRecording {
            project_id: "take".into(),
            video_path: video.clone(),
            telemetry_path: base.join("take.kcap.json"),
            log_path: primary_log.clone(),
            marker_path: marker.clone(),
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
            samples: Arc::default(),
            keystrokes: Arc::default(),
            monitor_switches: Arc::default(),
            ipc_seq: AtomicU64::new(0),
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

        let mut fake = Command::new("bash")
            .args(["-c", "exec -a gpu-screen-recorder sleep 30"])
            .spawn()
            .unwrap();
        let pid = fake.id();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !is_gsr_pid_alive(pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(is_gsr_pid_alive(pid));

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
            let samples: Vec<f32> = pcm.iter().map(|v| (f32::from(*v) / 32768.0).abs()).collect();
            assert_eq!(runs.buckets(600), Some(exact_peaks(&samples, 600)), "{count} samples");
        }
        let count = 45 * 60 * 8000;
        let mut runs = PeakRuns::default();
        let mut samples = Vec::with_capacity(count);
        for i in 0..count {
            let v = (f32::from(wave(i)) / 32768.0).abs() * if i % 400_000 < 8_000 { 1.0 } else { 0.2 };
            runs.push(v);
            samples.push(v);
        }
        assert!(runs.runs.len() < PeakRuns::LIMIT, "{} runs kept", runs.runs.len());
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
}
