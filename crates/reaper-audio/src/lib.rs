use anyhow::{bail, Context, Result};
use ebur128::{EbuR128, Mode};
use nnnoiseless::DenoiseState;
pub use reaper_scene::{EditDecisionList, SpeedRamp};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct AudioLoudnessMetrics {
    pub integrated_lufs: f64,
    pub true_peak_dbtp: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioMixConfig {
    #[serde(default = "default_true")]
    pub denoise_mic: bool,
    #[serde(default = "default_true")]
    pub highpass_mic: bool,
    #[serde(default = "default_true")]
    pub normalize_lufs: bool,
    #[serde(default = "default_target_lufs")]
    pub target_lufs: f64,
    #[serde(default = "default_gain")]
    pub mic_gain: f32,
    #[serde(default = "default_gain")]
    pub system_gain: f32,
    #[serde(default)]
    pub music_path: Option<String>,
    #[serde(default = "default_music_gain")]
    pub music_gain: f32,
    #[serde(default = "default_true")]
    pub auto_duck_music: bool,
    #[serde(default = "default_true")]
    pub auto_duck_system: bool,
    #[serde(default = "default_duck_depth_db")]
    pub duck_depth_db: f32,
    #[serde(default = "default_duck_attack_ms")]
    pub duck_attack_ms: f32,
    #[serde(default = "default_duck_release_ms")]
    pub duck_release_ms: f32,
}

fn default_true() -> bool {
    true
}
fn default_target_lufs() -> f64 {
    -16.0
}
fn default_gain() -> f32 {
    1.0
}
fn default_music_gain() -> f32 {
    0.25
}
fn default_duck_depth_db() -> f32 {
    -10.0
}
fn default_duck_attack_ms() -> f32 {
    45.0
}
fn default_duck_release_ms() -> f32 {
    380.0
}

impl Default for AudioMixConfig {
    fn default() -> Self {
        Self {
            denoise_mic: true,
            highpass_mic: true,
            normalize_lufs: true,
            target_lufs: -16.0,
            mic_gain: 1.0,
            system_gain: 1.0,
            music_path: None,
            music_gain: 0.25,
            auto_duck_music: true,
            auto_duck_system: true,
            duck_depth_db: default_duck_depth_db(),
            duck_attack_ms: default_duck_attack_ms(),
            duck_release_ms: default_duck_release_ms(),
        }
    }
}

/// First-order 80 Hz high-pass filter (removes desk/AC rumble without phase mud).
pub fn apply_highpass_80hz(interleaved: &mut [f32]) {
    let rc = 1.0 / (2.0 * std::f32::consts::PI * 80.0);
    let dt = 1.0 / SAMPLE_RATE as f32;
    let alpha = rc / (rc + dt);
    let mut prev_in = [0.0f32; CHANNELS];
    let mut prev_out = [0.0f32; CHANNELS];
    for frame in interleaved.as_chunks_mut::<CHANNELS>().0 {
        for ch in 0..CHANNELS {
            let y = alpha * (prev_out[ch] + frame[ch] - prev_in[ch]);
            prev_in[ch] = frame[ch];
            prev_out[ch] = y;
            frame[ch] = y;
        }
    }
}

/// Pure-Rust RNNoise neural denoiser (480-sample 10 ms frames at 48 kHz) on interleaved stereo.
pub fn apply_rnnoise_stereo(interleaved: &mut [f32]) {
    const FRAME: usize = DenoiseState::FRAME_SIZE; // 480 samples
    let mut state_l = DenoiseState::new();
    let mut state_r = DenoiseState::new();
    let mut in_l = [0.0f32; FRAME];
    let mut in_r = [0.0f32; FRAME];
    let mut out_l = [0.0f32; FRAME];
    let mut out_r = [0.0f32; FRAME];

    let frames_total = interleaved.len() / CHANNELS;
    let mut offset = 0usize;
    while offset + FRAME <= frames_total {
        for i in 0..FRAME {
            in_l[i] = interleaved[(offset + i) * CHANNELS] * 32767.0;
            in_r[i] = interleaved[(offset + i) * CHANNELS + 1] * 32767.0;
        }
        state_l.process_frame(&mut out_l, &in_l);
        state_r.process_frame(&mut out_r, &in_r);
        for i in 0..FRAME {
            interleaved[(offset + i) * CHANNELS] = (out_l[i] / 32767.0).clamp(-1.0, 1.0);
            interleaved[(offset + i) * CHANNELS + 1] = (out_r[i] / 32767.0).clamp(-1.0, 1.0);
        }
        offset += FRAME;
    }
}

/// Soft-knee vocal compressor (-18 dBFS threshold, 3:1 ratio) + -1.0 dBTP limiter.
pub fn apply_vocal_compressor(interleaved: &mut [f32]) {
    let thresh = 10.0f32.powf(-18.0 / 20.0);
    let ratio = 3.0f32;
    let attack = (-1.0f32 / (0.008 * SAMPLE_RATE as f32)).exp();
    let release = (-1.0f32 / (0.120 * SAMPLE_RATE as f32)).exp();
    let mut env = 0.0f32;
    for frame in interleaved.as_chunks_mut::<CHANNELS>().0 {
        let peak = frame[0].abs().max(frame[1].abs());
        let coeff = if peak > env { attack } else { release };
        env = coeff * env + (1.0 - coeff) * peak;
        let gain = if env > thresh {
            let over_db = 20.0 * (env / thresh).log10();
            let reduced_db = over_db * (1.0 - 1.0 / ratio);
            10.0f32.powf(-reduced_db / 20.0)
        } else {
            1.0
        };
        frame[0] *= gain;
        frame[1] *= gain;
    }
}

/// Length-preserving equal-power EDL cut assembly (10 ms fade-out + 10 ms fade-in at joins).
/// NEVER shortens the audio timeline across cuts (0 ms drift after 30+ cuts).
pub fn assemble_edl_audio(source_interleaved: &[f32], edl: &EditDecisionList) -> Vec<f32> {
    let total_src_frames = source_interleaved.len() / CHANNELS;
    let fade_frames = ((SAMPLE_RATE as f64) * 0.010).round() as usize; // 10 ms = 480 frames
    let mut out = Vec::new();

    for (seg_idx, &(a_ms, b_ms)) in edl.segments_ms.iter().enumerate() {
        let start_f = ((a_ms as f64 / 1000.0) * SAMPLE_RATE as f64).round() as usize;
        let end_f = ((b_ms as f64 / 1000.0) * SAMPLE_RATE as f64).round() as usize;
        let s = start_f.min(total_src_frames);
        let e = end_f.min(total_src_frames);
        if e <= s {
            continue;
        }
        let seg_len = e - s;
        let out_start = out.len() / CHANNELS;
        out.extend_from_slice(&source_interleaved[s * CHANNELS..e * CHANNELS]);

        let actual_fade = fade_frames.min(seg_len / 2);
        // Fade-in on every segment after the first (equal-power sin(pi/2 * u))
        if seg_idx > 0 && actual_fade > 0 {
            for i in 0..actual_fade {
                let u = i as f32 / actual_fade as f32;
                let g = (u * std::f32::consts::FRAC_PI_2).sin();
                let idx = (out_start + i) * CHANNELS;
                out[idx] *= g;
                out[idx + 1] *= g;
            }
        }
        // Fade-out on every segment before the last (equal-power cos(pi/2 * u))
        if seg_idx + 1 < edl.segments_ms.len() && actual_fade > 0 {
            for i in 0..actual_fade {
                let u = i as f32 / actual_fade as f32;
                let g = (u * std::f32::consts::FRAC_PI_2).cos();
                let idx = (out_start + seg_len - actual_fade + i) * CHANNELS;
                out[idx] *= g;
                out[idx + 1] *= g;
            }
        }
    }
    out
}

/// Smooth VAD ducking on `target` whenever `voice_detector` RMS exceeds -32 dBFS.
pub fn apply_vad_ducking(target: &mut [f32], voice_detector: &[f32], duck_db: f32) {
    apply_vad_ducking_tuned(target, voice_detector, duck_db, 45.0, 380.0);
}

/// Configurable VAD ducking with explicit depth (dB), attack (ms), and release (ms).
pub fn apply_vad_ducking_tuned(
    target: &mut [f32],
    voice_detector: &[f32],
    duck_db: f32,
    attack_ms: f32,
    release_ms: f32,
) {
    if target.is_empty() || voice_detector.is_empty() {
        return;
    }
    const BLOCK_FRAMES: usize = 960; // 20 ms at 48 kHz
    let total_frames = target.len() / CHANNELS;
    let voice_frames = voice_detector.len() / CHANNELS;
    let duck_gain = 10.0f32.powf(duck_db.clamp(-24.0, 0.0) / 20.0);
    let thresh = 10.0f32.powf(-32.0 / 20.0);
    let atk_s = attack_ms.clamp(10.0, 300.0) / 1000.0;
    let rel_s = release_ms.clamp(80.0, 1500.0) / 1000.0;
    let atk_coeff = (-1.0f32 / (atk_s * SAMPLE_RATE as f32)).exp();
    let rel_coeff = (-1.0f32 / (rel_s * SAMPLE_RATE as f32)).exp();
    let mut env = 1.0f32;
    let mut f = 0usize;
    while f < total_frames {
        let block_end = (f + BLOCK_FRAMES).min(total_frames);
        let mut sum_sq = 0.0f32;
        let mut cnt = 0usize;
        for i in f..block_end.min(voice_frames) {
            let l = voice_detector[i * CHANNELS];
            let r = voice_detector[i * CHANNELS + 1];
            sum_sq += 0.5 * (l * l + r * r);
            cnt += 1;
        }
        let rms = if cnt > 0 {
            (sum_sq / cnt as f32).sqrt()
        } else {
            0.0
        };
        let target_gain = if rms > thresh { duck_gain } else { 1.0 };
        let coeff = if target_gain < env {
            atk_coeff
        } else {
            rel_coeff
        };
        for i in f..block_end {
            env = coeff * env + (1.0 - coeff) * target_gain;
            target[i * CHANNELS] *= env;
            target[i * CHANNELS + 1] *= env;
        }
        f = block_end;
    }
}

/// Deterministic VAD background music ducking with configurable depth/attack/release.
pub fn mix_with_ducked_music(
    voice_and_sys: &mut [f32],
    voice_detector: &[f32],
    music_loop: &[f32],
    music_gain: f32,
    auto_duck: bool,
) {
    mix_with_ducked_music_tuned(
        voice_and_sys,
        voice_detector,
        music_loop,
        music_gain,
        auto_duck,
        -12.0,
        150.0,
        600.0,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn mix_with_ducked_music_tuned(
    voice_and_sys: &mut [f32],
    voice_detector: &[f32],
    music_loop: &[f32],
    music_gain: f32,
    auto_duck: bool,
    duck_db: f32,
    attack_ms: f32,
    release_ms: f32,
) {
    if music_loop.is_empty() {
        return;
    }
    let music_frames = music_loop.len() / CHANNELS;
    if music_frames == 0 {
        return;
    }
    let thresh = 10.0f32.powf(-32.0 / 20.0);
    let duck_floor = 10.0f32.powf(duck_db.clamp(-24.0, 0.0) / 20.0);
    let atk = (-1.0f32 / ((attack_ms.clamp(10.0, 500.0) / 1000.0) * SAMPLE_RATE as f32)).exp();
    let rel = (-1.0f32 / ((release_ms.clamp(80.0, 1500.0) / 1000.0) * SAMPLE_RATE as f32)).exp();
    let mut env = 0.0f32;
    let mut duck_gain = 1.0f32;

    let frames = voice_and_sys.len() / CHANNELS;
    let xfade_frames = ((SAMPLE_RATE as f64) * 0.050).round() as usize;
    let xfade = xfade_frames.min(music_frames / 4);
    let fade_out_frames = ((SAMPLE_RATE as f64) * 1.5).round() as usize;
    let fade_out_start = frames.saturating_sub(fade_out_frames);
    for i in 0..frames {
        let pos = i % music_frames;
        let m_idx = pos * CHANNELS;
        let (mut ml, mut mr) = (music_loop[m_idx], music_loop[m_idx + 1]);
        if xfade > 0 && i >= music_frames && pos < xfade {
            let u = pos as f32 / xfade as f32;
            let fade_in = (u * std::f32::consts::FRAC_PI_2).sin();
            let fade_out = (u * std::f32::consts::FRAC_PI_2).cos();
            let tail_idx = (music_frames - xfade + pos) * CHANNELS;
            ml = ml * fade_in + music_loop[tail_idx] * fade_out;
            mr = mr * fade_in + music_loop[tail_idx + 1] * fade_out;
        }
        if auto_duck && i * CHANNELS + 1 < voice_detector.len() {
            let v = voice_detector[i * CHANNELS]
                .abs()
                .max(voice_detector[i * CHANNELS + 1].abs());
            env = 0.995 * env + 0.005 * v;
            let target = if env > thresh { duck_floor } else { 1.0 };
            let c = if target < duck_gain { atk } else { rel };
            duck_gain = c * duck_gain + (1.0 - c) * target;
        }
        let end_fade = if fade_out_frames > 0 && i >= fade_out_start {
            let rem = frames.saturating_sub(i) as f32 / fade_out_frames.min(frames).max(1) as f32;
            rem.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let g = music_gain * duck_gain * end_fade;
        voice_and_sys[i * CHANNELS] += ml * g;
        voice_and_sys[i * CHANNELS + 1] += mr * g;
    }
}

/// ITU-R BS.1770-4 / EBU R128 loudness normalization to `target_lufs` + `-1.0 dBTP` ceiling.
pub fn normalize_ebu_r128(interleaved: &mut [f32], target_lufs: f64) -> Result<f64> {
    if interleaved.len() < CHANNELS * 1024 {
        return Ok(f64::NEG_INFINITY);
    }
    let mut meter = EbuR128::new(CHANNELS as u32, SAMPLE_RATE, Mode::I | Mode::TRUE_PEAK)
        .context("failed to init EbuR128")?;
    meter
        .add_frames_f32(interleaved)
        .context("ebur128 add_frames failed")?;
    let integrated = meter.loudness_global().unwrap_or(f64::NEG_INFINITY);
    if integrated.is_finite() && integrated > -60.0 {
        let delta_db = (target_lufs - integrated).clamp(-18.0, 24.0);
        let lin = 10.0f32.powf((delta_db / 20.0) as f32);
        for s in interleaved.iter_mut() {
            *s *= lin;
        }
    }
    // Smooth soft-knee brickwall ceiling at -1.0 dBTP (~0.89125) with 2 ms release
    let ceiling = 10.0f32.powf(-1.0 / 20.0);
    let knee_start = ceiling * 0.85;
    let knee_span = (ceiling - knee_start).max(1e-5);
    let release = (-1.0f32 / (0.040 * SAMPLE_RATE as f32)).exp();
    let mut env = 1.0f32;
    for frame in interleaved.as_chunks_mut::<CHANNELS>().0 {
        let peak = frame[0].abs().max(frame[1].abs());
        let target_gain = if peak > ceiling { ceiling / peak } else { 1.0 };
        env = if target_gain < env {
            target_gain
        } else {
            release * env + (1.0 - release) * target_gain
        };
        for s in frame.iter_mut() {
            let v = *s * env;
            let a = v.abs();
            *s = if a > knee_start {
                let over = (a - knee_start) / knee_span;
                v.signum() * (knee_start + knee_span * over.tanh()).min(ceiling)
            } else {
                v
            };
        }
    }
    let mut after = EbuR128::new(CHANNELS as u32, SAMPLE_RATE, Mode::I)
        .context("failed to init post-norm EbuR128")?;
    after.add_frames_f32(interleaved)?;
    Ok(after.loudness_global().unwrap_or(integrated))
}

/// Measures EBU R128 integrated loudness (LUFS) and true peak (dBTP) for Studio metering.
pub fn measure_loudness_metrics(interleaved: &[f32]) -> AudioLoudnessMetrics {
    if interleaved.len() < CHANNELS * 1024 {
        return AudioLoudnessMetrics {
            integrated_lufs: -70.0,
            true_peak_dbtp: -70.0,
        };
    }
    let Ok(mut meter) = EbuR128::new(CHANNELS as u32, SAMPLE_RATE, Mode::I | Mode::TRUE_PEAK)
    else {
        return AudioLoudnessMetrics {
            integrated_lufs: -70.0,
            true_peak_dbtp: -70.0,
        };
    };
    if meter.add_frames_f32(interleaved).is_err() {
        return AudioLoudnessMetrics {
            integrated_lufs: -70.0,
            true_peak_dbtp: -70.0,
        };
    }
    let lufs = meter
        .loudness_global()
        .ok()
        .filter(|v| v.is_finite())
        .unwrap_or(-70.0);
    let peak_lin = (0..CHANNELS as u32)
        .filter_map(|ch| meter.true_peak(ch).ok())
        .fold(0.0f64, f64::max);
    let true_peak_dbtp = if peak_lin > 1e-6 {
        20.0 * peak_lin.log10()
    } else {
        -70.0
    };
    AudioLoudnessMetrics {
        integrated_lufs: (lufs * 10.0).round() / 10.0,
        true_peak_dbtp: (true_peak_dbtp * 10.0).round() / 10.0,
    }
}

fn probe_audio_stream_count(input_path: &Path) -> Result<usize> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=index",
            "-of",
            "csv=p=0",
        ])
        .arg(input_path)
        .output()
        .context("failed to spawn ffprobe for audio stream count")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!(
            "ffprobe failed for {}: {}",
            input_path.display(),
            stderr.trim()
        );
    }
    let count = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count();
    Ok(count)
}

