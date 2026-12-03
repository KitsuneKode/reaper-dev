mod encode;

use anyhow::{bail, ensure, Context, Result};
use encode::{VideoEncoder, EXPORT_AUDIO_BITRATE_BPS};
use reaper_core::export::{video_bitrate_budget, ExportProgress};
use reaper_core::project::{
    resolve_canvas_dims, MonitorSwitch, MonitorTrack, ReaperProject, VideoProject,
};
use reaper_render::{
    active_caption, active_keystroke, browser_bar_height, parse_hex_rgb, per_output_frame,
    BackdropKind, FrameRenderParams, GpuCompositor, GpuMaskSpec, OutputBitDepth, RgbaFrame,
    WebcamFrame, BROWSER_BAR_RATIO,
};
use reaper_scene::{
    cursor_shape_id, evaluate_frame, evaluate_transition, CameraPath, CursorTrack,
    EditDecisionList, SceneCursorSample, SceneZoom,
};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempFile {
    path: PathBuf,
    directory: PathBuf,
}

impl TempFile {
    fn unique(stem: &str, ext: &str) -> Result<Self> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let directory =
            std::env::temp_dir().join(format!("{stem}-{}-{nanos}-{seq}", std::process::id(),));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .context("creating private render scratch directory")?;
        let path = directory.join(format!("{stem}.{ext}"));
        Ok(Self { path, directory })
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(&self.directory);
    }
}

/// The studio mix already follows the EDL and speed; pad or trim it to exactly
/// the video's length so neither stream ends early and the encoder reads every frame.
fn audio_filter(duration_s: f64) -> String {
    format!("apad=whole_dur={duration_s:.6},atrim=end={duration_s:.6}")
}

/// Output frame size: the recording, scaled down (even sides) to `max_height` when taller.
fn frame_size(width: u32, height: u32, max_height: Option<u32>) -> (u32, u32) {
    let mut w = width.max(320);
    let mut h = height.max(180);
    if let Some(max_h) = max_height.filter(|&m| m >= 240 && h > m) {
        let ratio = f64::from(max_h) / f64::from(h);
        w = ((f64::from(w) * ratio).round() as u32 / 2) * 2;
        h = (max_h / 2) * 2;
    }
    ((w & !1).max(2), (h & !1).max(2))
}

fn output_geometry(
    (source_w, source_h): (u32, u32),
    aspect: &str,
    fit: &str,
    pad: u32,
    browser_bar: bool,
) -> ((u32, u32), [f32; 2]) {
    if !matches!(
        aspect.trim(),
        "16:9" | "21:9" | "4:3" | "1:1" | "4:5" | "9:16"
    ) {
        let bar = if browser_bar {
            browser_bar_height(source_w as f32) as u32
        } else {
            0
        };
        let height = source_h.saturating_add(bar).saturating_add(bar % 2);
        return (
            resolve_canvas_dims(source_w, height, Some(aspect), pad),
            [source_w as f32, source_h as f32],
        );
    }
    let (width, height) = resolve_canvas_dims(source_w, source_h, Some(aspect), pad);
    let available_w = (width.saturating_sub(pad * 2)).max(2) as f32;
    let available_h = (height.saturating_sub(pad * 2)).max(2) as f32;
    let even_px = |n: f32| ((n / 2.0).floor() * 2.0).max(2.0);
    if fit.eq_ignore_ascii_case("fill") {
        let bar = if browser_bar {
            browser_bar_height(available_w)
        } else {
            0.0
        };
        return (
            (width, height),
            [even_px(available_w), even_px((available_h - bar).max(2.0))],
        );
    }
    let bar = if browser_bar {
        source_w as f32 * BROWSER_BAR_RATIO
    } else {
        0.0
    };
    let scale = (available_w / source_w as f32).min(available_h / (source_h as f32 + bar));
    let even = |n: f32| ((n * scale / 2.0).floor() * 2.0).max(2.0);
    (
        (width, height),
        [even(source_w as f32), even(source_h as f32)],
    )
}

#[cfg(test)]
/// Output frames for `kept_ms` of source at `source_fps` (rounded once, so cuts never drift).
fn frames_for(kept_ms: u64, source_fps: f64) -> u64 {
    (kept_ms as f64 * source_fps / 1000.0).ceil() as u64
}

#[derive(Default)]
struct DecodedFrame {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl DecodedFrame {
    fn image(&self) -> RgbaFrame<'_> {
        RgbaFrame {
            width: self.width,
            height: self.height,
            pixels: &self.pixels,
        }
    }
}

#[derive(Debug, PartialEq)]
struct DecoderTiming {
    seek_ms: f64,
    first_frame_delay_ms: f64,
}

impl DecoderTiming {
    fn new(source_ms: f64, first_frame_offset_ms: Option<i64>) -> Self {
        let track_ms = source_ms - first_frame_offset_ms.unwrap_or_default() as f64;
        Self {
            seek_ms: track_ms.max(0.0),
            first_frame_delay_ms: (-track_ms).max(0.0),
        }
    }
}

struct SegmentDecoder {
    process: Child,
    output: BufReader<ChildStdout>,
    ten_bit: bool,
    scratch_16bit: Vec<u8>,
}

