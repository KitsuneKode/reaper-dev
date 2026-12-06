mod encode;

use anyhow::{bail, ensure, Context, Result};
use encode::{VideoEncoder, EXPORT_AUDIO_BITRATE_BPS};
use reaper_core::export::{video_bitrate_budget, ExportProgress};
use reaper_core::format::{self, LayoutInput};
use reaper_core::project::{MonitorSwitch, MonitorTrack, ReaperProject, VideoProject};
use reaper_core::render_plan::RenderPlan;
use reaper_render::{
    active_caption, active_keystroke, parse_hex_rgb, per_output_frame, BackdropKind,
    FrameRenderParams, GpuCompositor, OutputBitDepth, RgbaFrame, WebcamFrame,
};
use reaper_scene::{cursor_shape_id, CameraRun};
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

/// Reads the camera for each output frame along the shared [`camera_runs`], so a late
/// start, pauses, cuts and speed ramps land the camera where the preview and the ffmpeg
/// fallback put it.
struct CameraFeed<'a> {
    path: &'a Path,
    fps: u32,
    runs: Vec<CameraRun>,
    next_run: usize,
    run_end: u64,
    decoder: Option<SegmentDecoder>,
}

impl<'a> CameraFeed<'a> {
    fn new(path: &'a Path, plan: &RenderPlan) -> Self {
        Self {
            path,
            fps: plan.fps,
            runs: plan.camera_runs.clone(),
            next_run: 0,
            run_end: 0,
            decoder: None,
        }
    }