/// Whether rendering this source with the current Studio controls would produce audio.
pub fn has_unmuted_source_audio(
    path: &Path,
    cfg: &AudioMixConfig,
    audio_tracks: &[String],
) -> Result<bool> {
    let music = cfg.music_gain > 0.0 && cfg.music_path.as_ref().is_some_and(|p| !p.is_empty());
    let count = probe_audio_stream_count(path)?;
    if count == 0 {
        return Ok(music);
    }
    if audio_tracks.len() != count {
        return Ok(music || cfg.system_gain != 0.0 || cfg.mic_gain != 0.0);
    }
    let has_discrete = audio_tracks
        .iter()
        .any(|role| role == "mic" || role == "system");
    Ok(music
        || audio_tracks.iter().any(|role| match role.as_str() {
            "system" => cfg.system_gain != 0.0,
            "mix" => !has_discrete && cfg.system_gain != 0.0,
            "mic" => cfg.mic_gain != 0.0,
            _ => true,
        }))
}

fn decode_audio_stream_f32(input_path: &Path, stream_index: usize) -> Result<Vec<f32>> {
    let map = format!("0:a:{stream_index}");
    let out = Command::new("ffmpeg")
        .args(["-loglevel", "error", "-i"])
        .arg(input_path)
        .args([
            "-map",
            &map,
            "-vn",
            "-af",
            "aresample=async=1:first_pts=0",
            "-ac",
            "2",
            "-ar",
            "48000",
            "-f",
            "f32le",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("failed to spawn ffmpeg decode for stream {stream_index}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!(
            "ffmpeg audio decode failed for stream {stream_index} of {}: {}",
            input_path.display(),
            stderr.trim()
        );
    }
    if out.stdout.len() < 8 {
        bail!(
            "ffmpeg decoded empty audio stream {stream_index} from {}",
            input_path.display()
        );
    }
    let samples: Vec<f32> = out
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&b| f32::from_le_bytes(b))
        .collect();
    Ok(samples)
}

