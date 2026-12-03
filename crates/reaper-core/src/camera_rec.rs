//! The webcam recorder. A pause ends the current ffmpeg segment and a resume starts a new
//! one, so the camera never stalls on a wall-clock frame rate the way a stopped process
//! does. Each segment's first frame is read from ffmpeg's wall-clock start time; at the end
//! the segments are joined and described as a [`CameraSync`].

use crate::capture::pdeathsig_command;
use reaper_scene::{CameraPause, CameraSegment, CameraSync, CAMERA_SYNC_VERSION};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const STOP_GRACE: Duration = Duration::from_millis(3000);
/// A first-frame time further than this from the spawn is a clock we can't use.
const PLAUSIBLE_START_US: u64 = 30_000_000;

fn realtime_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub(crate) enum CameraInput {
    Device(String),
    /// 64×64 grey frames written in real time, each showing the wall-clock millisecond it
    /// was taken at as 16 black or white blocks.
    #[cfg(test)]
    Clock,
}

impl CameraInput {
    fn device(&self) -> Option<&str> {
        match self {
            Self::Device(device) => Some(device),
            #[cfg(test)]
            Self::Clock => None,
        }
    }

    fn available(&self) -> bool {
        match self {
            Self::Device(device) => Path::new(device).exists(),
            #[cfg(test)]
            Self::Clock => true,
        }
    }

    /// `mode` is what the device was asked for; `None` keeps the device's own default.
    /// `-ts mono2abs` turns the driver's monotonic stamps into wall-clock ones, so the
    /// `start:` ffmpeg logs is the first frame's real time rather than the spawn's.
    fn args(&self, mode: Option<&V4l2Mode>) -> Vec<String> {
        let owned = |v: &[&str]| v.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        match self {
            Self::Device(device) => {
                let mut a = owned(&["-f", "v4l2", "-ts", "mono2abs"]);
                if let Some(mode) = mode {
                    a.extend([
                        "-input_format".to_string(),
                        mode.format.clone(),
                        "-video_size".to_string(),
                        format!("{}x{}", mode.width, mode.height),
                        "-framerate".to_string(),
                        "30".to_string(),
                    ]);
                }
                a.push("-i".to_string());
                a.push(device.clone());
                a
            }
            #[cfg(test)]
            Self::Clock => owned(&[
                "-use_wallclock_as_timestamps",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "gray",
                "-video_size",
                "64x64",
                "-framerate",
                "30",
                "-i",
                "pipe:0",
            ]),
        }
    }
}

/// A capture mode a V4L2 device lists: ffmpeg's name for the pixel format and a size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct V4l2Mode {
    pub format: String,
    pub width: u32,
    pub height: u32,
}

/// The mode to ask a camera for, from `ffmpeg -f v4l2 -list_formats all` output: the
/// size closest to 1280×720 that is no taller than 1080, compressed before raw at equal
/// size (raw 720p overruns USB 2 at 30 fps). `None` when the device lists only ranges
/// (v4l2loopback) or nothing ffmpeg can name, so its own default stands.
pub(crate) fn choose_v4l2_mode(listing: &str) -> Option<V4l2Mode> {
    let mut best: Option<((u8, u64, u8), V4l2Mode)> = None;
    for line in listing.lines() {
        let Some((_, rest)) = line.split_once("] ") else {
            continue;
        };
        let (compressed, rest) = if let Some(r) = rest.strip_prefix("Compressed") {
            (true, r)
        } else if let Some(r) = rest.strip_prefix("Raw") {
            (false, r)
        } else {
            continue;
        };
        let rest = rest.trim_start_matches([' ', ':']);
        let fields: Vec<&str> = rest.split(" : ").map(str::trim).collect();
        if fields.len() < 3 {
            continue;
        }
        let format = fields[0];
        if format.is_empty() || format == "Unsupported" || format.contains(' ') {
            continue;
        }
        for size in fields[2].split_whitespace() {
            let Some((w, h)) = size.split_once('x') else {
                continue;
            };
            let (Ok(width), Ok(height)) = (w.parse::<u32>(), h.parse::<u32>()) else {
                continue;
            };
            if width == 0 || height == 0 || height > 1080 {
                continue;
            }
            let exact = u8::from(width == 1280 && height == 720);
            let area = u64::from(width) * u64::from(height);
            const TARGET: u64 = 1280 * 720;
            let fit = if area <= TARGET {
                area
            } else {
                TARGET * TARGET / area
            };
            let key = (exact, fit, u8::from(compressed));
            if best.as_ref().is_none_or(|(k, _)| key > *k) {
                best = Some((
                    key,
                    V4l2Mode {
                        format: format.to_string(),
                        width,
                        height,
                    },
                ));
            }
        }
    }
    best.map(|(_, mode)| mode)
}