impl SegmentDecoder {
    fn open(
        path: &Path,
        timing: DecoderTiming,
        source_fps: f64,
        frames: u64,
        size: Option<(u32, u32)>,
        ten_bit: bool,
    ) -> Result<Self> {
        // Let the fps filter see the preceding keyframe so a low-rate webcam still
        // shows the frame held at the cut. Both streams sample the same source clock.
        let mut filter = String::new();
        if timing.first_frame_delay_ms > 0.0 {
            // A positive first PTS makes fps hold the first image from time zero.
            let delay_s = timing.first_frame_delay_ms / 1000.0;
            filter.push_str(&format!("setpts=PTS-STARTPTS+{delay_s:.9}/TB,"));
        }
        filter.push_str(&format!(
            "tpad=stop_mode=clone:stop=-1,fps={source_fps:.9}:start_time=0:round=up"
        ));
        if let Some((w, h)) = size {
            filter.push_str(&format!(
                ",scale={w}:{h}:force_original_aspect_ratio=decrease:flags=lanczos,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:black"
            ));
        }
        let mut cmd = if Path::new("/usr/bin/setpriv").is_file() {
            let mut c = Command::new("/usr/bin/setpriv");
            c.args(["--pdeathsig=TERM", "--", "ffmpeg"]);
            c
        } else {
            Command::new("ffmpeg")
        };
        let pix_fmt = if ten_bit { "rgba64be" } else { "rgba" };
        let mut process = cmd
            .args([
                "-loglevel",
                "error",
                "-ss",
                &format!("{:.9}", timing.seek_ms / 1000.0),
                "-noaccurate_seek",
                "-threads:v",
                "0",
                "-i",
            ])
            .arg(path)
            .args([
                "-map",
                "0:v:0",
                "-vf",
                &filter,
                "-frames:v",
                &frames.to_string(),
                "-c:v",
                "pam",
                "-threads:v",
                "0",
                "-pix_fmt",
                pix_fmt,
                "-f",
                "image2pipe",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("starting video decoder for {}", path.display()))?;
        let stdout = process.stdout.take().context("missing decoder output")?;
        let _ = rustix::pipe::fcntl_setpipe_size(&stdout, 1024 * 1024);
        let output = BufReader::with_capacity(4 * 1024 * 1024, stdout);
        Ok(Self {
            process,
            output,
            ten_bit,
            scratch_16bit: Vec::new(),
        })
    }

    fn read_frame(&mut self, frame: &mut DecodedFrame) -> Result<bool> {
        // PAM carries native (including autorotated) dimensions with each RGBA image.
        let mut line = String::new();
        if self.output.read_line(&mut line)? == 0 {
            ensure!(
                self.process.wait()?.success(),
                "ffmpeg video decoder failed"
            );
            return Ok(false);
        }
        ensure!(line.trim_end() == "P7", "invalid decoder image header");
        let (mut width, mut height, mut depth, mut maxval) = (0u32, 0u32, 0u32, 255u32);
        loop {
            line.clear();
            ensure!(
                self.output.read_line(&mut line)? > 0,
                "incomplete decoder image header"
            );
            let field = line.trim_end();
            if field == "ENDHDR" {
                break;
            }
            if let Some((name, value)) = field.split_once(' ') {
                match name {
                    "WIDTH" => width = value.parse()?,
                    "HEIGHT" => height = value.parse()?,
                    "DEPTH" => depth = value.parse()?,
                    "MAXVAL" => maxval = value.parse()?,
                    _ => (),
                }
            }
        }
        ensure!(
            depth == 4 && width > 0 && height > 0,
            "invalid RGBA frame dimensions"
        );
        let pixel_count = usize::try_from(u64::from(width) * u64::from(height))?;
        let bytes = pixel_count
            .checked_mul(4)
            .context("oversized decoder frame")?;
        if self.ten_bit && maxval > 255 {
            let raw_bytes = pixel_count
                .checked_mul(8)
                .context("oversized 16-bit decoder frame")?;
            self.scratch_16bit.resize(raw_bytes, 0);
            self.output
                .read_exact(&mut self.scratch_16bit)
                .context("incomplete decoded RGBA64 frame")?;
            frame.pixels.resize(bytes, 0);
            for (src, dst) in self
                .scratch_16bit
                .as_chunks::<8>()
                .0
                .iter()
                .zip(frame.pixels.as_chunks_mut::<4>().0.iter_mut())
            {
                let r10 = u32::from(u16::from_be_bytes([src[0], src[1]]) >> 6);
                let g10 = u32::from(u16::from_be_bytes([src[2], src[3]]) >> 6);
                let b10 = u32::from(u16::from_be_bytes([src[4], src[5]]) >> 6);
                let a2 = u32::from(u16::from_be_bytes([src[6], src[7]]) >> 14);
                let packed = r10 | (g10 << 10) | (b10 << 20) | (a2 << 30);
                dst.copy_from_slice(&packed.to_le_bytes());
            }
        } else {
            frame.pixels.resize(bytes, 0);
            self.output
                .read_exact(&mut frame.pixels)
                .context("incomplete decoded RGBA frame")?;
        }
        frame.width = width;
        frame.height = height;
        Ok(true)
    }
}

impl Drop for SegmentDecoder {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum MonitorFrameState {
    Single(usize),
    Transition {
        from_idx: usize,
        to_idx: usize,
        progress: f32,
        dx: f32,
        dy: f32,
    },
}

fn evaluate_monitor_state(
    tracks: &[MonitorTrack],
    switches: &[MonitorSwitch],
    transition_ms: u64,
    source_t_ms: f64,
) -> MonitorFrameState {
    if tracks.is_empty() {
        return MonitorFrameState::Single(0);
    }
    let find_idx = |name: &str| tracks.iter().position(|t| t.name == name);
    let dur = (transition_ms.max(1)) as f64;
    let mut active_idx = switches
        .first()
        .and_then(|sw| find_idx(&sw.from_monitor))
        .unwrap_or(0);
    for sw in switches {
        let sw_t = sw.t_ms as f64;
        if source_t_ms < sw_t {
            break;
        }
        let from_idx = find_idx(&sw.from_monitor).unwrap_or(active_idx);
        let to_idx = find_idx(&sw.to_monitor).unwrap_or(active_idx);
        if source_t_ms < sw_t + dur && from_idx != to_idx {
            let linear = ((source_t_ms - sw_t) / dur).clamp(0.0, 1.0);
            let eased = (1.0 - (1.0 - linear).powi(3)) as f32;
            let from_t = &tracks[from_idx];
            let to_t = &tracks[to_idx];
            let from_w = from_t.logical_width.unwrap_or(from_t.width) as f32;
            let from_h = from_t.logical_height.unwrap_or(from_t.height) as f32;
            let to_w = to_t.logical_width.unwrap_or(to_t.width) as f32;
            let to_h = to_t.logical_height.unwrap_or(to_t.height) as f32;
            let vx = (to_t.x as f32 + to_w * 0.5) - (from_t.x as f32 + from_w * 0.5);
            let vy = (to_t.y as f32 + to_h * 0.5) - (from_t.y as f32 + from_h * 0.5);
            let mag = (vx * vx + vy * vy).sqrt();
            let (dx, dy) = if mag > 1.0 {
                (vx / mag, vy / mag)
            } else {
                (1.0, 0.0)
            };
            return MonitorFrameState::Transition {
                from_idx,
                to_idx,
                progress: eased,
                dx,
                dy,
            };
        }
        active_idx = to_idx;
    }
    MonitorFrameState::Single(active_idx)
}

#[allow(clippy::too_many_arguments)]
fn blend_slide_crossfade(
    from_px: &[u8],
    to_px: &[u8],
    width: u32,
    height: u32,
    progress: f32,
    dx: f32,
    dy: f32,
    out: &mut Vec<u8>,
) {
    let w = width as usize;
    let h = height as usize;
    let len = w.saturating_mul(h).saturating_mul(4);
    if from_px.len() < len || to_px.len() < len {
        return;
    }
    out.resize(len, 0);
    let p = progress.clamp(0.0, 1.0);
    let shift_x_from = (-dx * p * (w as f32) * 0.14).round() as i32;
    let shift_y_from = (-dy * p * (h as f32) * 0.14).round() as i32;
    let shift_x_to = (dx * (1.0 - p) * (w as f32) * 0.14).round() as i32;
    let shift_y_to = (dy * (1.0 - p) * (h as f32) * 0.14).round() as i32;
    let w_i = w as i32;
    let h_i = h as i32;
    let inv = 1.0 - p;

    for y in 0..h_i {
        let fy = (y - shift_y_from).clamp(0, h_i - 1) as usize;
        let ty = (y - shift_y_to).clamp(0, h_i - 1) as usize;
        let row_out = (y as usize) * w * 4;
        let row_from = fy * w * 4;
        let row_to = ty * w * 4;
        for x in 0..w_i {
            let fx = (x - shift_x_from).clamp(0, w_i - 1) as usize;
            let tx = (x - shift_x_to).clamp(0, w_i - 1) as usize;
            let oi = row_out + (x as usize) * 4;
            let fi = row_from + fx * 4;
            let ti = row_to + tx * 4;
            out[oi] = (f32::from(from_px[fi]) * inv + f32::from(to_px[ti]) * p).round() as u8;
            out[oi + 1] =
                (f32::from(from_px[fi + 1]) * inv + f32::from(to_px[ti + 1]) * p).round() as u8;
            out[oi + 2] =
                (f32::from(from_px[fi + 2]) * inv + f32::from(to_px[ti + 2]) * p).round() as u8;
            out[oi + 3] = 255;
        }
    }
}

fn emit_progress(frame: u64, total_frames: u64, started: Instant, stage: &str, out_path: &Path) {
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let percent = if total_frames > 0 {
        ((frame as f64 / total_frames as f64) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let eta_ms = if frame > 0 && frame < total_frames && elapsed_ms > 0 {
        let remaining = total_frames.saturating_sub(frame) as f64;
        Some(((elapsed_ms as f64 / frame as f64) * remaining).round() as u64)
    } else if frame >= total_frames && total_frames > 0 {
        Some(0)
    } else {
        None
    };
    let bytes = fs::metadata(out_path).map_or(0, |m| m.len());
    let progress = ExportProgress {
        frame,
        total_frames,
        percent,
        elapsed_ms,
        eta_ms,
        stage: stage.to_string(),
        bytes,
    };
    if let Ok(line) = serde_json::to_string(&progress) {
        eprintln!("REAPER_PROGRESS {line}");
    }
}

fn load_backdrop_rgba(
    path: &Path,
    out_w: u32,
    out_h: u32,
    blur_strength: f32,
) -> Option<DecodedFrame> {
    if !path.is_file() {
        return None;
    }
    let mut scale_filter = format!(
        "scale={out_w}:{out_h}:force_original_aspect_ratio=increase:flags=lanczos,crop={out_w}:{out_h}"
    );
    if blur_strength > 0.01 {
        let sigma = (blur_strength.clamp(0.0, 1.0) * 18.0).max(0.5);
        scale_filter.push_str(&format!(",gblur=sigma={sigma:.2}"));
    }
    let mut cmd = if Path::new("/usr/bin/setpriv").is_file() {
        let mut c = Command::new("/usr/bin/setpriv");
        c.args(["--pdeathsig=TERM", "--", "ffmpeg"]);
        c
    } else {
        Command::new("ffmpeg")
    };
    let out = cmd
        .args(["-loglevel", "error", "-i"])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &scale_filter,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let expected = out_w as usize * out_h as usize * 4;
    if !out.status.success() || out.stdout.len() < expected {
        return None;
    }
    Some(DecodedFrame {
        width: out_w,
        height: out_h,
        pixels: out.stdout[..expected].to_vec(),
    })
}

fn render_video_gpu(
    proj: &VideoProject,
    out_path: &Path,
    preset: &str,
    fps: u32,
    max_height: Option<u32>,
    max_size_mb: Option<f64>,
) -> Result<()> {
    let started = Instant::now();
    let fps = fps.clamp(24, 120);
    let pad = (proj.frame.padding.round().clamp(0.0, 180.0) as u32) & !1;
    let (src_w, src_h) = frame_size(proj.width, proj.height, max_height);
    let cover_fill = proj.frame.fit.eq_ignore_ascii_case("fill")
        && matches!(
            proj.frame.aspect.trim(),
            "16:9" | "21:9" | "4:3" | "1:1" | "4:5" | "9:16"
        );
    let ((out_w, out_h), content_size) = output_geometry(
        (src_w, src_h),
        &proj.frame.aspect,
        &proj.frame.fit,
        pad,
        proj.frame.browser_bar,
    );

    let edl = EditDecisionList::build_with_ramps(
        proj.trim.start_ms,
        proj.trim.end_ms,
        &proj.trim.cuts,
        proj.trim.speed,
        &proj.trim.speed_ramps,
    );
    let timed_segments = edl.effective_timed_segments();
    if timed_segments.is_empty() || edl.output_duration_ms == 0 {
        bail!("empty timeline: all segments were cut");
    }

    let zooms: Vec<SceneZoom> = proj
        .zooms
        .iter()
        .map(|z| SceneZoom {
            id: z.id.clone(),
            start_ms: z.start_ms,
            end_ms: z.end_ms,
            target_x: z.target_x,
            target_y: z.target_y,
            scale: z.scale,
            easing: format!("{:?}", z.easing).to_lowercase(),
            follow_cursor: z.follow_cursor,
            instant: z.instant,
        })
        .collect();
    let camera_path = CameraPath::new(&zooms);

    let stored_telemetry = match (proj.telemetry.as_ref(), proj.telemetry_path.as_deref()) {
        (None, Some(path)) => {
            let data =
                fs::read(path).with_context(|| format!("reading cursor telemetry {path}"))?;
            Some(serde_json::from_slice(&data).context("parsing cursor telemetry")?)
        }
        _ => None,
    };
    let telemetry = proj.telemetry.as_ref().or(stored_telemetry.as_ref());
    let samples: Vec<SceneCursorSample> = telemetry
        .map(|t| {
            t.samples
                .iter()
                .map(|s| SceneCursorSample {
                    t_ms: s.t_ms,
                    x: s.x,
                    y: s.y,
                    clicked: s.clicked && s.button.as_deref() != Some("dwell"),
                    shape: s.shape.clone(),
                    monitor: s.monitor.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    let cursor = CursorTrack::new(samples);

    let total_out_ms: f64 = timed_segments
        .iter()
        .map(|&(a, b, s)| (b.saturating_sub(a)) as f64 / s)
        .sum();
    let total_frames = (total_out_ms * f64::from(fps) / 1000.0).ceil().max(1.0) as u64;
    let duration_s = total_frames as f64 / f64::from(fps);

    emit_progress(0, total_frames, started, "audio", out_path);

    let source = Path::new(&proj.video_path);
    let audio = if preset != "gif"
        && reaper_audio::has_unmuted_source_audio(source, &proj.audio_mix, &proj.audio_tracks)?
    {
        let temp = TempFile::unique("reaper-render-audio", "opus")?;
        reaper_audio::render_studio_mix_with_tracks(
            source,
            &edl,
            &proj.audio_mix,
            &proj.audio_tracks,
            &temp.path,
        )
        .context("rendering Studio audio mix")?;
        Some(temp)
    } else {
        None
    };

    let audio_length_filter = audio_filter(duration_s);
    let audio_bps = if audio.is_some() {
        EXPORT_AUDIO_BITRATE_BPS
    } else {
        0
    };
    let bitrate = max_size_mb
        .filter(|_| preset != "gif")
        .map(|limit| video_bitrate_budget(limit, duration_s, audio_bps))
        .transpose()
        .map_err(anyhow::Error::msg)?;
    let selected_encoder =
        VideoEncoder::select_depth_for_preset(preset, (out_w, out_h), fps, bitrate)?;
    let requested_depth = if selected_encoder.is_ten_bit() {
        OutputBitDepth::Ten
    } else {
        OutputBitDepth::Eight
    };
    let mut comp = GpuCompositor::new_with_depth(out_w, out_h, requested_depth)?;
    let use_10bit = comp.output_bit_depth() == OutputBitDepth::Ten;
    eprintln!(
        "reaper-render: compositing {}x{}@{}fps ({}) on {}",
        out_w,
        out_h,
        fps,
        if use_10bit {
            "Rgb10a2Unorm"
        } else {
            "Rgba8Unorm"
        },
        comp.adapter_name()
    );

    let mut encoder = VideoEncoder::open_selected(
        &selected_encoder,
        (out_w, out_h),
        fps,
        out_path,
        audio
            .as_ref()
            .map(|file| (file.path.as_path(), audio_length_filter.as_str())),
        bitrate,
        use_10bit,
    )?;
    let _ = encoder.is_high_bit_depth();

    // Load custom image/wallpaper backdrop once onto the GPU (pre-blurred once if configured).
    let backdrop_kind = BackdropKind::parse(&proj.backdrop.kind);
    let mut backdrop_preblurred = false;
    if backdrop_kind == BackdropKind::Image {
        if let Some(bg_path) = proj.backdrop.image_path.as_deref() {
            if let Some(bg_frame) = load_backdrop_rgba(
                Path::new(bg_path),
                out_w,
                out_h,
                proj.backdrop.image_blur as f32,
            ) {
                comp.set_backdrop_image(bg_frame.image())?;
                backdrop_preblurred = true;
            }
        }
    }

    // Decode source frames cleanly per kept EDL timed segment
    let color_a = parse_hex_rgb(&proj.backdrop.color_a);
    let color_b = parse_hex_rgb(&proj.backdrop.color_b);
    let color_c = parse_hex_rgb(&proj.backdrop.color_c);
    let webcam_path = proj
        .webcam_path
        .as_deref()
        .map(Path::new)
        .filter(|path| proj.webcam.enabled && path.is_file());
    let keys = telemetry
        .filter(|_| proj.show_keystrokes)
        .map(|t| t.keystrokes.as_slice())
        .unwrap_or_default();
    let captions = if proj.show_captions {
        proj.captions.as_slice()
    } else {
        &[]
    };
    let cursor_style_override = match proj.cursor_style.as_str() {
        "default" | "" => None,
        other => Some(cursor_shape_id(other)),
    };
    let multi_monitor = proj.monitor_tracks.len() > 1
        && !proj.monitor_switches.is_empty()
        && proj
            .monitor_tracks
            .iter()
            .all(|t| Path::new(&t.video_path).is_file());
    let mut screen = DecodedFrame::default();
    let mut monitor_frames: Vec<DecodedFrame> = if multi_monitor {
        proj.monitor_tracks
            .iter()
            .map(|_| DecodedFrame::default())
            .collect()
    } else {
        Vec::new()
    };
    let mut blended_screen = Vec::<u8>::new();
    let mut camera = DecodedFrame::default();
    let mut cum_out_ms = 0.0f64;
    let mut out_frame_idx = 0u64;
    let mut last_progress = Instant::now();
    emit_progress(0, total_frames, started, "rendering", out_path);

    for &(start, end, seg_speed) in &timed_segments {
        let seg_out_start_ms = cum_out_ms;
        cum_out_ms += (end.saturating_sub(start)) as f64 / seg_speed;
        let end_frame = ((cum_out_ms * f64::from(fps) / 1000.0).ceil() as u64).min(total_frames);
        let count = end_frame.saturating_sub(out_frame_idx);
        if count == 0 {
            continue;
        }
        let source_fps = f64::from(fps) / seg_speed;
        let local_out_ms =
            |index: u64| (index as f64 * 1000.0 / f64::from(fps) - seg_out_start_ms).max(0.0);
        let first_ms = start as f64 + local_out_ms(out_frame_idx) * seg_speed;
        let decode_10bit = use_10bit && !multi_monitor;
        let mut video = if multi_monitor {
            None
        } else {
            Some(SegmentDecoder::open(
                Path::new(&proj.video_path),
                DecoderTiming::new(first_ms, None),
                source_fps,
                count,
                Some((src_w, src_h)),
                decode_10bit,
            )?)
        };
        let mut monitor_decoders: Vec<SegmentDecoder> = if multi_monitor {
            let mut decs = Vec::with_capacity(proj.monitor_tracks.len());
            for track in &proj.monitor_tracks {
                decs.push(SegmentDecoder::open(
                    Path::new(&track.video_path),
                    DecoderTiming::new(first_ms, track.first_frame_offset_ms),
                    source_fps,
                    count,
                    Some((src_w, src_h)),
                    false,
                )?);
            }
            decs
        } else {
            Vec::new()
        };
        let mut webcam = webcam_path
            .map(|path| {
                SegmentDecoder::open(
                    path,
                    DecoderTiming::new(first_ms, proj.webcam_offset_ms),
                    source_fps,
                    count,
                    None,
                    false,
                )
            })
            .transpose()?;
        // At an exact cut the frame belongs to the incoming half-open segment.
        let segment = EditDecisionList {
            segments_ms: vec![(start, end)],
            timed_segments: vec![(start, end, seg_speed)],
            speed: seg_speed,
            output_duration_ms: edl.output_duration_ms,
        };
        while out_frame_idx < end_frame {
            if let Some(decoder) = &mut video {
                ensure!(
                    decoder.read_frame(&mut screen)?,
                    "source has no video frame at {first_ms} ms"
                );
            } else {
                for (dec, buf) in monitor_decoders.iter_mut().zip(monitor_frames.iter_mut()) {
                    ensure!(
                        dec.read_frame(buf)?,
                        "monitor track has no video frame at {first_ms} ms"
                    );
                }
            }
            if let Some(decoder) = &mut webcam {
                if !decoder.read_frame(&mut camera)? {
                    webcam = None;
                }
            }
            let ev = evaluate_frame(
                &segment,
                &camera_path,
                &cursor,
                proj.smooth_cursor,
                local_out_ms(out_frame_idx),
            );
            let tr_fx = evaluate_transition(&edl, ev.source_t_ms, &proj.transition);
            let (focus_x, focus_y, focus_vx, focus_vy) =
                if cover_fill && ev.scale <= 1.001 && !cursor.is_empty() {
                    (ev.cursor_x, ev.cursor_y, ev.cursor_vel_x, ev.cursor_vel_y)
                } else {
                    (ev.center_x, ev.center_y, ev.vel_x, ev.vel_y)
                };
            let active_masks: Vec<GpuMaskSpec> = proj
                .masks
                .iter()
                .filter(|m| {
                    ev.source_t_ms >= m.start_ms as f64 && ev.source_t_ms <= m.end_ms as f64
                })
                .take(8)
                .map(|m| GpuMaskSpec {
                    x: m.x as f32,
                    y: m.y as f32,
                    w: m.w as f32,
                    h: m.h as f32,
                    kind: if m.kind == "highlight" { 1 } else { 0 },
                    style: match m.style.as_str() {
                        "pixelate" => 1,
                        "solid" => 2,
                        _ => 0,
                    },
                    opacity: m.opacity as f32,
                })
                .collect();
            let params = FrameRenderParams {
                padding: pad as f32,
                content_size: Some(content_size),
                cover_fill,
                browser_bar: proj.frame.browser_bar,
                radius: proj.frame.radius as f32,
                shadow: proj.frame.shadow as f32,
                frame_tilt: proj.frame.tilt as f32,
                backdrop_kind,
                backdrop_image: None,
                backdrop_blur: if backdrop_preblurred {
                    0.0
                } else {
                    proj.backdrop.image_blur as f32
                },
                halftone: proj.backdrop.halftone,
                grad_angle_deg: proj.backdrop.angle as f32,
                color_a,
                color_b,
                color_c,
                scale: (ev.scale * tr_fx.zoom_boost) as f32,
                center_x: focus_x as f32,
                center_y: focus_y as f32,
                vel_x_uv: per_output_frame(focus_vx, seg_speed, fps),
                vel_y_uv: per_output_frame(focus_vy, seg_speed, fps),
                vel_scale: per_output_frame(ev.vel_scale, seg_speed, fps),
                cursor_x: ev.cursor_x as f32,
                cursor_y: ev.cursor_y as f32,
                cursor_vel_x_uv: per_output_frame(ev.cursor_vel_x, seg_speed, fps),
                cursor_vel_y_uv: per_output_frame(ev.cursor_vel_y, seg_speed, fps),
                cursor_shape: cursor_style_override.unwrap_or(ev.cursor_shape),
                cursor_scale: proj.cursor_scale as f32,
                cursor_click_scale: ev.cursor_click_scale as f32,
                cursor_opacity: ev.cursor_opacity as f32,
                draw_cursor: !proj.cursor_baked_in && !cursor.is_empty(),
                ripple_progress: ev
                    .ripple_progress
                    .filter(|_| proj.click_ripples)
                    .map(|r| r as f32),
                frame_index: out_frame_idx as u32,
                scene_alpha: tr_fx.scene_alpha as f32,
                dip_black: tr_fx.dip_black as f32,
                source_t_ms: ev.source_t_ms,
                webcam: (camera.width > 0).then(|| WebcamFrame {
                    image: camera.image(),
                    config: &proj.webcam,
                }),
                hud: active_keystroke(keys, ev.source_t_ms),
                caption: active_caption(captions, ev.source_t_ms),
                caption_style: Some(&proj.caption_style),
                masks: &active_masks,
            };
            let (frame_pixels, frame_w, frame_h): (&[u8], u32, u32) = if multi_monitor {
                match evaluate_monitor_state(
                    &proj.monitor_tracks,
                    &proj.monitor_switches,
                    proj.monitor_transition_ms,
                    ev.source_t_ms,
                ) {
                    MonitorFrameState::Single(idx) => {
                        let f = &monitor_frames[idx.min(monitor_frames.len() - 1)];
                        (&f.pixels, f.width, f.height)
                    }
                    MonitorFrameState::Transition {
                        from_idx,
                        to_idx,
                        progress,
                        dx,
                        dy,
                    } => {
                        let fa = &monitor_frames[from_idx.min(monitor_frames.len() - 1)];
                        let fb = &monitor_frames[to_idx.min(monitor_frames.len() - 1)];
                        blend_slide_crossfade(
                            &fa.pixels,
                            &fb.pixels,
                            fa.width,
                            fa.height,
                            progress,
                            dx,
                            dy,
                            &mut blended_screen,
                        );
                        (&blended_screen, fa.width, fa.height)
                    }
                }
            } else {
                (&screen.pixels, screen.width, screen.height)
            };
            if decode_10bit {
                comp.submit_frame_rgb10a2(frame_pixels, frame_w, frame_h, &params)?;
            } else {
                comp.submit_frame_rgba(frame_pixels, frame_w, frame_h, &params)?;
            }
            if out_frame_idx > 0 {
                let index = out_frame_idx - 1;
                let sent = comp.read_frame_rgba(encoder.input()?).with_context(|| {
                    format!("sending frame {index} of {total_frames} to the encoder")
                })?;
                ensure!(sent, "missing composited frame {index} of {total_frames}");
            }
            out_frame_idx += 1;
            if last_progress.elapsed().as_millis() >= 140 || out_frame_idx == total_frames {
                emit_progress(out_frame_idx, total_frames, started, "rendering", out_path);
                last_progress = Instant::now();
            }
        }
    }
    ensure!(
        out_frame_idx == total_frames,
        "rendered {out_frame_idx} frames, expected {total_frames}"
    );

    ensure!(
        comp.read_frame_rgba(encoder.input()?)?,
        "missing final composited frame"
    );
    emit_progress(
        total_frames,
        total_frames,
        started,
        if preset == "gif" { "gif" } else { "finalizing" },
        out_path,
    );
    encoder.finish(out_path)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("Usage: reaper-render <project.json> <output.mp4|output.gif> [preset] [fps] [max_height] [max_size_mb]");
        std::process::exit(2);
    }
    let proj_path = PathBuf::from(&args[1]);
    let out_path = PathBuf::from(&args[2]);
    let preset = args.get(3).map(String::as_str).unwrap_or("share");
    let fps: u32 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(60);
    let max_height: Option<u32> = args.get(5).and_then(|s| s.parse().ok()).filter(|&h| h > 0);

    let max_size_mb = args
        .get(6)
        .map(|value| value.parse::<f64>())
        .transpose()
        .context("invalid export size limit in MB")?;

    let raw = fs::read_to_string(&proj_path).context("failed to read project json")?;
    let proj: VideoProject = match serde_json::from_str::<ReaperProject>(&raw) {
        Ok(ReaperProject::Video(v)) => v,
        Ok(_) => bail!("project is not a video project"),
        Err(_) => serde_json::from_str::<VideoProject>(&raw)
            .context("failed to parse VideoProject json")?,
    };

    render_video_gpu(&proj, &out_path, preset, fps, max_height, max_size_mb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_is_held_to_the_video_length() {
        assert_eq!(
            audio_filter(10.0),
            "apad=whole_dur=10.000000,atrim=end=10.000000"
        );
    }

    #[test]
    fn frame_count_follows_speed() {
        let fps = 60.0;
        assert_eq!(frames_for(5_000, fps / 0.5), 600);
        assert_eq!(frames_for(5_000, fps / 1.0), 300);
        assert_eq!(frames_for(5_000, fps / 2.0), 150);
    }

    #[test]
    fn max_height_scales_to_even_sides() {
        assert_eq!(frame_size(2560, 1440, Some(720)), (1280, 720));
        assert_eq!(frame_size(1919, 1081, None), (1918, 1080));
        assert_eq!(frame_size(1280, 720, Some(1080)), (1280, 720));
        assert_eq!(frame_size(1280, 720, Some(100)), (1280, 720));
        assert_eq!(frame_size(1366, 768, Some(481)), (856, 480));
    }

    #[test]
    fn fixed_canvas_sizes_fit_the_padded_video_and_chrome() {
        for (aspect, size_1080, size_1440) in [
            ("16:9", (1920, 1080), (2560, 1440)),
            ("1:1", (1080, 1080), (1440, 1440)),
            ("4:5", (1080, 1350), (1440, 1800)),
            ("9:16", (1080, 1920), (1440, 2560)),
        ] {
            for (source, expected) in [((1920, 1080), size_1080), ((2560, 1440), size_1440)] {
                let (canvas, [w, h]) = output_geometry(source, aspect, "fit", 48, true);
                assert_eq!(canvas, expected, "{aspect} {source:?}");
                assert!(w <= canvas.0 as f32 - 96.0);
                assert!(h + browser_bar_height(w) <= canvas.1 as f32 - 96.0);
                assert!((w / h - source.0 as f32 / source.1 as f32).abs() < 0.01);
            }
            let (canvas_fill, [fw, fh]) = output_geometry((2560, 1440), aspect, "fill", 48, false);
            assert_eq!(canvas_fill, size_1440);
            assert_eq!(fw, (size_1440.0 - 96) as f32);
            assert_eq!(fh, (size_1440.1 - 96) as f32);
        }
    }

    #[test]
    fn source_canvas_adds_padding_and_rounds_browser_chrome_to_even_output() {
        let source = frame_size(1919, 1081, None);
        assert_eq!(
            output_geometry(source, "auto", "fit", 36, false),
            ((1990, 1152), [1918.0, 1080.0])
        );
        assert_eq!(
            output_geometry((1280, 720), "source", "fit", 36, true),
            ((1352, 826), [1280.0, 720.0])
        );
    }

    #[test]
    fn temp_files_are_unique_and_private_per_job() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let a = TempFile::unique("reaper-render-audio", "opus")?;
        let b = TempFile::unique("reaper-render-audio", "opus")?;
        assert_ne!(a.path, b.path);
        assert_eq!(
            fs::metadata(&a.directory)?.permissions().mode() & 0o777,
            0o700
        );
        assert!(a
            .path
            .to_string_lossy()
            .contains(&std::process::id().to_string()));
        Ok(())
    }

    #[test]
    fn monitor_decode_timing_aligns_late_early_and_legacy_tracks() {
        assert_eq!(
            DecoderTiming::new(600.0, Some(250)),
            DecoderTiming {
                seek_ms: 350.0,
                first_frame_delay_ms: 0.0,
            }
        );
        assert_eq!(
            DecoderTiming::new(100.0, Some(250)),
            DecoderTiming {
                seek_ms: 0.0,
                first_frame_delay_ms: 150.0,
            }
        );
        assert_eq!(DecoderTiming::new(100.0, Some(-25)).seek_ms, 125.0);
        assert_eq!(DecoderTiming::new(100.0, None).seek_ms, 100.0);
    }

    #[test]
    fn late_monitor_decoder_holds_its_first_frame_until_start() -> Result<()> {
        let fixture = TempFile::unique("reaper-late-monitor", "mkv")?;
        ensure!(
            Command::new("ffmpeg")
                .args([
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc=size=64x64:rate=10:duration=1",
                    "-c:v",
                    "ffv1",
                ])
                .arg(&fixture.path)
                .status()?
                .success(),
            "could not create monitor timing fixture"
        );

        let frames = |source_ms, offset, count| -> Result<Vec<Vec<u8>>> {
            let mut decoder = SegmentDecoder::open(
                &fixture.path,
                DecoderTiming::new(source_ms, offset),
                10.0,
                count,
                None,
                false,
            )?;
            let mut frame = DecodedFrame::default();
            (0..count)
                .map(|_| {
                    ensure!(decoder.read_frame(&mut frame)?, "missing fixture frame");
                    Ok(frame.pixels.clone())
                })
                .collect()
        };
        let native = frames(0.0, None, 5)?;
        assert_ne!(native[0], native[1]);
        let late = frames(0.0, Some(200), 5)?;
        assert_eq!(frames(400.0, Some(200), 3)?, native[2..]);
        assert_eq!(
            late,
            [
                native[0].clone(),
                native[0].clone(),
                native[0].clone(),
                native[1].clone(),
                native[2].clone()
            ]
        );
        Ok(())
    }

    #[test]
    fn monitor_transition_slides_along_physical_layout() {
        let tracks = vec![
            MonitorTrack {
                name: "eDP-1".into(),
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
                logical_width: Some(2560),
                logical_height: Some(1440),
                video_path: "/tmp/a.mp4".into(),
                proxy_path: None,
                first_frame_offset_ms: None,
            },
            MonitorTrack {
                name: "DP-3".into(),
                x: 2560,
                y: 0,
                width: 2560,
                height: 1440,
                logical_width: Some(2560),
                logical_height: Some(1440),
                video_path: "/tmp/b.mp4".into(),
                proxy_path: None,
                first_frame_offset_ms: None,
            },
        ];
        let switches = vec![MonitorSwitch {
            t_ms: 1000,
            from_monitor: "eDP-1".into(),
            to_monitor: "DP-3".into(),
        }];
        assert_eq!(
            evaluate_monitor_state(&tracks, &switches, 320, 500.0),
            MonitorFrameState::Single(0)
        );
        let state = evaluate_monitor_state(&tracks, &switches, 320, 1160.0);
        assert!(matches!(state, MonitorFrameState::Transition { .. }));
        if let MonitorFrameState::Transition {
            from_idx,
            to_idx,
            progress,
            dx,
            dy,
        } = state
        {
            assert_eq!(from_idx, 0);
            assert_eq!(to_idx, 1);
            assert!(progress > 0.5 && progress < 1.0);
            assert!((dx - 1.0).abs() < 1e-4);
            assert!(dy.abs() < 1e-4);
        }
        assert_eq!(
            evaluate_monitor_state(&tracks, &switches, 320, 1400.0),
            MonitorFrameState::Single(1)
        );

        let red = [200u8, 0, 0, 255].repeat(16);
        let blue = [0u8, 0, 200, 255].repeat(16);
        let mut out = Vec::new();
        blend_slide_crossfade(&red, &blue, 4, 4, 0.5, 1.0, 0.0, &mut out);
        assert_eq!(out.len(), 64);
        assert_eq!(out[0], 100);
        assert_eq!(out[2], 100);
        assert_eq!(out[3], 255);
    }
}