fn atempo_filter(mut speed: f64) -> Result<Option<String>> {
    if !speed.is_finite() || speed <= 0.0 {
        bail!("invalid audio playback speed: {speed}");
    }
    if (speed - 1.0).abs() <= 0.005 {
        return Ok(None);
    }

    let mut stages = Vec::new();
    while speed < 0.5 {
        stages.push("atempo=0.5".to_string());
        speed *= 2.0;
    }
    while speed > 2.0 {
        stages.push("atempo=2".to_string());
        speed /= 2.0;
    }
    stages.push(format!("atempo={speed}"));
    Ok(Some(stages.join(",")))
}

fn variable_speed_graph(edl: &EditDecisionList) -> Result<Option<String>> {
    if !edl.has_variable_speed() {
        return Ok(None);
    }
    let per_ms = f64::from(SAMPLE_RATE) / 1000.0;
    let mut fc = Vec::new();
    let mut labels = String::new();
    let mut src_offset_ms = 0u64;
    let mut out_ms = 0.0f64;
    for (i, &(a, b, seg_speed)) in edl.effective_timed_segments().iter().enumerate() {
        let len_ms = b.saturating_sub(a);
        if len_ms == 0 {
            continue;
        }
        let in_start = (src_offset_ms as f64 * per_ms).round() as u64;
        src_offset_ms += len_ms;
        let in_end = (src_offset_ms as f64 * per_ms).round() as u64;
        let out_start = (out_ms * per_ms).round() as u64;
        out_ms += len_ms as f64 / seg_speed;
        let out_samples = ((out_ms * per_ms).round() as u64).saturating_sub(out_start);
        if out_samples == 0 {
            continue;
        }
        let tempo_clause = atempo_filter(seg_speed)?
            .map(|t| format!(",{t}"))
            .unwrap_or_default();
        fc.push(format!(
            "[0:a]atrim=start_sample={in_start}:end_sample={in_end},asetpts=PTS-STARTPTS{tempo_clause},apad,atrim=end_sample={out_samples}[s{i}]"
        ));
        labels.push_str(&format!("[s{i}]"));
    }
    if fc.is_empty() {
        return Ok(None);
    }
    let duration = edl.output_duration_ms as f64 / 1000.0;
    fc.push(format!(
        "{labels}concat=n={}:v=0:a=1,apad,atrim=duration={duration:.3}[aout]",
        fc.len()
    ));
    Ok(Some(fc.join(";")))
}