static MODES: std::sync::Mutex<Vec<(String, Option<V4l2Mode>)>> = std::sync::Mutex::new(Vec::new());

/// The mode for `device`, asked of the device once per bridge.
fn device_mode(device: &str) -> Option<V4l2Mode> {
    if let Some((_, mode)) = crate::capture::lock_unpoison(&MODES)
        .iter()
        .find(|(d, _)| d == device)
    {
        return mode.clone();
    }
    let listing = pdeathsig_command("ffmpeg")
        .args(["-hide_banner", "-f", "v4l2", "-list_formats", "all", "-i"])
        .arg(device)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
        .unwrap_or_default();
    let mode = choose_v4l2_mode(&listing);
    crate::capture::lock_unpoison(&MODES).push((device.to_string(), mode.clone()));
    mode
}

/// One camera segment as the take journal records it: its file, its log (which holds
/// ffmpeg's first-frame time) and where it sits on the screen clock.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct CameraPart {
    pub path: PathBuf,
    pub log: PathBuf,
    pub spawned_realtime_us: u64,
    pub paused_before_ms: u64,
    pub paused_at_screen_ms: Option<u64>,
}

type Segment = CameraPart;

/// Everything needed to rebuild a camera take after a crash.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct CameraJournal {
    pub final_path: PathBuf,
    pub parts: Vec<CameraPart>,
    pub pauses: Vec<CameraPause>,
}

/// A finished camera take.
#[derive(Debug)]
pub(crate) struct CameraTake {
    pub path: PathBuf,
    pub sync: CameraSync,
    /// Parts not yet joined into `path` because the join failed; the project lists them
    /// and a later job joins them.
    pub pending_parts: Vec<PathBuf>,
    /// Files to remove once the project that points at `path` is durably saved.
    pub leftovers: Vec<PathBuf>,
}

struct Running {
    child: Child,
    segment: Segment,
}

pub(crate) struct CameraRecorder {
    input: CameraInput,
    final_path: PathBuf,
    running: Option<Running>,
    stopping: Vec<(Option<JoinHandle<()>>, Segment)>,
    pauses: Vec<CameraPause>,
    paused_screen_ms: Option<u64>,
    /// The VA-API render node (and the driver it needs) segments encode on; `None` encodes
    /// with libx264. Chosen once so every segment of a take uses the same encoder.
    vaapi: Option<(PathBuf, Option<&'static str>)>,
    mode: Option<V4l2Mode>,
}

/// How long a VA-API encoder gets to fail on a bad node before libx264 takes over.
const VAAPI_PROBE: Duration = Duration::from_millis(80);

impl CameraRecorder {
    /// Starts the first segment; `None` when the device is missing or ffmpeg can't start.
    pub(crate) fn start(input: CameraInput, final_path: PathBuf) -> Option<Self> {
        if !input.available() {
            return None;
        }
        let mut rec = Self {
            input,
            final_path,
            running: None,
            stopping: Vec::new(),
            pauses: Vec::new(),
            paused_screen_ms: None,
            vaapi: None,
            mode: None,
        };
        if let Some(device) = rec.input.device() {
            rec.mode = device_mode(device);
            rec.vaapi = crate::capture::find_vaapi_render_node();
        }
        rec.spawn_segment(0).then_some(rec)
    }