    fn frame(&mut self, index: u64, out: &mut DecodedFrame) -> Result<()> {
        if index >= self.run_end {
            while self
                .runs
                .get(self.next_run)
                .is_some_and(|r| r.end_frame <= index)
            {
                self.next_run += 1;
            }
            let Some(run) = self.runs.get(self.next_run).copied() else {
                self.decoder = None;
                self.run_end = u64::MAX;
                return Ok(());
            };
            self.next_run += 1;
            self.run_end = run.end_frame;
            let timing = DecoderTiming {
                seek_ms: run.camera_ms.max(0.0),
                first_frame_delay_ms: 0.0,
            };
            let rate = f64::from(self.fps) / run.speed;
            if run.live {
                self.decoder = Some(SegmentDecoder::open(
                    self.path,
                    timing,
                    rate,
                    run.frames(),
                    None,
                    false,
                )?);
            } else {
                self.decoder = None;
                let mut still = SegmentDecoder::open(self.path, timing, rate, 1, None, false)?;
                still.read_frame(out)?;
                return Ok(());
            }
        }
        if let Some(decoder) = &mut self.decoder {
            if !decoder.read_frame(out)? {
                self.decoder = None;
            }
        }
        Ok(())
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
    let mut active_idx = switches
        .first()
        .and_then(|sw| find_idx(&sw.from_monitor))
        .unwrap_or(0);
    for (index, sw) in switches.iter().enumerate() {
        let sw_t = sw.t_ms as f64;
        if source_t_ms < sw_t {
            break;
        }
        let from_idx = active_idx;
        let to_idx = find_idx(&sw.to_monitor).unwrap_or(active_idx);
        let duration = switches.get(index + 1).map_or(transition_ms, |next| {
            transition_ms.min(next.t_ms.saturating_sub(sw.t_ms))
        }) as f64;
        if source_t_ms < sw_t + duration && from_idx != to_idx {
            let linear = (source_t_ms - sw_t) / duration;
            let eased = reaper_scene::critically_damped_progress(
                linear,
                reaper_core::export::MONITOR_SPRING,
            ) as f32;
            let (dx, dy) =
                reaper_core::export::monitor_direction(&tracks[from_idx], &tracks[to_idx]);
            let (dx, dy) = (dx as f32, dy as f32);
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

/// Redactions are drawn into each decoded picture before it is blended, uploaded or sampled
/// (docs/ANNOTATIONS.md, layer 3a), so no zoom, shutter or crop can read a hidden pixel.
fn redact_decoded(
    proj: &VideoProject,
    redactions: &[reaper_core::redact::Redaction],
    source_ms: f64,
    multi_monitor: bool,
    ten_bit: bool,
    screen: &mut DecodedFrame,
    monitors: &mut [DecodedFrame],
) {
    use reaper_core::redact::{redact_frame, PixelLayout};
    if redactions.is_empty() {
        return;
    }
    let active = |monitor: Option<&str>| -> Vec<&reaper_core::redact::Redaction> {
        redactions
            .iter()
            .filter(|r| r.active_at(source_ms) && r.applies_to(monitor))
            .collect()
    };
    if multi_monitor {
        for (track, frame) in proj.monitor_tracks.iter().zip(monitors.iter_mut()) {
            let list = active(Some(&track.name));
            let (w, h) = (frame.width, frame.height);
            redact_frame(
                &mut frame.pixels,
                w,
                h,
                PixelLayout::Rgba8,
                track.width.max(1),
                track.height.max(1),
                &list,
            );
        }
    } else {
        let list = active(None);
        let layout = if ten_bit {
            PixelLayout::Rgb10a2
        } else {
            PixelLayout::Rgba8
        };
        let (w, h) = (screen.width, screen.height);
        redact_frame(
            &mut screen.pixels,
            w,
            h,
            layout,
            proj.width,
            proj.height,
            &list,
        );
    }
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
    let shift_x_from =
        (-dx * p * (w as f32) * reaper_core::export::MONITOR_SLIDE as f32).round() as i32;
    let shift_y_from =
        (-dy * p * (h as f32) * reaper_core::export::MONITOR_SLIDE as f32).round() as i32;
    let shift_x_to =
        (dx * (1.0 - p) * (w as f32) * reaper_core::export::MONITOR_SLIDE as f32).round() as i32;
    let shift_y_to =
        (dy * (1.0 - p) * (h as f32) * reaper_core::export::MONITOR_SLIDE as f32).round() as i32;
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

/// The studio mark at its exact output size, decoded by the same ffmpeg scaler the
/// fallback exporter uses so both paths put down identical pixels.
fn load_watermark_rgba(width: u32, height: u32) -> Result<DecodedFrame> {
    let png = TempFile::unique("reaper-render-mark", "png")?;
    fs::write(&png.path, format::WATERMARK_PNG).context("writing watermark")?;
    let out = Command::new("ffmpeg")
        .args(["-loglevel", "error", "-i"])
        .arg(&png.path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &format!("scale={width}:{height}:flags=lanczos"),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .output()
        .context("running ffmpeg for the watermark")?;
    let expected = width as usize * height as usize * 4;
    ensure!(
        out.status.success() && out.stdout.len() >= expected,
        "decoding the watermark failed"
    );
    Ok(DecodedFrame {
        width,
        height,
        pixels: out.stdout[..expected].to_vec(),
    })
}

#[derive(Debug, Clone, Copy, Default)]
struct RenderOptions {
    max_height: Option<u32>,
    max_size_mb: Option<f64>,
    canvas_height: Option<u32>,
    bitrate: Option<u32>,
}

fn render_video_gpu(
    proj: &VideoProject,
    out_path: &Path,
    preset: &str,
    fps: u32,
    opts: RenderOptions,
) -> Result<()> {
    let RenderOptions {
        max_height,
        max_size_mb,
        canvas_height,
        bitrate: bitrate_target,
    } = opts;
    let started = Instant::now();
    let fps = fps.clamp(24, 120);
    let (src_w, src_h) = frame_size(proj.width, proj.height, max_height);
    let layout_input = LayoutInput::of(proj);
    let layout = format::export_layout(
        &layout_input,
        format::export_out_height(&layout_input, canvas_height, max_height),
    );
    let (out_w, out_h) = (layout.out_w, layout.out_h);
    let content_size = [layout.frame.w as f32, layout.frame.h as f32];
    let safe_rect = format::safe_insets(proj.format.as_deref()).map(|_| {
        [
            layout.safe.x as f32,
            layout.safe.y as f32,
            layout.safe.w as f32,
            layout.safe.h as f32,
        ]
    });
    let webcam_panel = layout
        .camera
        .map(|c| [c.x as f32, c.y as f32, c.w as f32, c.h as f32]);

    let stored_telemetry = match (proj.telemetry.as_ref(), proj.telemetry_path.as_deref()) {
        (None, Some(raw)) => {
            let path = reaper_core::owned_media_path(raw)
                .with_context(|| format!("cursor telemetry {raw} is not a Reaper media file"))?;
            let data = fs::read(&path)
                .with_context(|| format!("reading cursor telemetry {}", path.display()))?;
            Some(serde_json::from_slice(&data).context("parsing cursor telemetry")?)
        }
        _ => None,
    };
    let telemetry = proj.telemetry.as_ref().or(stored_telemetry.as_ref());
    let plan = RenderPlan::new(proj, layout, fps, telemetry);
    let edl = &plan.edl;
    if edl.effective_timed_segments().is_empty() || edl.output_duration_ms == 0 {
        bail!("empty timeline: all segments were cut");
    }
    let total_frames = plan.total_frames();
    let duration_s = total_frames as f64 / f64::from(fps);

    emit_progress(0, total_frames, started, "audio", out_path);

    let source = Path::new(&proj.video_path);
    let mix = reaper_core::project::owned_voiceovers(&proj.audio_mix);
    let audio = if preset != "gif"
        && reaper_audio::has_unmuted_source_audio(source, &mix, &proj.audio_tracks)?
    {
        let temp = TempFile::unique("reaper-render-audio", "opus")?;
        reaper_audio::render_studio_mix_with_tracks(
            source,
            edl,
            &mix,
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
        .map_err(anyhow::Error::msg)?
        .or(bitrate_target.filter(|_| preset != "gif"));
    let selected_encoder =
        VideoEncoder::select_depth_for_preset(preset, (out_w, out_h), fps, bitrate)?;
    let requested_depth = if selected_encoder.is_ten_bit() {
        OutputBitDepth::Ten
    } else {
        OutputBitDepth::Eight
    };
    let mut comp =
        GpuCompositor::new_with_depth(out_w, out_h, requested_depth).map_err(gpu_unavailable)?;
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

    if proj.watermark != Some(false) {
        let mark = format::mark_rect(
            f64::from(out_w),
            f64::from(out_h),
            layout.safe,
            &proj.webcam,
            layout.scale,
        );
        let image = load_watermark_rgba(mark.w as u32, mark.h as u32)?;
        comp.set_watermark(
            image.image(),
            [mark.x as f32, mark.y as f32, mark.w as f32, mark.h as f32],
        )?;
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
    let redactions = reaper_core::redact::redactions_of(proj);
    let mut camera = DecodedFrame::default();
    let mut camera_feed = webcam_path.map(|path| CameraFeed::new(path, &plan));
    let mut out_frame_idx = 0u64;
    let mut last_progress = Instant::now();
    emit_progress(0, total_frames, started, "rendering", out_path);

    for planned in &plan.frames.segments {
        let (start, seg_speed) = (planned.start_ms, planned.speed);
        let seg_out_start_ms = planned.out_start_ms;
        let end_frame = planned.end_frame;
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
            if let Some(feed) = &mut camera_feed {
                feed.frame(out_frame_idx, &mut camera)?;
            }
            let planned_frame = plan.frame(out_frame_idx);
            let ev = planned_frame.ev;
            let view = planned_frame.view;
            let [u0, v0, vw, vh] = view;
            let tr_fx = planned_frame.fx;
            let params = FrameRenderParams {
                padding: layout.pad as f32,
                content_size: Some(content_size),
                browser_bar: proj.frame.browser_bar,
                radius: (proj.frame.radius * layout.scale) as f32,
                shadow: proj.frame.shadow as f32,
                frame_tilt: proj.frame.tilt as f32,
                frame_pitch_deg: proj.frame.pitch as f32,
                frame_yaw_deg: proj.frame.yaw as f32,
                frame_roll_deg: proj.frame.roll as f32,
                frame_dof: proj.frame.dof as f32,
                frame_grain: proj.frame.grain as f32,
                frame_vignette: proj.frame.vignette as f32,
                webcam_cutout: proj.webcam.bg_mode == "cutout",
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
                center_x: ((ev.center_x - u0) / vw) as f32,
                center_y: ((ev.center_y - v0) / vh) as f32,
                vel_x_uv: per_output_frame(ev.vel_x / vw, seg_speed, fps),
                vel_y_uv: per_output_frame(ev.vel_y / vh, seg_speed, fps),
                vel_scale: per_output_frame(ev.vel_scale, seg_speed, fps),
                cursor_x: ((ev.cursor_x - u0) / vw) as f32,
                cursor_y: ((ev.cursor_y - v0) / vh) as f32,
                cursor_vel_x_uv: per_output_frame(ev.cursor_vel_x / vw, seg_speed, fps),
                cursor_vel_y_uv: per_output_frame(ev.cursor_vel_y / vh, seg_speed, fps),
                cursor_shape: cursor_style_override.unwrap_or(ev.cursor_shape),
                cursor_scale: proj.cursor_scale as f32,
                cursor_click_scale: ev.cursor_click_scale as f32,
                cursor_opacity: ev.cursor_opacity as f32,
                draw_cursor: !proj.cursor_baked_in && !plan.cursor.is_empty(),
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
                view_rect: view.map(|v| v as f32),
                pixel_scale: layout.scale as f32,
                safe_rect,
                webcam_panel,
                frame_origin: Some([layout.frame.x as f32, layout.frame.y as f32]),
            };
            redact_decoded(
                proj,
                &redactions,
                ev.source_t_ms,
                multi_monitor,
                decode_10bit,
                &mut screen,
                &mut monitor_frames,
            );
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
                comp.submit_frame_rgb10a2(frame_pixels, frame_w, frame_h, &params)
                    .map_err(gpu_unavailable)?;
            } else {
                comp.submit_frame_rgba(frame_pixels, frame_w, frame_h, &params)
                    .map_err(gpu_unavailable)?;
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

/// No usable GPU, or the device failed mid-render: the studio may export on the fallback.
#[derive(Debug)]
struct GpuUnavailable(String);

impl std::fmt::Display for GpuUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no usable GPU: {}", self.0)
    }
}

impl std::error::Error for GpuUnavailable {}

fn gpu_unavailable(err: anyhow::Error) -> anyhow::Error {
    anyhow::Error::new(GpuUnavailable(format!("{err:#}")))
}

fn main() -> Result<()> {
    if let Err(err) = run() {
        eprintln!("Error: {err:#}");
        let code = if err.downcast_ref::<GpuUnavailable>().is_some() {
            reaper_core::export::GPU_UNAVAILABLE_EXIT
        } else {
            1
        };
        std::process::exit(code);
    }
    Ok(())
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("Usage: reaper-render <project.json> <output.mp4|output.gif> [preset] [fps] [max_height] [max_size_mb] [--canvas-height N] [--bitrate BPS]");
        std::process::exit(2);
    }
    let (positional, flags) = split_args(&args[1..])?;
    let proj_path = PathBuf::from(&positional[0]);
    let out_path = PathBuf::from(&positional[1]);
    let preset = positional.get(2).map(String::as_str).unwrap_or("share");
    let fps: u32 = positional.get(3).and_then(|s| s.parse().ok()).unwrap_or(60);
    let max_height: Option<u32> = positional
        .get(4)
        .and_then(|s| s.parse().ok())
        .filter(|&h| h > 0);

    let max_size_mb = positional
        .get(5)
        .map(|value| value.parse::<f64>())
        .transpose()
        .context("invalid export size limit in MB")?;

    let raw = fs::read_to_string(&proj_path).context("failed to read project json")?;
    let proj: VideoProject = match serde_json::from_str::<ReaperProject>(&raw) {
        Ok(ReaperProject::Video(v)) => v,
        Ok(_) => bail!("project is not a video project"),
        Err(_) => {
            let mut v = serde_json::from_str::<VideoProject>(&raw)
                .context("failed to parse VideoProject json")?;
            v.fold_legacy_camera_offset();
            v
        }
    };
    proj.check_reader().map_err(anyhow::Error::msg)?;

    render_video_gpu(
        &proj,
        &out_path,
        preset,
        fps,
        RenderOptions {
            max_height,
            max_size_mb,
            canvas_height: flags.canvas_height,
            bitrate: flags.bitrate,
        },
    )
}

#[derive(Debug, Default, PartialEq)]
struct Flags {
    canvas_height: Option<u32>,
    bitrate: Option<u32>,
}

/// Positional arguments, then `--canvas-height N` and `--bitrate BPS` in any order.
fn split_args(args: &[String]) -> Result<(Vec<String>, Flags)> {
    let mut positional = Vec::new();
    let mut flags = Flags::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| -> Result<u32> {
            it.next()
                .with_context(|| format!("{name} needs a value"))?
                .parse::<u32>()
                .with_context(|| format!("invalid {name}"))
        };
        match arg.as_str() {
            "--canvas-height" => flags.canvas_height = Some(value("--canvas-height")?),
            "--bitrate" => flags.bitrate = Some(value("--bitrate")?),
            _ => positional.push(arg.clone()),
        }
    }
    ensure!(positional.len() >= 2, "missing project or output path");
    flags.canvas_height = flags.canvas_height.filter(|&h| h >= 240);
    flags.bitrate = flags.bitrate.filter(|&b| b > 0);
    Ok((positional, flags))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reaper_scene::{CursorTrack, EditDecisionList, ReframeTrack, SceneCursorSample};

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
    fn flags_follow_positionals_in_any_order() -> Result<()> {
        let args: Vec<String> = [
            "p.json",
            "--bitrate",
            "12000000",
            "o.mp4",
            "share",
            "60",
            "--canvas-height",
            "2160",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        let (positional, flags) = split_args(&args)?;
        assert_eq!(positional, ["p.json", "o.mp4", "share", "60"]);
        assert_eq!(
            flags,
            Flags {
                canvas_height: Some(2160),
                bitrate: Some(12_000_000)
            }
        );
        assert!(split_args(&args[..1]).is_err());
        Ok(())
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
                lost_at_ms: None,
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
                lost_at_ms: None,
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

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(stem: &str) -> Result<Scratch> {
        let dir = std::env::temp_dir().join(format!(
            "reaper-render-{stem}-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir)?;
        Ok(Scratch(dir))
    }

    /// A recording whose red channel is its x position, green its y, blue a constant 40,
    /// so a pixel of any export says which part of the recording it shows.
    fn synthetic_recording(dir: &Path, w: u32, h: u32, seconds: f64) -> Result<PathBuf> {
        let path = dir.join("source.mp4");
        let status = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("color=c=black:s={w}x{h}:r=30:d={seconds}"))
            .args([
                "-vf",
                "geq=r='X*255/W':g='Y*255/H':b='40'",
                "-c:v",
                "libx264",
                "-qp",
                "0",
                "-pix_fmt",
                "yuv444p",
            ])
            .arg(&path)
            .status()?;
        ensure!(
            status.success(),
            "ffmpeg could not make the synthetic recording"
        );
        Ok(path)
    }

    fn project(source: &Path, aspect: &str, reframe: &str, format: &str) -> Result<VideoProject> {
        let samples: Vec<serde_json::Value> = (0..=20)
            .map(|i| {
                let x = if i <= 10 {
                    0.15 + 0.07 * f64::from(i)
                } else {
                    0.85
                };
                serde_json::json!({"t_ms": i * 100, "x": x, "y": 0.5, "clicked": false})
            })
            .collect();
        let mut backdrop = serde_json::to_value(reaper_core::project::BackdropConfig::default())?;
        backdrop["kind"] = "solid".into();
        backdrop["color_a"] = "#101014".into();
        Ok(serde_json::from_value(serde_json::json!({
            "id": "parity", "title": "parity", "created_at": "2026-12-03T00:00:00Z",
            "video_path": source.to_string_lossy(), "telemetry_path": null,
            "width": 1920, "height": 1080, "fps": 30, "duration_ms": 2000,
            "backdrop": backdrop,
            "frame": {"padding": 0.0, "radius": 0.0, "shadow": 0.0, "inset": 0.0,
                      "aspect": aspect, "browser_bar": false, "reframe": reframe},
            "trim": {"start_ms": 0, "end_ms": 2000, "cuts": [], "speed": 1.0},
            "zooms": [], "smooth_cursor": false, "click_ripples": false,
            "show_keystrokes": false, "cursor_scale": 1.0, "cursor_baked_in": true,
            "format": format, "watermark": true,
            "telemetry": {"version": 1, "width": 1920, "height": 1080, "fps": 30,
                          "duration_ms": 2000, "samples": samples, "keystrokes": []}
        }))?)
    }

    fn probe_size(path: &Path) -> Result<(u32, u32)> {
        let out = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=width,height",
                "-of",
                "csv=p=0:s=x",
            ])
            .arg(path)
            .output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let (w, h) = text.trim().split_once('x').context("ffprobe size")?;
        Ok((w.parse()?, h.parse()?))
    }

    fn frame_at(path: &Path, t: f64, (w, h): (u32, u32)) -> Result<Vec<u8>> {
        let out = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-ss", &format!("{t:.3}"), "-i"])
            .arg(path)
            .args([
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "pipe:1",
            ])
            .output()?;
        ensure!(
            out.stdout.len() == (w * h * 3) as usize,
            "decoded frame has the wrong size"
        );
        Ok(out.stdout)
    }

    fn px(frame: &[u8], w: u32, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * w + x) * 3) as usize;
        [frame[i], frame[i + 1], frame[i + 2]]
    }

    fn export_both(
        proj: &VideoProject,
        dir: &Path,
        canvas_height: Option<u32>,
    ) -> Result<(PathBuf, PathBuf)> {
        let gpu = dir.join(format!("gpu-{}.mp4", proj.frame.aspect.replace(':', "x")));
        let ff = dir.join(format!("ff-{}.mp4", proj.frame.aspect.replace(':', "x")));
        render_video_gpu(
            proj,
            &gpu,
            "share",
            30,
            RenderOptions {
                canvas_height,
                ..RenderOptions::default()
            },
        )?;
        let opts = reaper_core::ExportOptions {
            preset: reaper_core::ExportPreset::Share,
            fps: 30,
            max_height: None,
            max_size_mb: None,
            output_name: None,
            canvas_height,
            video_bitrate: None,
            watermark: None,
        };
        let never = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        reaper_core::export::render_with_ffmpeg(proj, &opts, &ff, &never)
            .map_err(anyhow::Error::msg)?;
        Ok((gpu, ff))
    }

    #[test]
    fn mixed_dpi_follow_exports_keep_aspect_and_continuous_video() -> Result<()> {
        let dir = scratch("monitor-follow")?;
        let make = |name: &str, color, dimensions| -> Result<PathBuf> {
            let path = dir.0.join(name);
            let status = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
                .arg(format!("color=c={color}:s={dimensions}:r=30:d=2"))
                .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
                .arg(&path)
                .status()?;
            ensure!(status.success(), "synthetic monitor failed");
            Ok(path)
        };
        let first = make("scaled.mp4", "red", "320x200")?;
        let second = make("unscaled.mp4", "blue", "320x180")?;
        let mut proj = project(&first, "native", "fit", "custom")?;
        proj.width = 320;
        proj.height = 200;
        proj.watermark = Some(false);
        proj.telemetry = None;
        proj.monitor_tracks = vec![
            MonitorTrack {
                name: "eDP-1".into(),
                x: 0,
                y: 0,
                width: 320,
                height: 200,
                logical_width: Some(240),
                logical_height: Some(150),
                video_path: first.to_string_lossy().into_owned(),
                proxy_path: None,
                first_frame_offset_ms: None,
                lost_at_ms: None,
            },
            MonitorTrack {
                name: "DP-3".into(),
                x: 240,
                y: 0,
                width: 320,
                height: 180,
                logical_width: Some(320),
                logical_height: Some(180),
                video_path: second.to_string_lossy().into_owned(),
                proxy_path: None,
                first_frame_offset_ms: Some(120),
                lost_at_ms: None,
            },
        ];
        proj.monitor_switches = vec![MonitorSwitch {
            t_ms: 900,
            from_monitor: "eDP-1".into(),
            to_monitor: "DP-3".into(),
        }];
        let (gpu, ffmpeg) = export_both(&proj, &dir.0, None)?;
        for (name, output) in [("gpu", gpu), ("ffmpeg", ffmpeg)] {
            let size = probe_size(&output)?;
            let read = |t, x, y| -> Result<[u8; 3]> {
                let frame = frame_at(&output, t, size)?;
                Ok(px(&frame, size.0, x, y))
            };
            let (x, y) = (size.0 / 2, size.1 / 2);
            let first = read(0.70, x, y)?;
            let mixed = read(0.98, x, y)?;
            let last = read(1.4, x, y)?;
            let bar = read(1.4, x, 3)?;
            ensure!(
                first[0] > 180 && first[2] < 50,
                "{name} outgoing frame {first:?}"
            );
            ensure!(
                mixed[0] > 30 && mixed[2] > 30,
                "{name} missing slide blend {mixed:?}"
            );
            ensure!(
                last[2] > 180 && last[0] < 50,
                "{name} incoming frame {last:?}"
            );
            ensure!(bar[2] < 40, "{name} stretched the incoming frame {bar:?}");
            if let Some(proof) = std::env::var_os("REAPER_MONITOR_PROOF_DIR") {
                fs::copy(
                    output,
                    PathBuf::from(proof).join(format!("{name}-follow.mp4")),
                )?;
            }
        }
        Ok(())
    }

    #[test]
    fn every_format_exports_at_its_exact_size_on_both_paths() -> Result<()> {
        let dir = scratch("sizes")?;
        let source = synthetic_recording(&dir.0, 1920, 1080, 0.5)?;
        for (aspect, reframe, format, canvas, size) in [
            ("16:9", "fit", "youtube-1440", Some(1440), (2560, 1440)),
            ("4:5", "fit", "linkedin-portrait", None, (1080, 1350)),
            ("1:1", "fit", "feed", None, (1080, 1080)),
            ("9:16", "follow", "tiktok", None, (1080, 1920)),
        ] {
            let mut proj = project(&source, aspect, reframe, format)?;
            proj.trim.end_ms = 500;
            let (gpu, ff) = export_both(&proj, &dir.0, canvas)?;
            assert_eq!(probe_size(&gpu)?, size, "GPU {aspect}");
            assert_eq!(probe_size(&ff)?, size, "ffmpeg {aspect}");
        }
        Ok(())
    }

    #[test]
    fn vertical_reframe_and_mark_match_between_gpu_and_ffmpeg_exports() -> Result<()> {
        let dir = scratch("parity")?;
        let source = synthetic_recording(&dir.0, 1920, 1080, 2.0)?;
        let proj = project(&source, "9:16", "follow", "reels")?;
        let (gpu, ff) = export_both(&proj, &dir.0, None)?;
        let size = (1080, 1920);
        let layout = format::base_layout(&LayoutInput::of(&proj));
        let samples = CursorTrack::new(
            proj.telemetry
                .as_ref()
                .map(|t| {
                    t.samples
                        .iter()
                        .map(|s| SceneCursorSample {
                            t_ms: s.t_ms,
                            x: s.x,
                            y: s.y,
                            clicked: false,
                            shape: None,
                        })
                        .collect()
                })
                .unwrap_or_default(),
        );
        let track = ReframeTrack::build(0, 2000, &[], samples.samples(), layout.view);
        let mark = format::mark_rect(1080.0, 1920.0, layout.safe, &proj.webcam, layout.scale);
        for t in [0.0, 0.6, 1.2, 1.8] {
            let a = frame_at(&gpu, t, size)?;
            let b = frame_at(&ff, t, size)?;
            let (cx, _) = track.at(t * 1000.0 + 1000.0 / 60.0);
            for x in [40, 540, 1040] {
                let expected =
                    (cx - layout.view.0 / 2.0 + layout.view.0 * f64::from(x) / 1080.0) * 255.0;
                let ga = f64::from(px(&a, 1080, x, 960)[0]);
                let fb = f64::from(px(&b, 1080, x, 960)[0]);
                assert!(
                    (ga - expected).abs() < 6.0,
                    "GPU column {x} at {t}s shows {ga}, expected {expected:.1}"
                );
                assert!(
                    (ga - fb).abs() < 6.0,
                    "GPU {ga} and ffmpeg {fb} differ at column {x}, {t}s"
                );
            }
            for frame in [&a, &b] {
                let mut ink = 0;
                let mut stray = 0;
                for y in (0..1920).step_by(2) {
                    for x in (0..1080).step_by(2) {
                        let p = px(frame, 1080, x, y);
                        let white = p.iter().all(|&c| c > 200);
                        let inside = f64::from(x) >= mark.x
                            && f64::from(x) < mark.right()
                            && f64::from(y) >= mark.y
                            && f64::from(y) < mark.bottom();
                        if white && inside {
                            ink += 1;
                        } else if white {
                            stray += 1;
                        }
                    }
                }
                assert!(
                    ink > 150,
                    "the mark's ink is in its corner ({ink} pixels at {t}s)"
                );
                assert_eq!(stray, 0, "no white pixels outside the mark at {t}s");
            }
        }
        Ok(())
    }

    /// Three boxes on the recording, each a fine magenta/green checker found nowhere else.
    const SECRET_BOXES: [([f64; 4], &str); 3] = [
        ([0.30, 0.35, 0.42, 0.47], "pixelate"),
        ([0.50, 0.35, 0.62, 0.47], "blur"),
        ([0.40, 0.55, 0.52, 0.65], "solid"),
    ];

    fn secret_recording(dir: &Path, w: u32, h: u32, seconds: f64) -> Result<PathBuf> {
        let boxes: Vec<[f64; 4]> = SECRET_BOXES.iter().map(|(r, _)| *r).collect();
        secret_video(&dir.join("secret.mkv"), w, h, seconds, &boxes)
    }

    fn secret_video(
        path: &Path,
        w: u32,
        h: u32,
        seconds: f64,
        boxes: &[[f64; 4]],
    ) -> Result<PathBuf> {
        let path = path.to_path_buf();
        let inside = boxes
            .iter()
            .map(|[x0, y0, x1, y1]| {
                format!("gte(X,{x0}*W)*lt(X,{x1}*W)*gte(Y,{y0}*H)*lt(Y,{y1}*H)")
            })
            .collect::<Vec<_>>()
            .join("+");
        let check = "mod(floor(X/2)+floor(Y/2),2)";
        let status = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("color=c=black:s={w}x{h}:r=30:d={seconds}"))
            .arg("-vf")
            .arg(format!(
                "format=gbrp,geq=r='if({inside},255*{check},40+mod(X,60))':g='if({inside},255*(1-{check}),90)':b='if({inside},255*{check},130+mod(Y,40))'"
            ))
            .args(["-c:v", "libx264rgb", "-qp", "0", "-pix_fmt", "rgb24"])
            .arg(&path)
            .status()?;
        ensure!(
            status.success(),
            "ffmpeg could not make the secret recording"
        );
        Ok(path)
    }

    fn hidden_pixels(path: &Path) -> Result<usize> {
        let out = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-i"])
            .arg(path)
            .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"])
            .output()?;
        ensure!(
            out.status.success() && !out.stdout.is_empty(),
            "could not decode {}",
            path.display()
        );
        let near = |p: &[u8], c: [u8; 3]| p.iter().zip(c).all(|(a, b)| a.abs_diff(b) <= 48);
        Ok(out
            .stdout
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|p| near(&p[..], [255, 0, 255]) || near(&p[..], [0, 255, 0]))
            .count())
    }

    #[test]
    fn no_hidden_pixel_reaches_an_export_through_zoom_pan_shutter_or_reframe() -> Result<()> {
        let dir = scratch("redact-leak")?;
        let source = secret_recording(&dir.0, 1920, 1080, 2.0)?;
        let zoom = |id: &str, from: u64, to: u64, x: f64, y: f64| {
            serde_json::json!({"id": id, "start_ms": from, "end_ms": to, "target_x": x,
                "target_y": y, "scale": 2.5, "easing": "quick"})
        };
        let zooms = serde_json::json!([
            zoom("in", 200, 1000, 0.36, 0.41),
            zoom("pan", 1000, 1900, 0.56, 0.6),
        ]);
        let marks: Vec<_> = SECRET_BOXES
            .iter()
            .enumerate()
            .map(|(i, (r, style))| {
                serde_json::json!({"id": format!("r{i}"), "kind": "blur", "x1": r[0], "y1": r[1],
                    "x2": r[2], "y2": r[3], "color": "#000000", "stroke_width": 0.0,
                    "redact_style": style, "start_ms": 0, "end_ms": 2000, "anchor": "screen"})
            })
            .collect();
        for (aspect, reframe, format) in [("16:9", "", "youtube"), ("9:16", "follow", "reels")] {
            let mut proj = project(&source, aspect, reframe, format)?;
            proj.zooms = serde_json::from_value(zooms.clone())?;
            let open = dir.0.join(format!("open-{format}.mp4"));
            render_video_gpu(&proj, &open, "share", 30, RenderOptions::default())?;
            assert!(
                hidden_pixels(&open)? > 1000,
                "the secret shows without redactions ({format})"
            );

            proj.annotations = serde_json::from_value(serde_json::Value::Array(marks.clone()))?;
            let (gpu, ff) = export_both(&proj, &dir.0, None)?;
            assert_eq!(hidden_pixels(&gpu)?, 0, "GPU export leaks ({format})");
            assert_eq!(hidden_pixels(&ff)?, 0, "fallback export leaks ({format})");
        }
        Ok(())
    }

    #[test]
    fn each_screen_keeps_its_redactions_through_a_monitor_switch() -> Result<()> {
        let dir = scratch("redact-monitors")?;
        let (a_box, b_box) = ([0.1, 0.1, 0.4, 0.45], [0.55, 0.5, 0.9, 0.85]);
        let first = secret_video(&dir.0.join("a.mkv"), 640, 360, 2.0, &[a_box])?;
        let second = secret_video(&dir.0.join("b.mkv"), 640, 360, 2.0, &[b_box])?;
        let mut proj = project(&first, "16:9", "", "youtube")?;
        (proj.width, proj.height) = (640, 360);
        proj.telemetry = None;
        let track = |name: &str, x: i32, path: &Path| MonitorTrack {
            name: name.into(),
            x,
            y: 0,
            width: 640,
            height: 360,
            logical_width: None,
            logical_height: None,
            video_path: path.to_string_lossy().into_owned(),
            proxy_path: None,
            first_frame_offset_ms: None,
            lost_at_ms: None,
        };
        proj.monitor_tracks = vec![track("eDP-1", 0, &first), track("DP-3", 640, &second)];
        proj.monitor_switches = vec![MonitorSwitch {
            t_ms: 900,
            from_monitor: "eDP-1".into(),
            to_monitor: "DP-3".into(),
        }];
        proj.monitor_transition_ms = 400;
        let mark = |id: &str, r: [f64; 4], style: &str, monitor: &str| {
            serde_json::json!({"id": id, "kind": "blur", "x1": r[0], "y1": r[1], "x2": r[2],
                "y2": r[3], "color": "#000000", "stroke_width": 0.0, "redact_style": style,
                "start_ms": 0, "end_ms": 2000, "anchor": "screen", "monitor": monitor})
        };
        let open = dir.0.join("open.mp4");
        render_video_gpu(&proj, &open, "share", 30, RenderOptions::default())?;
        assert!(
            hidden_pixels(&open)? > 1000,
            "both screens show their secrets unredacted"
        );
        proj.annotations = serde_json::from_value(serde_json::json!([
            mark("a", a_box, "pixelate", "eDP-1"),
            mark("b", b_box, "blur", "DP-3"),
        ]))?;
        let gpu = dir.0.join("gpu.mp4");
        render_video_gpu(&proj, &gpu, "share", 30, RenderOptions::default())?;
        assert_eq!(hidden_pixels(&gpu)?, 0, "a screen leaks during the switch");
        let opts = reaper_core::ExportOptions {
            preset: reaper_core::ExportPreset::Share,
            fps: 30,
            max_height: None,
            max_size_mb: None,
            output_name: None,
            canvas_height: None,
            video_bitrate: None,
            watermark: None,
        };
        let never = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let refused =
            reaper_core::export::render_with_ffmpeg(&proj, &opts, &dir.0.join("ff.mp4"), &never);
        assert_eq!(
            refused.err().as_deref(),
            Some(reaper_core::export::REDACTIONS_NEED_GPU)
        );
        Ok(())
    }

    /// White pixels outside the mark, as a bounding box `[x0, y0, x1, y1]`: the caption text.
    fn caption_ink(frame: &[u8], mark: format::Rect) -> Option<[u32; 4]> {
        let mut bbox: Option<[u32; 4]> = None;
        for y in 0..1920 {
            for x in 0..1080 {
                let inside = f64::from(x) >= mark.x
                    && f64::from(x) < mark.right()
                    && f64::from(y) >= mark.y
                    && f64::from(y) < mark.bottom();
                if inside || !px(frame, 1080, x, y).iter().all(|&c| c > 200) {
                    continue;
                }
                let b = bbox.get_or_insert([x, y, x, y]);
                b[0] = b[0].min(x);
                b[1] = b[1].min(y);
                b[2] = b[2].max(x);
                b[3] = b[3].max(y);
            }
        }
        bbox
    }

    fn row_brightness(frame: &[u8], y: u32) -> f64 {
        (40..1040)
            .map(|x| {
                px(frame, 1080, x, y)
                    .iter()
                    .map(|&c| f64::from(c))
                    .sum::<f64>()
            })
            .sum::<f64>()
            / 1000.0
    }

    /// Dark cursor-fill pixels inside `rect`: count and centroid.
    fn cursor_ink(frame: &[u8], w: u32, rect: format::Rect) -> (u32, [f64; 2]) {
        let (mut n, mut sx, mut sy) = (0u32, 0.0, 0.0);
        for y in rect.y as u32..rect.bottom() as u32 {
            for x in rect.x as u32..rect.right() as u32 {
                if px(frame, w, x, y).iter().all(|&c| c < 24) {
                    n += 1;
                    sx += f64::from(x);
                    sy += f64::from(y);
                }
            }
        }
        (n, [sx / f64::from(n.max(1)), sy / f64::from(n.max(1))])
    }

    #[test]
    fn zoom_follow_bar_and_cursor_match_between_gpu_and_ffmpeg_exports() -> Result<()> {
        let dir = scratch("plan-parity")?;
        let source = synthetic_recording(&dir.0, 1920, 1080, 3.0)?;
        let mut proj = project(&source, "9:16", "follow", "reels")?;
        let samples: Vec<_> = (0..=30u32)
            .map(|i| reaper_core::telemetry::CursorSample {
                t_ms: u64::from(i) * 100,
                x: 0.55 + 0.01 * f64::from(i),
                y: 0.35 + 0.004 * f64::from(i),
                clicked: i == 15,
                button: None,
                monitor: None,
                shape: None,
            })
            .collect();
        let telemetry = proj.telemetry.as_mut().context("telemetry")?;
        telemetry.samples = samples;
        telemetry.duration_ms = 3000;
        proj.duration_ms = 3000;
        proj.trim.end_ms = 3000;
        proj.cursor_baked_in = false;
        proj.click_ripples = true;
        proj.watermark = Some(false);
        proj.frame.browser_bar = true;
        proj.frame.padding = 40.0;
        proj.frame.radius = 24.0;
        proj.zooms = vec![reaper_core::telemetry::ZoomKeyframe {
            id: "z".into(),
            start_ms: 500,
            end_ms: 2600,
            target_x: 0.7,
            target_y: 0.4,
            scale: 2.0,
            easing: reaper_core::telemetry::EasingStyle::Smooth,
            auto: false,
            instant: false,
        }];
        let (gpu, ff) = export_both(&proj, &dir.0, None)?;
        if let Some(keep) = std::env::var_os("REAPER_KEEP_EXPORTS") {
            fs::copy(&gpu, Path::new(&keep).join("plan-parity-gpu.mp4"))?;
            fs::copy(&ff, Path::new(&keep).join("plan-parity-ffmpeg.mp4"))?;
        }
        let size = (1080, 1920);
        let layout = format::export_layout(&LayoutInput::of(&proj), None);
        assert!(layout.bar_h > 0.0);
        let plan = RenderPlan::new(&proj, layout, 30, proj.telemetry.as_ref());
        let frame = layout.frame;
        let bar = format::Rect {
            y: frame.y - layout.bar_h,
            h: layout.bar_h,
            ..frame
        };
        let mut report = Vec::new();
        for n in [6u64, 24, 45, 60, 75] {
            let t = n as f64 / 30.0 - 0.001;
            let a = frame_at(&gpu, t.max(0.0), size)?;
            let b = frame_at(&ff, t.max(0.0), size)?;
            let planned = plan.frame(n);
            let [x0, y0, vw, vh] = planned.visible_rect();
            let pose = plan.cursor_pose(&planned).context("cursor")?;
            let mut worst: f64 = 0.0;
            for fy in [0.2, 0.5, 0.8] {
                for fx in [0.1, 0.5, 0.9] {
                    let (lx, ly) = (frame.w * fx, frame.h * fy);
                    if (lx - pose.tip[0]).abs() < 80.0 && (ly - pose.tip[1]).abs() < 120.0 {
                        continue;
                    }
                    let (x, y) = ((frame.x + lx) as u32, (frame.y + ly) as u32);
                    let expected = [
                        (x0 + vw * (lx + 0.5) / frame.w) * 255.0,
                        (y0 + vh * (ly + 0.5) / frame.h) * 255.0,
                    ];
                    for (name, img) in [("GPU", &a), ("ffmpeg", &b)] {
                        let p = px(img, 1080, x, y);
                        for c in 0..2 {
                            let err = (f64::from(p[c]) - expected[c]).abs();
                            worst = worst.max(err);
                            assert!(
                                err < 6.0,
                                "{name} frame {n} at ({x},{y}) channel {c}: {} vs {:.1}",
                                p[c],
                                expected[c]
                            );
                        }
                    }
                }
            }
            let mut bar_diff = 0.0;
            let mut bar_px = 0.0;
            for y in bar.y as u32..bar.bottom() as u32 {
                for x in (bar.x as u32 + 30..bar.right() as u32 - 30).step_by(3) {
                    let (p, q) = (px(&a, 1080, x, y), px(&b, 1080, x, y));
                    bar_diff += (0..3)
                        .map(|c| (f64::from(p[c]) - f64::from(q[c])).abs())
                        .sum::<f64>()
                        / 3.0;
                    bar_px += 1.0;
                }
            }
            let bar_mean = bar_diff / bar_px;
            assert!(
                bar_mean < 4.0,
                "browser bars differ by {bar_mean:.2} at frame {n}"
            );
            let tip = [frame.x + pose.tip[0], frame.y + pose.tip[1]];
            let size = pose.size();
            let x0 = (tip[0] - 20.0).max(frame.x + 30.0);
            let y0 = (tip[1] - 20.0).max(frame.y + 30.0);
            let around = format::Rect {
                x: x0,
                y: y0,
                w: (tip[0] + 20.0 * size + 20.0).min(frame.right() - 30.0) - x0,
                h: (tip[1] + 26.0 * size + 20.0).min(frame.bottom() - 30.0) - y0,
            };
            let inside = pose.tip[0] > 0.0
                && pose.tip[1] > 0.0
                && pose.tip[0] < frame.w - 20.0 * size
                && pose.tip[1] < frame.h - 26.0 * size;
            if !inside {
                let whole = format::Rect {
                    x: frame.x + 30.0,
                    y: frame.y + 30.0,
                    w: frame.w - 60.0,
                    h: frame.h - 60.0,
                };
                let (ga, fa) = (cursor_ink(&a, 1080, whole).0, cursor_ink(&b, 1080, whole).0);
                assert!(
                    ga == 0 && fa == 0,
                    "cursor out of view at frame {n}, yet ink GPU {ga} ffmpeg {fa}"
                );
                report.push(format!("frame {n}: cursor out of view on both"));
                continue;
            }
            let (ga, gc) = cursor_ink(&a, 1080, around);
            let (fa, fc) = cursor_ink(&b, 1080, around);
            assert!(
                ga > 20 && fa > 20,
                "cursor ink GPU {ga}, ffmpeg {fa} at frame {n}"
            );
            let gap = ((gc[0] - fc[0]).powi(2) + (gc[1] - fc[1]).powi(2)).sqrt();
            assert!(
                gap < 2.0,
                "cursor centroids GPU {gc:?} ffmpeg {fc:?} differ by {gap:.2} px at frame {n}"
            );
            assert!(
                (f64::from(ga) - f64::from(fa)).abs() <= 0.25 * f64::from(ga.max(fa)),
                "cursor ink GPU {ga} vs ffmpeg {fa} at frame {n}"
            );
            assert!(
                gc[0] > tip[0]
                    && gc[1] > tip[1]
                    && gc[0] - tip[0] < 10.0 * size
                    && gc[1] - tip[1] < 18.0 * size,
                "cursor body {gc:?} sits below-right of its tip {tip:?}"
            );
            report.push(format!(
                "frame {n}: zoom {:.2}, geometry worst {worst:.1}/255, bar {bar_mean:.2}, cursor gap {gap:.2} px ({ga}/{fa} px)",
                planned.camera().0
            ));
        }
        eprintln!("plan parity:\n  {}", report.join("\n  "));
        Ok(())
    }

    #[test]
    fn vertical_captions_cut_fades_and_mark_agree_between_gpu_and_ffmpeg_exports() -> Result<()> {
        if !Command::new("ffmpeg")
            .args(["-hide_banner", "-filters"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains(" subtitles "))
            .unwrap_or(false)
        {
            eprintln!("ffmpeg built without libass; burned captions are skipped by design");
            return Ok(());
        }
        let dir = scratch("captions")?;
        let source = synthetic_recording(&dir.0, 1920, 1080, 2.0)?;
        let mut proj = project(&source, "9:16", "follow", "reels")?;
        proj.trim.cuts = vec![[900, 1100]];
        proj.transition = "fade".into();
        proj.show_captions = true;
        proj.captions = vec![reaper_core::project::CaptionCue {
            id: "c1".into(),
            start_ms: 0,
            end_ms: 2000,
            text: "Ship it from the timeline".into(),
            words: vec![],
        }];
        let (gpu, ff) = export_both(&proj, &dir.0, None)?;
        let size = (1080, 1920);
        let layout = format::base_layout(&LayoutInput::of(&proj));
        let safe = layout.safe;
        let mark = format::mark_rect(1080.0, 1920.0, safe, &proj.webcam, layout.scale);
        let mut tops = Vec::new();
        for (name, path) in [("GPU", &gpu), ("ffmpeg", &ff)] {
            for t in [0.5, 1.4] {
                let frame = frame_at(path, t, size)?;
                let [x0, y0, x1, y1] = caption_ink(&frame, mark)
                    .with_context(|| format!("{name} shows no caption at {t}s"))?;
                assert!(
                    f64::from(x0) >= safe.x
                        && f64::from(x1) < safe.right()
                        && f64::from(y0) >= safe.y
                        && f64::from(y1) < safe.bottom(),
                    "{name} caption [{x0},{y0},{x1},{y1}] leaves the safe area {safe:?} at {t}s"
                );
                assert!(
                    f64::from(y1) < mark.y,
                    "{name} caption bottom {y1} reaches the mark at {} ({t}s)",
                    mark.y
                );
                tops.push(y0);
            }
            let open = frame_at(path, 0.5, size)?;
            let at_cut = frame_at(path, 0.9, size)?;
            let (lit, dipped) = (row_brightness(&open, 960), row_brightness(&at_cut, 960));
            assert!(
                dipped < lit * 0.3,
                "{name} does not dip to black at the cut ({dipped:.0} vs {lit:.0})"
            );
        }
        let spread = tops.iter().max().unwrap_or(&0) - tops.iter().min().unwrap_or(&0);
        assert!(
            spread < 24,
            "GPU and ffmpeg captions sit at different heights: {tops:?}"
        );
        Ok(())
    }

    /// Screen times of the flash + tone markers, and the camera sync of a take whose camera
    /// started 400 ms late and restarted after two pauses.
    const SYNC_FLASHES_MS: [f64; 6] = [1000.0, 2900.0, 4200.0, 5800.0, 6500.0, 8000.0];

    fn sync_fixture() -> reaper_scene::CameraSync {
        serde_json::from_value(serde_json::json!({
            "version": 1,
            "segments": [
                {"screen_ms": 400.0, "camera_ms": 0.0, "duration_ms": 1800.0},
                {"screen_ms": 2550.0, "camera_ms": 1800.0, "duration_ms": 2000.0},
                {"screen_ms": 5051.5, "camera_ms": 3800.0, "duration_ms": 3949.0}
            ],
            "pauses": [{"screen_ms": 2200.0, "paused_ms": 2000.0},
                       {"screen_ms": 4550.0, "paused_ms": 1500.0}]
        }))
        .expect("sync fixture")
    }

    fn flash_expr(times_ms: &[f64]) -> String {
        times_ms
            .iter()
            .map(|t| {
                format!(
                    "between(T,{:.4},{:.4})",
                    t / 1000.0 - 0.001,
                    t / 1000.0 + 0.090
                )
            })
            .collect::<Vec<_>>()
            .join("+")
    }

    /// A 9 s screen recording (dark blue, white on each flash, a 1 kHz tone with each
    /// flash) and a camera (dark red, white when it saw the flash) laid out by the sync.
    /// A camera frame is exposed for its whole interval, so the flash shows from the frame
    /// that was being exposed when it went off.
    fn sync_media(dir: &Path, sync: &reaper_scene::CameraSync) -> Result<(PathBuf, PathBuf)> {
        let screen = dir.join("screen.mp4");
        let tone = SYNC_FLASHES_MS
            .iter()
            .map(|t| format!("between(t,{:.4},{:.4})", t / 1000.0, t / 1000.0 + 0.090))
            .collect::<Vec<_>>()
            .join("+");
        let status = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-y", "-f", "lavfi", "-i"])
            .arg("color=c=black:s=640x360:r=30:d=9")
            .args(["-f", "lavfi", "-i"])
            .arg(format!(
                "aevalsrc='if(gt({tone},0),0.6*sin(2*PI*1000*t),0)':s=48000:d=9"
            ))
            .args(["-vf"])
            .arg(format!(
                "geq=lum='if(gt({},0),235,40)':cb=150:cr=110",
                flash_expr(&SYNC_FLASHES_MS)
            ))
            .args([
                "-c:v", "libx264", "-qp", "0", "-pix_fmt", "yuv420p", "-c:a", "aac",
            ])
            .arg(&screen)
            .status()?;
        ensure!(
            status.success(),
            "ffmpeg could not make the synthetic screen"
        );
        let camera_times: Vec<f64> = SYNC_FLASHES_MS
            .iter()
            .map(|&t| reaper_scene::camera_time_ms(Some(sync), t))
            .filter(|at| at.live)
            .map(|at| (at.camera_ms * 30.0 / 1000.0 + 1e-6).floor() * 1000.0 / 30.0)
            .collect();
        ensure!(
            camera_times.len() == SYNC_FLASHES_MS.len(),
            "every flash is filmed"
        );
        let camera = dir.join("camera.mp4");
        let status = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-y", "-f", "lavfi", "-i"])
            .arg("color=c=black:s=240x240:r=30:d=7.75")
            .args(["-vf"])
            .arg(format!(
                "geq=lum='if(gt({},0),235,40)':cb=110:cr=170",
                flash_expr(&camera_times)
            ))
            .args(["-c:v", "libx264", "-qp", "0", "-pix_fmt", "yuv420p"])
            .arg(&camera)
            .status()?;
        ensure!(
            status.success(),
            "ffmpeg could not make the synthetic camera"
        );
        Ok((screen, camera))
    }

    /// Output frames as a 64×36 grey thumbnail each.
    fn thumbnails(path: &Path) -> Result<Vec<Vec<u8>>> {
        let out = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-i"])
            .arg(path)
            .args([
                "-vf",
                "scale=64:36:flags=area,format=gray",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .output()?;
        Ok(out
            .stdout
            .as_chunks::<{ 64 * 36 }>()
            .0
            .iter()
            .map(|f| f.to_vec())
            .collect())
    }

    /// Start times (ms) of the runs where `level` crosses `threshold`.
    fn onsets(levels: &[f64], step_ms: f64, threshold: f64, min_gap: usize) -> Vec<f64> {
        let mut found = Vec::new();
        let mut quiet = min_gap;
        for (i, &v) in levels.iter().enumerate() {
            if v > threshold {
                if quiet >= min_gap {
                    found.push(i as f64 * step_ms);
                }
                quiet = 0;
            } else {
                quiet += 1;
            }
        }
        found
    }

    fn tone_onsets(path: &Path) -> Result<Vec<f64>> {
        let out = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-i"])
            .arg(path)
            .args([
                "-map", "0:a:0", "-ac", "1", "-ar", "48000", "-f", "s16le", "pipe:1",
            ])
            .output()?;
        let block = 48;
        let levels: Vec<f64> = out
            .stdout
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| f64::from(i16::from_le_bytes(*b).unsigned_abs()))
            .collect::<Vec<_>>()
            .chunks(block)
            .map(|c| c.iter().copied().fold(0.0, f64::max))
            .collect();
        Ok(onsets(&levels, 1.0, 3000.0, 200))
    }

    /// Late camera start, two pauses, a cut and a 2× speed ramp: on both export paths the
    /// camera sees every flash on the same frame as the screen (within one frame), at the
    /// time the edit puts it, and the tone sounds with it.
    #[test]
    fn camera_sync_markers_align_on_gpu_and_ffmpeg_exports() -> Result<()> {
        let dir = scratch("camsync")?;
        let sync = sync_fixture();
        let (screen, camera) = sync_media(&dir.0, &sync)?;
        let mut proj = project(&screen, "16:9", "fit", "youtube-1080")?;
        proj.width = 640;
        proj.height = 360;
        proj.duration_ms = 9000;
        proj.trim.end_ms = 9000;
        proj.trim.cuts = vec![[3000, 3600]];
        proj.trim.speed_ramps = vec![reaper_scene::SpeedRamp {
            id: "ramp".into(),
            start_ms: 5500,
            end_ms: 7000,
            speed: 2.0,
        }];
        proj.watermark = Some(false);
        proj.telemetry = None;
        proj.webcam_path = Some(camera.to_string_lossy().into_owned());
        proj.webcam.enabled = true;
        proj.camera_sync = Some(sync);
        let (gpu, ff) = export_both(&proj, &dir.0, None)?;

        let edl = EditDecisionList::build_with_ramps(
            0,
            9000,
            &proj.trim.cuts,
            1.0,
            &proj.trim.speed_ramps,
        );
        let expected: Vec<f64> = SYNC_FLASHES_MS
            .iter()
            .map(|&t| edl.source_to_output_ms(t))
            .collect();
        let size = probe_size(&gpu)?;
        let layout = format::export_layout(&LayoutInput::of(&proj), None);
        let bubble = format::bubble_rect(
            f64::from(size.0),
            f64::from(size.1),
            layout.safe,
            &proj.webcam,
            1.0,
            layout.scale,
        );
        let cell = |x: f64, y: f64| -> usize {
            let cx = ((x / f64::from(size.0)) * 64.0).clamp(0.0, 63.0) as usize;
            let cy = ((y / f64::from(size.1)) * 36.0).clamp(0.0, 35.0) as usize;
            cy * 64 + cx
        };
        let screen_cell = cell(f64::from(size.0) * 0.2, f64::from(size.1) * 0.2);
        let camera_cell = cell(bubble.x + bubble.w / 2.0, bubble.y + bubble.h / 2.0);
        let frame_ms = 1000.0 / 30.0;
        for (name, path) in [("GPU", &gpu), ("ffmpeg", &ff)] {
            let thumbs = thumbnails(path)?;
            let series = |c: usize| thumbs.iter().map(|t| f64::from(t[c])).collect::<Vec<_>>();
            let screen_on = onsets(&series(screen_cell), frame_ms, 150.0, 6);
            let camera_on = onsets(&series(camera_cell), frame_ms, 150.0, 6);
            let tone_on = tone_onsets(path)?;
            ensure!(
                screen_on.len() == expected.len() && camera_on.len() == expected.len(),
                "{name}: found {} screen and {} camera flashes, expected {}",
                screen_on.len(),
                camera_on.len(),
                expected.len()
            );
            ensure!(
                tone_on.len() == expected.len(),
                "{name}: found {} tones",
                tone_on.len()
            );
            let mut worst_cam: f64 = 0.0;
            let mut worst_tone: f64 = 0.0;
            for (i, want) in expected.iter().enumerate() {
                let (scr, cam, tone) = (screen_on[i], camera_on[i], tone_on[i]);
                ensure!(
                    (scr - want).abs() <= frame_ms + 0.5,
                    "{name}: flash {i} at {scr:.1} ms, edit puts it at {want:.1} ms"
                );
                worst_cam = worst_cam.max((cam - scr).abs());
                worst_tone = worst_tone.max((tone - scr).abs());
            }
            eprintln!(
                "{name}: camera vs screen worst {worst_cam:.1} ms, tone vs screen worst {worst_tone:.1} ms"
            );
            ensure!(
                worst_cam <= frame_ms + 0.5,
                "{name}: camera off by {worst_cam:.1} ms"
            );
            ensure!(
                worst_tone <= frame_ms + 0.5,
                "{name}: tone off by {worst_tone:.1} ms"
            );
        }

        proj.camera_sync = None;
        let legacy = dir.0.join("legacy.mp4");
        let never = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let opts = reaper_core::ExportOptions {
            preset: reaper_core::ExportPreset::Share,
            fps: 30,
            max_height: None,
            max_size_mb: None,
            output_name: None,
            canvas_height: None,
            video_bitrate: None,
            watermark: None,
        };
        reaper_core::export::render_with_ffmpeg(&proj, &opts, &legacy, &never)
            .map_err(anyhow::Error::msg)?;
        let thumbs = thumbnails(&legacy)?;
        let series = |c: usize| thumbs.iter().map(|t| f64::from(t[c])).collect::<Vec<_>>();
        let screen_on = onsets(&series(screen_cell), frame_ms, 150.0, 6);
        let camera_on = onsets(&series(camera_cell), frame_ms, 150.0, 6);
        let aligned = screen_on
            .iter()
            .filter(|s| camera_on.iter().any(|c| (c - *s).abs() <= frame_ms + 0.5))
            .count();
        eprintln!(
            "screen clock (no sync): {aligned} of {} flashes aligned",
            screen_on.len()
        );
        ensure!(aligned == 0, "the screen clock should miss every flash");
        Ok(())
    }
}