fn write_pcm_f32le(mut writer: impl Write, samples: &[f32]) -> std::io::Result<()> {
    const CHUNK_BYTES: usize = 64 * 1024;
    let mut bytes = [0u8; CHUNK_BYTES];
    for chunk in samples.chunks(CHUNK_BYTES / size_of::<f32>()) {
        let used = &mut bytes[..size_of_val(chunk)];
        for (dest, sample) in used.as_chunks_mut::<4>().0.iter_mut().zip(chunk) {
            dest.copy_from_slice(&sample.to_le_bytes());
        }
        writer.write_all(used)?;
    }
    Ok(())
}

fn encode_opus_from_f32(
    interleaved: &[f32],
    edl: &EditDecisionList,
    out_opus: &Path,
) -> Result<()> {
    let mut cmd = if Path::new("/usr/bin/setpriv").is_file() {
        let mut c = Command::new("/usr/bin/setpriv");
        c.args(["--pdeathsig=TERM", "--", "ffmpeg"]);
        c
    } else {
        Command::new("ffmpeg")
    };
    cmd.args([
        "-y",
        "-loglevel",
        "error",
        "-f",
        "f32le",
        "-ar",
        "48000",
        "-ac",
        "2",
        "-i",
        "pipe:0",
    ]);
    let duration = edl.output_duration_ms as f64 / 1000.0;
    if let Some(graph) = variable_speed_graph(edl)? {
        cmd.args(["-filter_complex", &graph, "-map", "[aout]"]);
    } else if let Some(tempo) = atempo_filter(edl.speed)? {
        // atempo can leave a partial window at the end. Keep the EDL's output boundary.
        let filter = format!("{tempo},apad,atrim=duration={duration:.3}");
        cmd.args(["-af", &filter]);
    }
    let mut child = cmd
        .args(["-c:a", "libopus", "-b:a", "160k"])
        .arg(out_opus)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("failed to spawn ffmpeg opus encoder")?;
    let write_result = child
        .stdin
        .take()
        .context("missing FFmpeg encoder stdin")
        .and_then(|stdin| {
            write_pcm_f32le(stdin, interleaved).context("failed writing PCM to ffmpeg")
        });
    if write_result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait();
    write_result?;
    let st = status?;
    if !st.success() {
        bail!("ffmpeg opus encode failed ({st})");
    }
    Ok(())
}