    pub(crate) fn is_running(&mut self) -> bool {
        self.running
            .as_mut()
            .is_some_and(|r| r.child.try_wait().is_ok_and(|s| s.is_none()))
    }

    fn segment_path(&self, index: usize) -> PathBuf {
        if index == 0 {
            return self.final_path.clone();
        }
        let stem = self
            .final_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("camera");
        self.final_path
            .with_file_name(format!("{stem}.{index}.mp4"))
    }

    fn segment_count(&self) -> usize {
        self.stopping.len() + usize::from(self.running.is_some())
    }

    fn spawn_segment(&mut self, paused_before_ms: u64) -> bool {
        let path = self.segment_path(self.segment_count());
        let log = path.with_extension("log");
        let spawned = loop {
            let Ok(log_file) = fs::File::create(&log) else {
                return false;
            };
            let spawned_realtime_us = realtime_us();
            let mut cmd = pdeathsig_command("ffmpeg");
            cmd.args(["-y", "-nostats", "-loglevel", "info"]);
            if let Some((node, driver)) = &self.vaapi {
                if let Some(driver) = driver {
                    cmd.env("LIBVA_DRIVER_NAME", driver);
                }
                cmd.arg("-vaapi_device").arg(node);
            }
            cmd.args(self.input.args(self.mode.as_ref())).args([
                "-fps_mode",
                "passthrough",
                "-enc_time_base",
                "1:90000",
                "-g",
                "30",
            ]);
            if self.vaapi.is_some() {
                cmd.args([
                    "-vf",
                    "format=nv12,hwupload",
                    "-c:v",
                    "h264_vaapi",
                    "-qp",
                    "23",
                ]);
            } else {
                cmd.args([
                    "-c:v",
                    "libx264",
                    "-preset",
                    "ultrafast",
                    "-pix_fmt",
                    "yuv420p",
                ]);
            }
            let child = cmd
                .args(["-movflags", "+hybrid_fragmented+frag_keyframe"])
                .arg(&path)
                .stdin(self.stdin())
                .stdout(Stdio::null())
                .stderr(Stdio::from(log_file))
                .spawn();
            match child {
                Ok(mut child) if self.vaapi.is_some() => {
                    std::thread::sleep(VAAPI_PROBE);
                    if child.try_wait().is_ok_and(|st| st.is_none()) {
                        break Ok((child, spawned_realtime_us));
                    }
                    let _ = child.wait();
                    self.vaapi = None;
                }
                Ok(child) => break Ok((child, spawned_realtime_us)),
                Err(e) => break Err(e),
            }
        };
        match spawned {
            Ok((mut child, spawned_realtime_us)) => {
                self.feed(&mut child);
                self.running = Some(Running {
                    child,
                    segment: Segment {
                        path,
                        log,
                        spawned_realtime_us,
                        paused_before_ms,
                        paused_at_screen_ms: None,
                    },
                });
                true
            }
            Err(_) => {
                let _ = fs::remove_file(&log);
                false
            }
        }
    }

    #[cfg(not(test))]
    fn stdin(&self) -> Stdio {
        Stdio::null()
    }

    #[cfg(not(test))]
    fn feed(&self, _child: &mut Child) {}

    #[cfg(test)]
    fn stdin(&self) -> Stdio {
        match self.input {
            CameraInput::Clock => Stdio::piped(),
            CameraInput::Device(_) => Stdio::null(),
        }
    }