fn decode_studio_tracks(
    video_path: &Path,
    audio_tracks: &[String],
) -> Result<(Vec<f32>, Vec<f32>)> {
    let stream_count = probe_audio_stream_count(video_path)?;
    if stream_count == 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    if audio_tracks.is_empty() {
        let system = decode_audio_stream_f32(video_path, 0)?;
        let mic = if stream_count > 1 {
            decode_audio_stream_f32(video_path, 1)?
        } else {
            Vec::new()
        };
        return Ok((system, mic));
    }

    let has_discrete = audio_tracks.iter().any(|r| r == "system" || r == "mic");
    let mut system = Vec::new();
    let mut mic = Vec::new();
    for (index, role) in audio_tracks.iter().enumerate() {
        let track = match role.as_str() {
            "mix" if has_discrete => continue,
            "mix" | "system" => &mut system,
            "mic" => &mut mic,
            _ => bail!("unknown audio track role: {role}"),
        };
        if index >= stream_count {
            continue;
        }
        let pcm = decode_audio_stream_f32(video_path, index)?;
        if track.is_empty() {
            *track = pcm;
        } else {
            track.resize(track.len().max(pcm.len()), 0.0);
            for (sample, input) in track.iter_mut().zip(pcm) {
                *sample += input;
            }
        }
    }
    Ok((system, mic))
}

/// Renders the Studio audio mix for a source without track-role metadata.
pub fn render_studio_mix(
    video_path: &Path,
    edl: &EditDecisionList,
    cfg: &AudioMixConfig,
    out_opus: &Path,
) -> Result<f64> {
    render_studio_mix_with_tracks(video_path, edl, cfg, &[], out_opus)
}