    #[cfg(test)]
    fn feed(&self, child: &mut Child) {
        use std::io::Write;
        let Some(mut pipe) = child.stdin.take() else {
            return;
        };
        let _ = rustix::pipe::fcntl_setpipe_size(&pipe, 64 * 64);
        std::thread::spawn(move || {
            let period = Duration::from_micros(33_333);
            let mut next = Instant::now();
            loop {
                let frame = tests::clock_frame(realtime_us() / 1000);
                if pipe.write_all(&frame).is_err() {
                    break;
                }
                next += period;
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        });
    }

    /// Waits for every stopped segment's ffmpeg to exit, so the device is free again.
    fn join_stopped(&mut self) {
        for (reaper, _) in &mut self.stopping {
            if let Some(handle) = reaper.take() {
                let _ = handle.join();
            }
        }
    }

    fn stop_running(&mut self, paused_at_screen_ms: Option<u64>) {
        let Some(Running {
            mut child,
            mut segment,
        }) = self.running.take()
        else {
            return;
        };
        segment.paused_at_screen_ms = paused_at_screen_ms;
        crate::capture::interrupt_child(&child);
        let reaper = std::thread::spawn(move || {
            crate::capture::reap_child(&mut child, Instant::now() + STOP_GRACE);
        });
        self.stopping.push((Some(reaper), segment));
    }

    /// Ends the current segment at `screen_ms` of the screen recording.
    pub(crate) fn pause(&mut self, screen_ms: u64) {
        self.stop_running(Some(screen_ms));
        self.paused_screen_ms = Some(screen_ms);
    }

    /// Starts a new segment; `paused_total_ms` counts every pause so far, this one included.
    pub(crate) fn resume(&mut self, paused_total_ms: u64, paused_ms: u64) {
        if let Some(screen_ms) = self.paused_screen_ms.take() {
            self.pauses.push(CameraPause {
                screen_ms: screen_ms as f64,
                paused_ms: paused_ms as f64,
            });
        }
        if self.running.is_none() {
            self.join_stopped();
            let _ = self.spawn_segment(paused_total_ms);
        }
    }

    /// Stops every segment and waits for ffmpeg to write them out.
    pub(crate) fn stop(&mut self) {
        self.stop_running(None);
        self.join_stopped();
    }

    /// Removes every file this recorder wrote.
    pub(crate) fn discard(mut self) {
        self.stop();
        for (_, seg) in self.stopping.drain(..) {
            let _ = fs::remove_file(&seg.path);
            let _ = fs::remove_file(&seg.log);
        }
    }

    /// The parts written so far, the running one included.
    pub(crate) fn journal(&self) -> CameraJournal {
        let mut parts: Vec<CameraPart> = self.stopping.iter().map(|(_, seg)| seg.clone()).collect();
        if let Some(run) = &self.running {
            parts.push(run.segment.clone());
        }
        CameraJournal {
            final_path: self.final_path.clone(),
            parts,
            pauses: self.pauses.clone(),
        }
    }

    /// Stops the camera and assembles the take for a screen recording whose first frame
    /// was taken at `screen_anchor_realtime_us`. Nothing is deleted: the caller removes
    /// the take's `leftovers` after the project is saved.
    pub(crate) fn finish(mut self, screen_anchor_realtime_us: u64) -> Option<CameraTake> {
        self.stop();
        let journal = CameraJournal {
            final_path: self.final_path.clone(),
            parts: self.stopping.drain(..).map(|(_, seg)| seg).collect(),
            pauses: std::mem::take(&mut self.pauses),
        };
        assemble_camera(journal, screen_anchor_realtime_us, false)
    }
}

/// Builds a camera take from its journal. `strict` (crash recovery) remuxes every part
/// and decodes its tail, because a truncated fragmented MP4 can still probe at full
/// length. A part that can't be read is moved to quarantine, never deleted.
pub(crate) fn assemble_camera(
    journal: CameraJournal,
    screen_anchor_realtime_us: u64,
    strict: bool,
) -> Option<CameraTake> {
    let mut leftovers = Vec::new();
    let mut kept = Vec::new();
    for seg in journal.parts {
        let start_us = fs::read_to_string(&seg.log)
            .ok()
            .and_then(|log| parse_wallclock_start_us(&log))
            .filter(|&us| us.abs_diff(seg.spawned_realtime_us) < PLAUSIBLE_START_US)
            .unwrap_or(seg.spawned_realtime_us);
        leftovers.push(seg.log.clone());
        if fs::metadata(&seg.path).map_or(true, |m| m.len() == 0) {
            leftovers.push(seg.path.clone());
            continue;
        }
        let duration_ms = if strict {
            salvage(&seg.path)
        } else {
            probe_duration_ms(&seg.path).or_else(|| salvage(&seg.path))
        };
        match duration_ms {
            Some(duration_ms) => kept.push((seg, start_us, duration_ms)),
            None => quarantine(&seg.path),
        }
    }
    if kept.is_empty() {
        return None;
    }
    let mut segments = Vec::with_capacity(kept.len());
    let mut camera_ms = 0.0;
    for (seg, start_us, duration_ms) in &kept {
        let wall_ms = (*start_us as f64 - screen_anchor_realtime_us as f64) / 1000.0;
        let screen_ms = wall_ms - seg.paused_before_ms as f64;
        let usable_ms = seg
            .paused_at_screen_ms
            .map_or(*duration_ms, |end| duration_ms.min(end as f64 - screen_ms));
        if usable_ms > 0.0 {
            segments.push(CameraSegment {
                screen_ms,
                camera_ms,
                duration_ms: usable_ms,
            });
        }
        camera_ms += duration_ms;
    }
    let paths: Vec<PathBuf> = kept.iter().map(|(s, _, _)| s.path.clone()).collect();
    let mut path = journal.final_path.clone();
    let mut pending_parts = Vec::new();
    if paths.len() > 1 || paths[0] != journal.final_path {
        match join_segments(&paths, &journal.final_path, camera_ms) {
            Ok(()) => leftovers.extend(paths.iter().filter(|p| **p != journal.final_path).cloned()),
            Err(err) => {
                eprintln!("reaper: camera parts kept unjoined: {err}");
                path = paths[0].clone();
                pending_parts = paths[1..].to_vec();
            }
        }
    }
    Some(CameraTake {
        path,
        sync: CameraSync {
            version: CAMERA_SYNC_VERSION,
            segments,
            pauses: journal.pauses,
        },
        pending_parts,
        leftovers,
    })
}

/// Joins `parts` onto the end of `first` (a take whose earlier join failed).
pub(crate) fn join_pending(first: &Path, parts: &[PathBuf]) -> Result<(), String> {
    let mut all = vec![first.to_path_buf()];
    all.extend(parts.iter().cloned());
    let expected: f64 = all
        .iter()
        .map(|p| probe_duration_ms(p).ok_or_else(|| format!("{} is unreadable", p.display())))
        .sum::<Result<f64, String>>()?;
    join_segments(&all, first, expected)
}

/// Remuxes `path` up to its last whole packet and checks that its tail decodes, trimming
/// the end further if it doesn't. Replaces `path` and returns its duration on success.
pub(crate) fn salvage(path: &Path) -> Option<f64> {
    let out = path.with_extension("salvage.mp4");
    let probed = probe_duration_ms(path);
    for trim_s in [0.0, 1.0, 3.0] {
        let mut cmd = pdeathsig_command("ffmpeg");
        cmd.args(["-y", "-v", "error", "-err_detect", "ignore_err", "-i"])
            .arg(path);
        if trim_s > 0.0 {
            let total = probed? / 1000.0;
            if total <= trim_s {
                break;
            }
            cmd.args(["-t", &format!("{:.3}", total - trim_s)]);
        }
        let ok = cmd
            .args(["-map", "0", "-c", "copy", "-movflags", "+faststart"])
            .arg(&out)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok && tail_decodes(&out) {
            if let Some(ms) = probe_duration_ms(&out) {
                if fs::rename(&out, path).is_ok() {
                    return Some(ms);
                }
            }
        }
        let _ = fs::remove_file(&out);
    }
    None
}

/// True when the last two seconds of `path` decode without an error.
pub(crate) fn tail_decodes(path: &Path) -> bool {
    pdeathsig_command("ffmpeg")
        .args(["-v", "error", "-sseof", "-2", "-i"])
        .arg(path)
        .args(["-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .is_ok_and(|o| o.status.success() && o.stderr.is_empty())
}

/// Moves a file Reaper could not read into `quarantine/` beside it, so a later tool or
/// person can still try; it is never deleted.
pub(crate) fn quarantine(path: &Path) {
    let Some((dir, name)) = path.parent().zip(path.file_name()) else {
        return;
    };
    let qdir = dir.join("quarantine");
    let _ = fs::create_dir_all(&qdir);
    let target = qdir.join(name);
    match fs::rename(path, &target) {
        Ok(()) => eprintln!(
            "reaper: {} could not be read; kept in {}",
            name.to_string_lossy(),
            qdir.display()
        ),
        Err(e) => eprintln!("reaper: {} could not be read or moved: {e}", path.display()),
    }
}

#[cfg(test)]
impl CameraRecorder {
    /// A recorder whose segment is a stopped process, as a hung camera would be.
    pub(crate) fn stalled_for_test(path: &Path) -> std::io::Result<Self> {
        let child = Command::new("sleep").arg("30").spawn()?;
        crate::capture::stop_child_for_test(&child);
        Ok(Self {
            input: CameraInput::Device(String::new()),
            final_path: path.to_path_buf(),
            running: Some(Running {
                child,
                segment: Segment {
                    path: path.to_path_buf(),
                    log: path.with_extension("log"),
                    spawned_realtime_us: 0,
                    paused_before_ms: 0,
                    paused_at_screen_ms: None,
                },
            }),
            stopping: Vec::new(),
            pauses: Vec::new(),
            vaapi: None,
            mode: None,
            paused_screen_ms: None,
        })
    }

    pub(crate) fn pid_for_test(&self) -> u32 {
        self.running.as_ref().map_or(0, |r| r.child.id())
    }
}

impl Drop for CameraRecorder {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The wall-clock time of the first frame, from ffmpeg's `start:` for a wall-clock input.
pub(crate) fn parse_wallclock_start_us(log: &str) -> Option<u64> {
    let line = log
        .lines()
        .find(|l| l.contains("Duration:") && l.contains("start:"))?;
    let raw = line.split("start:").nth(1)?.split(',').next()?.trim();
    let secs: f64 = raw.parse().ok()?;
    (secs.is_finite() && secs > 1.0e9).then(|| (secs * 1_000_000.0).round() as u64)
}

fn probe_duration_ms(path: &Path) -> Option<f64> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=nw=1:nk=1",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let secs: f64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
    (secs.is_finite() && secs > 0.0).then_some(secs * 1000.0)
}

/// Concatenates `parts` into `out` and keeps the result only when its length matches the
/// parts' (`expected_ms`); on failure every part is left as it was.
fn join_segments(parts: &[PathBuf], out: &Path, expected_ms: f64) -> Result<(), String> {
    if parts
        .iter()
        .any(|p| p.to_string_lossy().contains(['\n', '\r']))
    {
        return Err("a camera part's path holds a line break".into());
    }
    let list = out.with_extension("concat.txt");
    let joined = out.with_extension("joined.mp4");
    let mut text = String::new();
    for p in parts {
        let escaped = p.to_string_lossy().replace('\'', r"'\''");
        text.push_str(&format!("file '{escaped}'\n"));
    }
    fs::write(&list, text).map_err(|e| e.to_string())?;
    let status = pdeathsig_command("ffmpeg")
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
        ])
        .arg(&list)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(&joined)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = fs::remove_file(&list);
    let fail = |msg: String| {
        let _ = fs::remove_file(&joined);
        Err(msg)
    };
    match status {
        Ok(s) if s.success() => {}
        Ok(s) => return fail(format!("ffmpeg concat exited with {s}")),
        Err(e) => return fail(e.to_string()),
    }
    let tolerance = 100.0 + 40.0 * parts.len() as f64;
    match probe_duration_ms(&joined) {
        Some(ms) if (ms - expected_ms).abs() <= tolerance => {}
        Some(ms) => {
            return fail(format!(
                "joined camera is {ms:.0} ms, parts hold {expected_ms:.0} ms"
            ))
        }
        None => return fail("joined camera is unreadable".into()),
    }
    if let Ok(f) = fs::File::open(&joined) {
        let _ = f.sync_all();
    }
    fs::rename(&joined, out).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_cameras_for_720p_preferring_compressed_and_leaves_loopbacks_alone() {
        let uvc = "\
[video4linux2,v4l2 @ 0x5] Compressed:       mjpeg :          Motion-JPEG : 1920x1080 1280x720 640x480
[video4linux2,v4l2 @ 0x5] Raw       :     yuyv422 :           YUYV 4:2:2 : 640x480 1280x720";
        assert_eq!(
            choose_v4l2_mode(uvc),
            Some(V4l2Mode {
                format: "mjpeg".into(),
                width: 1280,
                height: 720
            })
        );

        let raw_only = "\
[video4linux2,v4l2 @ 0x5] Raw       :     yuyv422 :           YUYV 4:2:2 : 640x480 960x540 1920x1080";
        assert_eq!(
            choose_v4l2_mode(raw_only),
            Some(V4l2Mode {
                format: "yuyv422".into(),
                width: 960,
                height: 540
            })
        );

        let tall =
            "[v4l2 @ 0x5] Raw       :        nv12 :         Y/UV 4:2:0 : 1920x1080 3840x2160";
        assert_eq!(
            choose_v4l2_mode(tall),
            Some(V4l2Mode {
                format: "nv12".into(),
                width: 1920,
                height: 1080
            })
        );

        let loopback = "[video4linux2,v4l2 @ 0x5] Raw       :     yuv420p :     Planar YUV 4:2:0 : {32-8192, 2}x{32-8192, 2}";
        assert_eq!(choose_v4l2_mode(loopback), None);
        assert_eq!(
            choose_v4l2_mode("/dev/video9: No such file or directory"),
            None
        );
    }

    #[test]
    fn reads_the_wallclock_start_ffmpeg_reports() {
        let log = "Input #0, video4linux2,v4l2, from '/dev/video0':\n  Duration: N/A, start: 1796288666.866667, bitrate: N/A\n";
        assert_eq!(parse_wallclock_start_us(log), Some(1_796_288_666_866_667));
        assert_eq!(
            parse_wallclock_start_us("  Duration: N/A, start: 0.000000, bitrate: N/A"),
            None
        );
        assert_eq!(parse_wallclock_start_us(""), None);
    }

    pub(super) fn clock_frame(ms: u64) -> Vec<u8> {
        let bits = ms & 0xffff;
        (0..64 * 64)
            .map(|i| {
                let (x, y) = (i % 64, i / 64);
                let bit = (y / 16) * 4 + x / 16;
                if bits >> bit & 1 == 1 {
                    235
                } else {
                    16
                }
            })
            .collect()
    }

    fn read_pts_ms(path: &Path) -> Vec<f64> {
        let out = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
            .args(["frame=pts_time", "-of", "csv=p=0"])
            .arg(path)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.trim().trim_end_matches(',').parse::<f64>().ok())
            .map(|s| s * 1000.0)
            .collect()
    }