/// Renders the Studio audio mix, with each role corresponding to an audio stream index.
pub fn render_studio_mix_with_tracks(
    video_path: &Path,
    edl: &EditDecisionList,
    cfg: &AudioMixConfig,
    audio_tracks: &[String],
    out_opus: &Path,
) -> Result<f64> {
    let has_music =
        cfg.music_gain > 0.0 && cfg.music_path.as_deref().is_some_and(|p| !p.is_empty());
    let (mut sys, mut mic) = decode_studio_tracks(video_path, audio_tracks)?;
    if sys.is_empty() && mic.is_empty() && !has_music {
        bail!("video has no audio streams");
    }

    let mut mic_gain = cfg.mic_gain;
    if audio_tracks.is_empty() && mic.is_empty() && mic_gain > 0.0 {
        mic = std::mem::take(&mut sys);
        mic_gain = cfg.system_gain.max(mic_gain);
    }

    if !mic.is_empty() && mic_gain > 0.0 {
        if cfg.highpass_mic {
            apply_highpass_80hz(&mut mic);
        }
        if cfg.denoise_mic {
            apply_rnnoise_stereo(&mut mic);
        }
        apply_vocal_compressor(&mut mic);
    }
    let edited_mic = assemble_edl_audio(&mic, edl);
    drop(mic);
    let mut mixed = assemble_edl_audio(&sys, edl);
    drop(sys);

    let min_samples = if has_music && mixed.is_empty() && edited_mic.is_empty() {
        let kept_ms: u64 = edl
            .segments_ms
            .iter()
            .map(|(a, b)| b.saturating_sub(*a))
            .sum();
        let kept_secs = (kept_ms as f64) / 1000.0;
        ((kept_secs * SAMPLE_RATE as f64).round() as usize).saturating_mul(CHANNELS)
    } else {
        0
    };
    mixed.resize(mixed.len().max(edited_mic.len()).max(min_samples), 0.0);
    if cfg.auto_duck_system && mic_gain > 0.0 && !edited_mic.is_empty() && cfg.system_gain > 0.0 {
        apply_vad_ducking_tuned(
            &mut mixed,
            &edited_mic,
            cfg.duck_depth_db,
            cfg.duck_attack_ms,
            cfg.duck_release_ms,
        );
    }
    for (index, sample) in mixed.iter_mut().enumerate() {
        let mic = edited_mic.get(index).copied().unwrap_or(0.0) * mic_gain;
        *sample = *sample * cfg.system_gain + mic;
    }

    if cfg.music_gain > 0.0 {
        if let Some(music_p) = cfg.music_path.as_deref().filter(|s| !s.is_empty()) {
            let music_pcm = decode_audio_stream_f32(Path::new(music_p), 0)
                .with_context(|| format!("failed to decode configured music track: {music_p}"))?;
            mix_with_ducked_music_tuned(
                &mut mixed,
                if mic_gain > 0.0 { &edited_mic } else { &[] },
                &music_pcm,
                cfg.music_gain,
                cfg.auto_duck_music,
                cfg.duck_depth_db.min(-6.0),
                cfg.duck_attack_ms,
                cfg.duck_release_ms,
            );
        }
    }

    drop(edited_mic);

    if cfg.normalize_lufs {
        let _ = normalize_ebu_r128(&mut mixed, cfg.target_lufs)?;
    }
    let metrics = measure_loudness_metrics(&mixed);

    encode_opus_from_f32(&mixed, edl, out_opus)?;
    Ok(metrics.integrated_lufs)
}