    fn read_clocks(path: &Path) -> Vec<u64> {
        let out = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-i"])
            .arg(path)
            .args([
                "-fps_mode",
                "passthrough",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "gray",
                "pipe:1",
            ])
            .output()
            .unwrap();
        out.stdout
            .as_chunks::<{ 64 * 64 }>()
            .0
            .iter()
            .map(|f| {
                (0..16).fold(0u64, |acc, bit| {
                    let (bx, by) = (bit % 4, bit / 4);
                    let v = f[(by * 16 + 8) * 64 + bx * 16 + 8];
                    acc | (u64::from(v > 128) << bit)
                })
            })
            .collect()
    }

    /// Records a camera whose every frame shows the wall-clock time it was taken, through
    /// two pauses, then checks every segment keeps its real length (no stretching) and that
    /// every frame sits where the stored sync puts that moment. Each segment's first frame
    /// waits in the pipe while ffmpeg starts, which a real camera's capture clock doesn't, so
    /// it is left out; the rest carry the feeder thread's scheduling jitter, so the bound is on
    /// the mean and the 90th percentile.
    #[test]
    fn pauses_split_the_camera_into_unstretched_synced_segments() {
        let dir =
            std::env::temp_dir().join(format!("reaper-camrec-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let final_path = dir.join("take.cam.mp4");
        let anchor = realtime_us();
        let mut rec =
            CameraRecorder::start(CameraInput::Clock, final_path.clone()).expect("camera starts");
        let active = [2300u64, 1700, 2100];
        let gaps = [900u64, 1300];
        let mut screen_ms = 0;
        let mut paused_total = 0;
        let mut paused_before = vec![0u64];
        for (i, ms) in active.iter().enumerate() {
            std::thread::sleep(Duration::from_millis(*ms));
            screen_ms += ms;
            if let Some(gap) = gaps.get(i) {
                let at = realtime_us();
                rec.pause(screen_ms);
                std::thread::sleep(Duration::from_millis(*gap));
                let real_gap = (realtime_us() - at) / 1000;
                paused_total += real_gap;
                paused_before.push(paused_total);
                rec.resume(paused_total, real_gap);
            }
        }
        let take = rec.finish(anchor).expect("camera saved");
        assert!(take.pending_parts.is_empty());
        let names = |dir: &Path| {
            let mut n: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .flatten()
                .map(|e| e.file_name())
                .collect();
            n.sort();
            n
        };
        assert_eq!(
            names(&dir).len(),
            6,
            "parts and logs stay until the project is saved"
        );
        for f in &take.leftovers {
            fs::remove_file(f).unwrap();
        }
        let (path, sync) = (take.path, take.sync);
        assert_eq!(path, final_path);
        assert_eq!(sync.segments.len(), 3);
        let pause_points: Vec<f64> = sync.pauses.iter().map(|p| p.screen_ms).collect();
        assert_eq!(pause_points, [2300.0, 4000.0]);
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from("take.cam.mp4")]);
        let total = probe_duration_ms(&path).unwrap();
        let tail = sync.segments.last().unwrap();
        assert!(
            total + 1.0 >= tail.camera_ms + tail.duration_ms,
            "joined file is {total} ms"
        );

        let clocks = read_clocks(&path);
        let pts = read_pts_ms(&path);
        assert_eq!(clocks.len(), pts.len());
        let frame_ms = 1000.0 / 30.0;
        let mut errors = Vec::new();
        for (&clock, &c) in clocks.iter().zip(&pts) {
            let Some((k, seg)) = sync
                .segments
                .iter()
                .enumerate()
                .find(|(_, s)| c >= s.camera_ms && c < s.camera_ms + s.duration_ms)
            else {
                continue;
            };
            let wall = anchor as f64 / 1000.0
                + seg.screen_ms
                + (c - seg.camera_ms)
                + paused_before[k] as f64;
            let expected = (wall.round() as u64) & 0xffff;
            let diff = (clock as i64 - expected as i64 + 0x8000).rem_euclid(0x10000) - 0x8000;
            if c > seg.camera_ms {
                errors.push(diff as f64);
            }
        }
        let mean = errors.iter().sum::<f64>() / errors.len().max(1) as f64;
        let mut sorted: Vec<f64> = errors.iter().map(|e| e.abs()).collect();
        sorted.sort_by(f64::total_cmp);
        let p90 = sorted[sorted.len() * 9 / 10];
        let worst = sorted.last().copied().unwrap_or_default();
        eprintln!(
            "camera recorder: {} frames, mean sync error {mean:.1} ms, p90 {p90:.1} ms, worst {worst:.1} ms",
            errors.len()
        );
        assert!(
            errors.len() > 150,
            "only {} frames were checked",
            errors.len()
        );
        assert!(mean.abs() <= frame_ms / 2.0, "mean sync error {mean:.1} ms");
        assert!(p90 <= frame_ms, "90th percentile sync error {p90:.1} ms");
        let _ = fs::remove_dir_all(dir);
    }
}