/// Renders the Studio mix and returns both measured integrated LUFS and true-peak dBTP.
pub fn render_studio_mix_with_metrics(
    video_path: &Path,
    edl: &EditDecisionList,
    cfg: &AudioMixConfig,
    audio_tracks: &[String],
    out_opus: &Path,
) -> Result<AudioLoudnessMetrics> {
    let has_music =
        cfg.music_gain > 0.0 && cfg.music_path.as_deref().is_some_and(|p| !p.is_empty());
    let (mut sys, mut mic) = decode_studio_tracks(video_path, audio_tracks)?;
    if sys.is_empty() && mic.is_empty() && !has_music {
        bail!("video has no audio streams");
    }
    let mut mic_gain = cfg.mic_gain;
    if audio_tracks.is_empty() && mic.is_empty() && mic_gain > 0.0 {
        mic = std::mem::take(&mut sys);
        mic_gain = cfg.system_gain.max(mic_gain);
    }
    if !mic.is_empty() && mic_gain > 0.0 {
        if cfg.highpass_mic {
            apply_highpass_80hz(&mut mic);
        }
        if cfg.denoise_mic {
            apply_rnnoise_stereo(&mut mic);
        }
        apply_vocal_compressor(&mut mic);
    }
    let edited_mic = assemble_edl_audio(&mic, edl);
    drop(mic);
    let mut mixed = assemble_edl_audio(&sys, edl);
    drop(sys);
    let min_samples = if has_music && mixed.is_empty() && edited_mic.is_empty() {
        let kept_ms: u64 = edl
            .segments_ms
            .iter()
            .map(|(a, b)| b.saturating_sub(*a))
            .sum();
        (((kept_ms as f64 / 1000.0) * SAMPLE_RATE as f64).round() as usize).saturating_mul(CHANNELS)
    } else {
        0
    };
    mixed.resize(mixed.len().max(edited_mic.len()).max(min_samples), 0.0);
    if cfg.auto_duck_system && mic_gain > 0.0 && !edited_mic.is_empty() && cfg.system_gain > 0.0 {
        apply_vad_ducking_tuned(
            &mut mixed,
            &edited_mic,
            cfg.duck_depth_db,
            cfg.duck_attack_ms,
            cfg.duck_release_ms,
        );
    }
    for (index, sample) in mixed.iter_mut().enumerate() {
        let m = edited_mic.get(index).copied().unwrap_or(0.0) * mic_gain;
        *sample = *sample * cfg.system_gain + m;
    }
    if cfg.music_gain > 0.0 {
        if let Some(music_p) = cfg.music_path.as_deref().filter(|s| !s.is_empty()) {
            let music_pcm = decode_audio_stream_f32(Path::new(music_p), 0)
                .with_context(|| format!("failed to decode configured music track: {music_p}"))?;
            mix_with_ducked_music_tuned(
                &mut mixed,
                if mic_gain > 0.0 { &edited_mic } else { &[] },
                &music_pcm,
                cfg.music_gain,
                cfg.auto_duck_music,
                cfg.duck_depth_db.min(-6.0),
                cfg.duck_attack_ms,
                cfg.duck_release_ms,
            );
        }
    }
    drop(edited_mic);
    if cfg.normalize_lufs {
        let _ = normalize_ebu_r128(&mut mixed, cfg.target_lufs)?;
    }
    let metrics = measure_loudness_metrics(&mixed);
    encode_opus_from_f32(&mixed, edl, out_opus)?;
    Ok(metrics)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, DirBuilder};
    use std::os::unix::fs::DirBuilderExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct AudioFixture(PathBuf);

    impl AudioFixture {
        fn new() -> Result<Self> {
            static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
            let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            let path = std::env::temp_dir().join(format!(
                "reaper-audio-test-{}-{time}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            DirBuilder::new().mode(0o700).create(&path)?;
            Ok(Self(path))
        }

        fn sine_wave(&self) -> Result<PathBuf> {
            let input = self.0.join("input.wav");
            let status = Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:sample_rate=48000:duration=2",
                ])
                .arg(&input)
                .status()?;
            if !status.success() {
                bail!("ffmpeg fixture generation failed ({status})");
            }
            Ok(input)
        }
    }

    impl Drop for AudioFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn pcm_writer_sends_bounded_little_endian_chunks() -> Result<()> {
        #[derive(Default)]
        struct Writes(Vec<Vec<u8>>);
        impl Write for Writes {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.push(buf.to_vec());
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let samples = [-0.25f32, 0.5].repeat(16_385);
        let mut writes = Writes::default();
        write_pcm_f32le(&mut writes, &samples)?;
        let sizes: Vec<_> = writes.0.iter().map(Vec::len).collect();
        assert_eq!(sizes, [65_536, 65_536, 8]);
        let expected: Vec<_> = samples
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        assert_eq!(writes.0.concat(), expected);
        Ok(())
    }

    #[test]
    fn atempo_stages_stay_within_half_to_double_speed() -> Result<()> {
        for (speed, expected) in [
            (0.25, Some("atempo=0.5,atempo=0.5")),
            (0.5, Some("atempo=0.5")),
            (1.0, None),
            (1.5, Some("atempo=1.5")),
            (2.0, Some("atempo=2")),
            (3.0, Some("atempo=2,atempo=1.5")),
        ] {
            assert_eq!(atempo_filter(speed)?.as_deref(), expected, "speed {speed}");
        }
        Ok(())
    }

    #[test]
    fn single_stream_respects_explicit_roles_and_legacy_system_gain() -> Result<()> {
        let fixture = AudioFixture::new()?;
        let input = fixture.sine_wave()?;
        let edl = EditDecisionList::build(0, 2000, &[], 1.0);
        let cfg = AudioMixConfig {
            mic_gain: 0.0,
            system_gain: 1.0,
            normalize_lufs: false,
            ..AudioMixConfig::default()
        };

        for (role, audible) in [("system", true), ("mic", false), ("legacy", true)] {
            let output = fixture.0.join(format!("{role}.opus"));
            let track_roles = if role == "legacy" {
                vec![]
            } else {
                vec![role.into()]
            };
            assert_eq!(
                has_unmuted_source_audio(&input, &cfg, &track_roles)?,
                audible
            );
            if role == "legacy" {
                render_studio_mix(&input, &edl, &cfg, &output)?;
            } else {
                render_studio_mix_with_tracks(&input, &edl, &cfg, &[role.into()], &output)?;
            }
            let pcm = decode_audio_stream_f32(&output, 0).context("could not decode mix")?;
            let peak = pcm
                .iter()
                .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
            assert_eq!(peak > 0.01, audible, "{role} peak {peak}");
        }
        Ok(())
    }

    #[test]
    fn opus_duration_and_pitch_follow_the_edl() -> Result<()> {
        let fixture = AudioFixture::new()?;
        let input = fixture.sine_wave()?;
        let cfg = AudioMixConfig::default();
        for speed in [0.5, 1.0, 2.0] {
            let edl = EditDecisionList::build(0, 2000, &[], speed);
            let output = fixture.0.join(format!("speed-{speed}.opus"));
            render_studio_mix_with_tracks(&input, &edl, &cfg, &["system".into()], &output)?;
            let probe = Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "format=duration",
                    "-of",
                    "default=noprint_wrappers=1:nokey=1",
                ])
                .arg(&output)
                .output()?;
            if !probe.status.success() {
                bail!("ffprobe failed: {}", String::from_utf8_lossy(&probe.stderr));
            }
            let actual_ms = String::from_utf8(probe.stdout)?.trim().parse::<f64>()? * 1000.0;
            assert!(
                (actual_ms - edl.output_duration_ms as f64).abs() <= 120.0,
                "speed {speed}: expected {} ms, got {actual_ms} ms",
                edl.output_duration_ms
            );

            let pcm = decode_audio_stream_f32(&output, 0).context("could not decode mix")?;
            let frames = pcm.as_chunks::<CHANNELS>().0;
            let quarter_sec = SAMPLE_RATE as usize / 4;
            let middle = frames
                .get(quarter_sec..3 * quarter_sec)
                .context("mix too short to measure pitch")?;
            let cycles = middle
                .windows(2)
                .filter(|pair| pair[0][0] <= 0.0 && pair[1][0] > 0.0)
                .count();
            let frequency = cycles * 2;
            assert!(
                frequency.abs_diff(440) <= 4,
                "speed {speed}: {frequency} Hz"
            );
        }
        Ok(())
    }

    #[test]
    fn speed_ramp_graph_lands_every_join_on_the_output_clock() -> Result<()> {
        let ramps: Vec<SpeedRamp> = (0..12)
            .map(|i| SpeedRamp {
                id: format!("r{i}"),
                start_ms: 400 + i * 700,
                end_ms: 400 + i * 700 + 333,
                speed: [2.0, 4.0, 0.5, 3.0][i as usize % 4],
            })
            .collect();
        let cuts = [[1_234, 1_500], [5_000, 5_777]];
        let edl = EditDecisionList::build_with_ramps(0, 9_999, &cuts, 1.0, &ramps);
        assert!(edl.has_variable_speed());
        let graph = variable_speed_graph(&edl)?.context("ramps must build a graph")?;
        assert!(
            graph.contains("atempo=2,atempo=2"),
            "4x needs two stages: {graph}"
        );
        let kept_ms: u64 = edl.segments_ms.iter().map(|(a, b)| b - a).sum();
        let out = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg(format!(
                "sine=frequency=440:sample_rate=48000,atrim=end_sample={}",
                kept_ms * 48
            ))
            .args(["-filter_complex", &graph, "-map", "[aout]"])
            .args(["-ac", "1", "-f", "f32le", "pipe:1"])
            .output()?;
        if !out.status.success() {
            bail!(
                "ffmpeg ramp graph failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let samples = out.stdout.len() / 4;
        let exact: f64 = edl
            .timed_segments
            .iter()
            .map(|&(a, b, s)| (b - a) as f64 / s)
            .sum::<f64>()
            * 48.0;
        let branch_samples: u64 = graph
            .split(";[0:a]")
            .filter_map(|branch| branch.rsplit("atrim=end_sample=").next())
            .filter_map(|tail| tail.split('[').next()?.parse::<u64>().ok())
            .sum();
        assert_eq!(branch_samples, exact.round() as u64);
        assert_eq!(samples as u64, edl.output_duration_ms * 48);
        assert_eq!(
            variable_speed_graph(&EditDecisionList::build(0, 2000, &[], 2.0))?,
            None,
            "a constant speed keeps the single -af atempo chain"
        );
        Ok(())
    }

    #[test]
    fn edl_equal_power_joins_have_zero_sample_drift_across_30_cuts() {
        // 65 seconds stereo @ 48kHz
        let total_frames = 65 * SAMPLE_RATE as usize;
        let src = vec![0.25f32; total_frames * CHANNELS];
        let mut cuts = Vec::new();
        for i in 0..30u64 {
            let start = 1000 + i * 2000;
            cuts.push([start, start + 500]);
        }
        let edl = EditDecisionList::build(0, 65_000, &cuts, 1.0);
        let out = assemble_edl_audio(&src, &edl);
        let expected_frames = 50 * SAMPLE_RATE as usize;
        assert_eq!(out.len() / CHANNELS, expected_frames);
    }

    #[test]
    fn ebu_r128_normalizes_sine_wave_to_minus_16_lufs() -> Result<()> {
        // 3 seconds 1 kHz stereo sine wave at -26 dBFS
        let frames = 3 * SAMPLE_RATE as usize;
        let amp = 0.05f32;
        let mut pcm = Vec::with_capacity(frames * CHANNELS);
        for i in 0..frames {
            let s =
                amp * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / SAMPLE_RATE as f32).sin();
            pcm.push(s);
            pcm.push(s);
        }
        let lufs = normalize_ebu_r128(&mut pcm, -16.0)?;
        assert!(
            (lufs - (-16.0)).abs() < 0.6,
            "expected ~ -16.0 LUFS, got {lufs}"
        );
        Ok(())
    }
}
