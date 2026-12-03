use anyhow::{bail, Context, Result};
use ebur128::{EbuR128, Mode};
pub use reaper_scene::{EditDecisionList, SpeedRamp};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Seek, Write};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

mod stream;

use stream::{
    BedProducer, Compressor, Denoiser, Ducker, Helper, Highpass, MicChain,
    MusicLoop, OpusEncoder, PcmReader, Track, TrackPipe, VoicePlacer, BLOCK_FRAMES,
};

/// The error a mix stopped by its cancel flag ends with.
pub const MIX_CANCELLED: &str = "audio mix cancelled";

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;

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
    #[serde(default)]
    pub voiceovers: Vec<VoiceOverClip>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub voiceover_mute: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub voiceover_solo: bool,
}

/// How a take's `start_ms` reaches the output clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VoiceOverAnchor {
    /// `start_ms` is a source time mapped through the edit; the take then plays at 1x in output time.
    Output,
}

/// A narration take recorded in the Studio while watching the edited playback.
///
/// `start_ms` anchors it to the source so it moves with edits made before it; from the
/// output time that anchor maps to, the take plays continuously at 1x (cuts and speed never
/// touch it). A take without `anchor` predates this model and stored `duration_ms` as wall
/// time multiplied by the project speed; it is placed the same way.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceOverClip {
    pub id: String,
    pub path: String,
    pub start_ms: u64,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default = "default_gain")]
    pub gain: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<VoiceOverAnchor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take: Option<u32>,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub active: bool,
}

impl VoiceOverClip {
    /// Whether the export hears this take.
    pub fn is_audible(&self) -> bool {
        self.active && self.gain > 0.0 && !self.path.is_empty()
    }
}

impl AudioMixConfig {
    /// Whether any narration reaches the mix, honouring the track mute.
    pub fn narration_audible(&self) -> bool {
        !self.voiceover_mute && self.voiceovers.iter().any(VoiceOverClip::is_audible)
    }
}

fn default_true() -> bool {
    true
}
fn is_true(v: &bool) -> bool {
    *v
}
fn is_false(v: &bool) -> bool {
    !*v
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
            voiceovers: Vec::new(),
            voiceover_mute: false,
            voiceover_solo: false,
        }
    }
}

/// First-order 80 Hz high-pass filter (removes desk/AC rumble without phase mud).
pub fn apply_highpass_80hz(interleaved: &mut [f32]) {
    Highpass::default().process(interleaved);
}

/// Pure-Rust RNNoise neural denoiser (480-sample 10 ms frames at 48 kHz) on interleaved stereo.
pub fn apply_rnnoise_stereo(interleaved: &mut [f32]) {
    Denoiser::new().process_whole_frames(interleaved);
}

/// Soft-knee vocal compressor (-18 dBFS threshold, 3:1 ratio).
pub fn apply_vocal_compressor(interleaved: &mut [f32]) {
    Compressor::default().process(interleaved);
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

/// Deterministic VAD background music ducking (-12 dB when voice RMS > -32 dBFS).
pub fn mix_with_ducked_music(
    voice_and_sys: &mut [f32],
    voice_detector: &[f32],
    music_loop: &[f32],
    music_gain: f32,
    auto_duck: bool,
) {
    if music_loop.len() < CHANNELS {
        return;
    }
    let music: Vec<f32> = music_loop[..music_loop.len() / CHANNELS * CHANNELS]
        .iter()
        .copied()
        .cycle()
        .take(voice_and_sys.len() / CHANNELS * CHANNELS)
        .collect();
    let voice = (auto_duck && voice_detector.len() >= voice_and_sys.len()).then_some(voice_detector);
    Ducker::default().process(voice_and_sys, voice, &music, music_gain);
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
    // Brickwall soft-ceiling at -1.0 dBTP (~0.89125)
    let ceiling = 10.0f32.powf(-1.0 / 20.0);
    for s in interleaved.iter_mut() {
        if s.abs() > ceiling {
            *s = s.signum() * ceiling;
        }
    }
    let mut after = EbuR128::new(CHANNELS as u32, SAMPLE_RATE, Mode::I)
        .context("failed to init post-norm EbuR128")?;
    after.add_frames_f32(interleaved)?;
    Ok(after.loudness_global().unwrap_or(integrated))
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
    let narration = cfg.narration_audible();
    if cfg.voiceover_solo {
        return Ok(narration);
    }
    let music =
        cfg.music_gain > 0.0 && cfg.music_path.as_ref().is_some_and(|p| !p.is_empty()) || narration;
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

#[cfg(test)]
fn decode_audio_stream_f32(input_path: &Path, stream_index: usize) -> Result<Vec<f32>> {
    stream::Decoder::open(input_path, stream_index)?.read_all()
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

pub(crate) fn write_pcm_f32le(mut writer: impl Write, samples: &[f32]) -> std::io::Result<()> {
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

/// Frames on the output clock for an edit, at 48 kHz.
pub fn output_frames(edl: &EditDecisionList) -> usize {
    (edl.output_duration_ms as usize).saturating_mul(SAMPLE_RATE as usize) / 1000
}

/// The ffmpeg filter that takes kept-source time to the output clock, if speed changes it.
fn tempo_filter(edl: &EditDecisionList) -> Result<Option<(&'static str, String)>> {
    if let Some(graph) = variable_speed_graph(edl)? {
        return Ok(Some(("-filter_complex", graph)));
    }
    Ok(atempo_filter(edl.speed)?.map(|tempo| {
        let duration = edl.output_duration_ms as f64 / 1000.0;
        ("-af", format!("{tempo},apad,atrim=duration={duration:.3}"))
    }))
}

/// Which streams of the source make the system and mic tracks, and the mic's gain.
struct Sources {
    system: Vec<usize>,
    mic: Vec<usize>,
    mic_gain: f32,
}

fn plan_sources(video_path: &Path, audio_tracks: &[String], cfg: &AudioMixConfig) -> Result<Sources> {
    let mut sources = Sources {
        system: Vec::new(),
        mic: Vec::new(),
        mic_gain: cfg.mic_gain,
    };
    let stream_count = probe_audio_stream_count(video_path)?;
    if stream_count == 0 {
        return Ok(sources);
    }
    if audio_tracks.is_empty() {
        sources.system.push(0);
        if stream_count > 1 {
            sources.mic.push(1);
        } else if cfg.mic_gain > 0.0 {
            sources.mic = std::mem::take(&mut sources.system);
            sources.mic_gain = cfg.system_gain.max(cfg.mic_gain);
        }
        return Ok(sources);
    }
    let has_discrete = audio_tracks.iter().any(|r| r == "system" || r == "mic");
    for (index, role) in audio_tracks.iter().enumerate() {
        let track = match role.as_str() {
            "mix" if has_discrete => continue,
            "mix" | "system" => &mut sources.system,
            "mic" => &mut sources.mic,
            _ => bail!("unknown audio track role: {role}"),
        };
        if index < stream_count {
            track.push(index);
        }
    }
    Ok(sources)
}

/// Lays the active narration takes on the output clock: each starts where its source anchor
/// lands after cuts and speed, then plays at 1x with its pitch, cleaned like the mic and
/// scaled by its gain. The result is `out_frames` long; a take running past the end is cut.
pub fn place_voiceovers(
    clips: &[VoiceOverClip],
    edl: &EditDecisionList,
    out_frames: usize,
) -> Result<Vec<f32>> {
    let mut out = vec![0.0f32; out_frames * CHANNELS];
    VoicePlacer::new(clips, edl, out_frames).add_into(0, &mut out)?;
    Ok(out)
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
    let never = AtomicBool::new(false);
    render_studio_mix_cancellable(video_path, edl, cfg, audio_tracks, out_opus, &never)
}

/// Renders the Studio audio mix a block at a time and returns its loudness in LUFS. It
/// stops with [`MIX_CANCELLED`] soon after `cancel` is set, and every ffmpeg it started is
/// reaped on the way out.
pub fn render_studio_mix_cancellable(
    video_path: &Path,
    edl: &EditDecisionList,
    cfg: &AudioMixConfig,
    audio_tracks: &[String],
    out_opus: &Path,
    cancel: &AtomicBool,
) -> Result<f64> {
    let scratch = out_opus
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut encoder: Option<OpusEncoder> = None;
    let lufs = mix_pcm(video_path, edl, cfg, audio_tracks, scratch, cancel, &mut |block| {
        let enc = match &mut encoder {
            Some(e) => e,
            None => encoder.insert(OpusEncoder::open(out_opus)?),
        };
        enc.write(block)
    })?;
    match encoder {
        Some(e) => e.finish()?,
        None => OpusEncoder::open(out_opus)?.finish()?,
    }
    Ok(lufs)
}

type Sink<'a> = &'a mut dyn FnMut(&[f32]) -> Result<()>;

/// The finished mix in blocks to `sink`. Loudness takes two passes: the first measures
/// the mix while parking it in an unlinked file in `scratch`, the second reads it back
/// with the gain and the -1 dBTP ceiling applied.
fn mix_pcm(
    video_path: &Path,
    edl: &EditDecisionList,
    cfg: &AudioMixConfig,
    audio_tracks: &[String],
    scratch: &Path,
    cancel: &AtomicBool,
    sink: Sink<'_>,
) -> Result<f64> {
    if !cfg.normalize_lufs {
        mix_blocks(video_path, edl, cfg, audio_tracks, cancel, sink)?;
        return Ok(f64::NEG_INFINITY);
    }
    let mut parked = scratch_file(scratch)?;
    let mut meter =
        EbuR128::new(CHANNELS as u32, SAMPLE_RATE, Mode::I).context("failed to init EbuR128")?;
    let mut frames = 0usize;
    mix_blocks(video_path, edl, cfg, audio_tracks, cancel, &mut |block| {
        meter
            .add_frames_f32(block)
            .context("ebur128 add_frames failed")?;
        frames += block.len() / CHANNELS;
        write_pcm_f32le(&parked, block).context("parking the mix")
    })?;
    parked.rewind()?;
    let measured = frames >= 1024;
    let integrated = meter.loudness_global().unwrap_or(f64::NEG_INFINITY);
    let gain = (measured && integrated.is_finite() && integrated > -60.0).then(|| {
        let delta_db = (cfg.target_lufs - integrated).clamp(-18.0, 24.0);
        10.0f32.powf((delta_db / 20.0) as f32)
    });
    let ceiling = 10.0f32.powf(-1.0 / 20.0);
    let mut after = EbuR128::new(CHANNELS as u32, SAMPLE_RATE, Mode::I)
        .context("failed to init post-norm EbuR128")?;
    let mut reader = PcmReader::new(&parked, CHANNELS);
    let mut block = Vec::with_capacity(BLOCK_FRAMES * CHANNELS);
    loop {
        if cancel.load(Ordering::Relaxed) {
            bail!(MIX_CANCELLED);
        }
        block.clear();
        let n = reader.read(BLOCK_FRAMES, &mut block)?;
        if measured {
            for s in &mut block {
                if let Some(lin) = gain {
                    *s *= lin;
                }
                if s.abs() > ceiling {
                    *s = s.signum() * ceiling;
                }
            }
            after.add_frames_f32(&block)?;
        }
        if !block.is_empty() {
            sink(&block)?;
        }
        if n < BLOCK_FRAMES {
            break;
        }
    }
    if !measured {
        return Ok(f64::NEG_INFINITY);
    }
    Ok(after.loudness_global().unwrap_or(integrated))
}

/// A private file in `dir` with no name, so it is gone when the mix ends however it ends.
fn scratch_file(dir: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = dir.join(format!(
        ".reaper-mix-{}-{}.f32",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("creating the mix scratch file in {}", dir.display()))?;
    std::fs::remove_file(&path)?;
    Ok(file)
}

/// The mix before loudness, in output-clock blocks of at most `BLOCK_FRAMES`.
fn mix_blocks(
    video_path: &Path,
    edl: &EditDecisionList,
    cfg: &AudioMixConfig,
    audio_tracks: &[String],
    cancel: &AtomicBool,
    emit: Sink<'_>,
) -> Result<()> {
    let solo = cfg.voiceover_solo;
    let has_music =
        !solo && cfg.music_gain > 0.0 && cfg.music_path.as_deref().is_some_and(|p| !p.is_empty());
    let sources = if solo {
        Sources {
            system: Vec::new(),
            mic: Vec::new(),
            mic_gain: cfg.mic_gain,
        }
    } else {
        plan_sources(video_path, audio_tracks, cfg)?
    };
    let narrate = cfg.narration_audible();
    if sources.system.is_empty() && sources.mic.is_empty() && !narrate && !has_music {
        bail!("video has no audio streams");
    }
    let mic_gain = sources.mic_gain;
    let system = (!sources.system.is_empty() && cfg.system_gain != 0.0)
        .then(|| Track::open(video_path, &sources.system))
        .transpose()?
        .map(|t| TrackPipe::new(t, None, edl));
    let mic = (!sources.mic.is_empty() && mic_gain > 0.0)
        .then(|| Track::open(video_path, &sources.mic))
        .transpose()?
        .map(|t| {
            let chain = MicChain::new(cfg.highpass_mic, cfg.denoise_mic);
            TrackPipe::new(t, Some(chain), edl)
        });
    let bed = BedProducer {
        duck_on_mic: has_music && cfg.auto_duck_music && mic.is_some(),
        system,
        mic,
        system_gain: cfg.system_gain,
        mic_gain,
    };
    let frames = output_frames(edl);
    let mut out = MixOutput {
        frames,
        channels: bed.channels(),
        narration: narrate.then(|| VoicePlacer::new(&cfg.voiceovers, edl, frames)),
        music: has_music
            .then(|| cfg.music_path.as_deref().map(|p| MusicLoop::new(Path::new(p))))
            .flatten(),
        music_path: cfg.music_path.clone().unwrap_or_default(),
        music_gain: cfg.music_gain,
        duck: has_music && cfg.auto_duck_music,
        ducker: Ducker::default(),
        cancel,
    };
    if bed.is_silent() {
        return out.run(&mut |_, _| Ok(0), emit);
    }
    let Some((flag, graph)) = tempo_filter(edl)? else {
        let mut bed = bed;
        return out.run(&mut |n, block| bed.read(n, block), emit);
    };
    let ch = bed.channels().to_string();
    let mut cmd = stream::ffmpeg_command();
    cmd.args(["-loglevel", "error", "-f", "f32le", "-ar", "48000", "-ac", &ch])
        .args(["-i", "pipe:0", flag, &graph]);
    if flag == "-filter_complex" {
        cmd.args(["-map", "[aout]"]);
    }
    cmd.args(["-ac", &ch, "-ar", "48000", "-f", "f32le", "pipe:1"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    let mut tempo = Helper::spawn(&mut cmd, "ffmpeg tempo pass")?;
    let stdin = tempo.stdin()?;
    let mut reader = PcmReader::new(tempo.stdout()?, bed.channels());
    std::thread::scope(|scope| {
        let feeder = scope.spawn(move || bed.feed(stdin, cancel));
        let mut ended = false;
        let result = out
            .run(
                &mut |n, block| {
                    if ended {
                        return Ok(0);
                    }
                    let got = reader.read(n, block).context("reading the tempo pass")?;
                    ended = got < n;
                    Ok(got)
                },
                emit,
            )
            .and_then(|()| {
                let mut rest = Vec::new();
                while !ended {
                    rest.clear();
                    ended = reader.read(BLOCK_FRAMES, &mut rest)? < BLOCK_FRAMES;
                }
                Ok(())
            });
        if result.is_err() {
            tempo.kill();
        }
        let fed = feeder
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the tempo pass feeder stopped")));
        result?;
        fed?;
        tempo.finish()
    })
}

/// The output clock: bed, narration and ducked music summed block by block.
struct MixOutput<'a> {
    frames: usize,
    channels: usize,
    narration: Option<VoicePlacer<'a>>,
    music: Option<MusicLoop>,
    music_path: String,
    music_gain: f32,
    duck: bool,
    ducker: Ducker,
    cancel: &'a AtomicBool,
}

type BedRead<'a> = &'a mut dyn FnMut(usize, &mut Vec<f32>) -> Result<usize>;

impl MixOutput<'_> {
    fn run(&mut self, read_bed: BedRead<'_>, emit: Sink<'_>) -> Result<()> {
        let mut bed = Vec::new();
        let mut voice = Vec::new();
        let mut mixed = Vec::new();
        let mut detector = Vec::new();
        let mut music = Vec::new();
        let mut bed_ended = false;
        let mut done = 0;
        while done < self.frames {
            if self.cancel.load(Ordering::Relaxed) {
                bail!(MIX_CANCELLED);
            }
            let n = BLOCK_FRAMES.min(self.frames - done);
            bed.clear();
            if !bed_ended {
                bed_ended = read_bed(n, &mut bed)? < n;
            }
            bed.resize(n * self.channels, 0.0);
            voice.clear();
            voice.resize(n * CHANNELS, 0.0);
            if let Some(placer) = &mut self.narration {
                placer.add_into(done, &mut voice)?;
            }
            mixed.clear();
            detector.clear();
            for f in 0..n {
                for ch in 0..CHANNELS {
                    let v = voice[f * CHANNELS + ch];
                    mixed.push(bed[f * self.channels + ch] + v);
                    if self.duck {
                        let live = if self.channels > CHANNELS {
                            bed[f * self.channels + CHANNELS + ch]
                        } else {
                            0.0
                        };
                        detector.push(live + v);
                    }
                }
            }
            if let Some(track) = &mut self.music {
                music.clear();
                track.read(n, &mut music).with_context(|| {
                    format!("failed to decode configured music track: {}", self.music_path)
                })?;
                let voice = self.duck.then_some(&detector[..]);
                self.ducker
                    .process(&mut mixed, voice, &music, self.music_gain);
            }
            emit(&mixed)?;
            done += n;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nnnoiseless::DenoiseState;
    use std::fs::{self, DirBuilder};
    use std::process::Stdio;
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

        fn lavfi(&self, name: &str, source: &str) -> Result<PathBuf> {
            let path = self.0.join(format!("{name}.wav"));
            let status = Command::new("ffmpeg")
                .args(["-v", "error", "-f", "lavfi", "-i", source, "-ac", "2"])
                .arg(&path)
                .status()?;
            if !status.success() {
                bail!("ffmpeg fixture generation failed ({status})");
            }
            Ok(path)
        }

        fn tone(&self, name: &str, secs: f64) -> Result<PathBuf> {
            self.lavfi(
                name,
                &format!("sine=frequency=330:sample_rate=48000:duration={secs}"),
            )
        }

        fn silence(&self, name: &str, secs: f64) -> Result<PathBuf> {
            self.lavfi(
                name,
                &format!("anullsrc=channel_layout=stereo:sample_rate=48000,atrim=duration={secs}"),
            )
        }
    }

    /// The mix as it was made before it streamed: every stage on whole buffers. The
    /// streaming mix must match it.
    // Takes interleaved PCM in kept-source time (cuts removed) to the output clock: every speed
    // and ramp is applied with pitch kept, and the result is exactly `output_frames(edl)` long.
    fn reference_retime(
        interleaved: Vec<f32>,
        channels: usize,
        edl: &EditDecisionList,
    ) -> Result<Vec<f32>> {
        let want = output_frames(edl) * channels;
        let filter = if let Some(graph) = variable_speed_graph(edl)? {
            Some(("-filter_complex", graph))
        } else if let Some(tempo) = atempo_filter(edl.speed)? {
            let duration = edl.output_duration_ms as f64 / 1000.0;
            Some(("-af", format!("{tempo},apad,atrim=duration={duration:.3}")))
        } else {
            None
        };
        let Some((flag, graph)) = filter else {
            let mut out = interleaved;
            out.resize(want, 0.0);
            return Ok(out);
        };
        if interleaved.is_empty() {
            return Ok(vec![0.0; want]);
        }
        let ch = channels.to_string();
        let mut cmd = stream::ffmpeg_command();
        cmd.args([
            "-loglevel",
            "error",
            "-f",
            "f32le",
            "-ar",
            "48000",
            "-ac",
            &ch,
        ])
        .args(["-i", "pipe:0", flag, &graph]);
        if flag == "-filter_complex" {
            cmd.args(["-map", "[aout]"]);
        }
        let mut child = cmd
            .args(["-ac", &ch, "-ar", "48000", "-f", "f32le", "pipe:1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("failed to spawn ffmpeg tempo pass")?;
        let stdin = child.stdin.take().context("missing FFmpeg tempo stdin")?;
        let writer = std::thread::spawn(move || write_pcm_f32le(stdin, &interleaved));
        let mut bytes = Vec::new();
        let read = child
            .stdout
            .take()
            .context("missing FFmpeg tempo stdout")
            .and_then(|mut out| {
                std::io::Read::read_to_end(&mut out, &mut bytes).context("reading the tempo pass")
            });
        if read.is_err() {
            let _ = child.kill();
        }
        let status = child.wait()?;
        let wrote = writer.join();
        read?;
        if !status.success() {
            bail!("ffmpeg tempo pass failed ({status})");
        }
        match wrote {
            Ok(result) => result.context("failed writing PCM to the tempo pass")?,
            Err(_) => bail!("the tempo pass writer stopped"),
        }
        let mut out: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&b| f32::from_le_bytes(b))
            .collect();
        out.resize(want, 0.0);
        Ok(out)
    }

    fn reference_decode_tracks(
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

    // Lays the active narration takes on the output clock: each starts where its source anchor
    // lands after cuts and speed, then plays at 1x with its pitch, cleaned like the mic and
    // scaled by its gain. The result is `out_frames` long; a take running past the end is cut.
    fn reference_place_voiceovers(
        clips: &[VoiceOverClip],
        edl: &EditDecisionList,
        out_frames: usize,
    ) -> Result<Vec<f32>> {
        let mut out = vec![0.0f32; out_frames * CHANNELS];
        for clip in clips.iter().filter(|c| c.is_audible()) {
            let mut pcm = decode_audio_stream_f32(Path::new(&clip.path), 0)
                .with_context(|| format!("failed to decode voice-over {}", clip.id))?;
            let frames = pcm.len() / CHANNELS;
            let at = |ms: u64| (ms as usize).saturating_mul(SAMPLE_RATE as usize) / 1000;
            let first = clip.in_ms.map_or(0, at).min(frames);
            let last = clip.out_ms.map_or(frames, at).clamp(first, frames);
            pcm.truncate(last * CHANNELS);
            pcm.drain(..first * CHANNELS);
            // RNNoise answers one frame late: feed a frame of silence past the end, then drop
            // the frame it delayed so the take starts on its sample.
            let delay = DenoiseState::FRAME_SIZE * CHANNELS;
            pcm.resize(pcm.len() + delay, 0.0);
            apply_highpass_80hz(&mut pcm);
            apply_rnnoise_stereo(&mut pcm);
            pcm.drain(..delay.min(pcm.len()));
            apply_vocal_compressor(&mut pcm);
            let start_ms = edl.source_to_output_ms(clip.start_ms as f64);
            let offset = ((start_ms * f64::from(SAMPLE_RATE) / 1000.0).round() as usize) * CHANNELS;
            if offset >= out.len() {
                continue;
            }
            for (dst, src) in out[offset..].iter_mut().zip(pcm) {
                *dst += src * clip.gain;
            }
        }
        Ok(out)
    }

    // Renders the Studio audio mix, with each role corresponding to an audio stream index.
    fn reference_mix(
        video_path: &Path,
        edl: &EditDecisionList,
        cfg: &AudioMixConfig,
        audio_tracks: &[String],
    ) -> Result<(Vec<f32>, f64)> {
        let solo = cfg.voiceover_solo;
        let has_music =
            !solo && cfg.music_gain > 0.0 && cfg.music_path.as_deref().is_some_and(|p| !p.is_empty());
        let (mut sys, mut mic) = if solo {
            (Vec::new(), Vec::new())
        } else {
            reference_decode_tracks(video_path, audio_tracks)?
        };
        let narrate = cfg.narration_audible();
        if sys.is_empty() && mic.is_empty() && !narrate && !has_music {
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
        let edited_sys = assemble_edl_audio(&sys, edl);
        drop(sys);

        // The bed (system + mic) lives in kept-source time until the tempo pass; the mic rides
        // along in two extra channels when the music needs it to duck.
        let duck_on_mic = has_music && cfg.auto_duck_music && mic_gain > 0.0 && !edited_mic.is_empty();
        let channels = if duck_on_mic { CHANNELS * 2 } else { CHANNELS };
        let kept_frames = (edited_sys.len().max(edited_mic.len())) / CHANNELS;
        let mut bed = vec![0.0f32; kept_frames * channels];
        for (frame, out) in bed.chunks_exact_mut(channels).enumerate() {
            for ch in 0..CHANNELS {
                let i = frame * CHANNELS + ch;
                let mic_s = edited_mic.get(i).copied().unwrap_or(0.0);
                out[ch] =
                    edited_sys.get(i).copied().unwrap_or(0.0) * cfg.system_gain + mic_s * mic_gain;
                if duck_on_mic {
                    out[CHANNELS + ch] = mic_s;
                }
            }
        }
        drop(edited_mic);
        drop(edited_sys);
        let bed = reference_retime(bed, channels, edl)?;

        let frames = output_frames(edl);
        let narration = if narrate {
            reference_place_voiceovers(&cfg.voiceovers, edl, frames)?
        } else {
            Vec::new()
        };
        let mut mixed = vec![0.0f32; frames * CHANNELS];
        let mut detector = if has_music && cfg.auto_duck_music {
            vec![0.0f32; frames * CHANNELS]
        } else {
            Vec::new()
        };
        for (frame, out) in mixed.as_chunks_mut::<CHANNELS>().0.iter_mut().enumerate() {
            for (ch, sample) in out.iter_mut().enumerate() {
                let i = frame * CHANNELS + ch;
                let voice = narration.get(i).copied().unwrap_or(0.0);
                *sample = bed.get(frame * channels + ch).copied().unwrap_or(0.0) + voice;
                if let Some(d) = detector.get_mut(i) {
                    let live = if duck_on_mic {
                        bed.get(frame * channels + CHANNELS + ch)
                            .copied()
                            .unwrap_or(0.0)
                    } else {
                        0.0
                    };
                    *d = live + voice;
                }
            }
        }
        drop(bed);
        drop(narration);

        if has_music {
            if let Some(music_p) = cfg.music_path.as_deref().filter(|s| !s.is_empty()) {
                let music_pcm = decode_audio_stream_f32(Path::new(music_p), 0)
                    .with_context(|| format!("failed to decode configured music track: {music_p}"))?;
                mix_with_ducked_music(
                    &mut mixed,
                    &detector,
                    &music_pcm,
                    cfg.music_gain,
                    cfg.auto_duck_music,
                );
            }
        }
        drop(detector);

        let final_lufs = if cfg.normalize_lufs {
            normalize_ebu_r128(&mut mixed, cfg.target_lufs)?
        } else {
            f64::NEG_INFINITY
        };

        Ok((mixed, final_lufs))
    }

    impl Drop for AudioFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Two streams like a recording: a steady system tone and a mic that talks in bursts
    /// over a little noise.
    fn two_stream_take(fixture: &AudioFixture, secs: f64) -> Result<PathBuf> {
        let path = fixture.0.join("take.mka");
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg(format!("sine=frequency=220:sample_rate=48000:duration={secs}"))
            .args(["-f", "lavfi", "-i"])
            .arg(format!(
                "aevalsrc=0.3*sin(2*PI*330*t)*gt(sin(2*PI*0.7*t)\\,0)+0.02*random(0):s=48000:d={secs}"
            ))
            .args(["-map", "0", "-map", "1", "-ac", "2", "-c:a", "pcm_s16le"])
            .arg(&path)
            .status()?;
        if !status.success() {
            bail!("ffmpeg fixture generation failed ({status})");
        }
        Ok(path)
    }

    fn streamed(
        video: &Path,
        edl: &EditDecisionList,
        cfg: &AudioMixConfig,
        tracks: &[String],
        scratch: &Path,
    ) -> Result<(Vec<f32>, f64)> {
        let mut pcm = Vec::new();
        let never = AtomicBool::new(false);
        let lufs = mix_pcm(video, edl, cfg, tracks, scratch, &never, &mut |b| {
            pcm.extend_from_slice(b);
            Ok(())
        })?;
        Ok((pcm, lufs))
    }

    #[test]
    fn the_streamed_cut_matches_the_whole_buffer_cut() {
        let frames = 3 * SAMPLE_RATE as usize;
        let src: Vec<f32> = (0..frames * CHANNELS)
            .map(|i| ((i * 7919) % 1000) as f32 / 1000.0 - 0.5)
            .collect();
        let cuts = [[400, 900], [915, 1500], [2000, 2003], [2980, 4000]];
        for end_ms in [2500, 3000, 4000] {
            let edl = EditDecisionList::build(0, end_ms, &cuts, 1.0);
            let whole = assemble_edl_audio(&src, &edl);
            for block in [1, 333, 4096, 50_000] {
                let mut asm = stream::EdlAssembler::new(&edl);
                let mut out = Vec::new();
                for chunk in src.chunks(block * CHANNELS) {
                    asm.push(chunk, &mut out);
                }
                asm.finish(&mut out);
                assert_eq!(out.len(), whole.len(), "end {end_ms}, block {block}");
                assert!(out == whole, "end {end_ms}, block {block}: samples differ");
            }
        }
    }

    #[test]
    fn the_streamed_mix_matches_the_whole_buffer_mix() -> Result<()> {
        let fixture = AudioFixture::new()?;
        let video = two_stream_take(&fixture, 8.0)?;
        let music = fixture.tone("music", 1.5)?;
        let narration = fixture.tone("narration", 2.0)?;
        let roles: Vec<String> = vec!["system".into(), "mic".into()];
        let ramp = SpeedRamp {
            id: "r".into(),
            start_ms: 5000,
            end_ms: 6500,
            speed: 2.0,
        };
        let cuts = [[2000, 2500], [2515, 4000]];
        let takes = vec![
            take("vo-1", &narration, 3000),
            VoiceOverClip {
                in_ms: Some(300),
                out_ms: Some(1700),
                ..take("vo-2", &narration, 4500)
            },
        ];
        let full = AudioMixConfig {
            music_path: Some(music.to_string_lossy().into_owned()),
            voiceovers: takes,
            ..AudioMixConfig::default()
        };
        let cases: Vec<(&str, EditDecisionList, AudioMixConfig, Vec<String>)> = vec![
            (
                "ramp, cuts, music, takes",
                EditDecisionList::build_with_ramps(0, 8_500, &cuts, 1.0, &[ramp]),
                full.clone(),
                roles.clone(),
            ),
            (
                "cuts at 1x",
                EditDecisionList::build(0, 8_000, &cuts, 1.0),
                full.clone(),
                roles.clone(),
            ),
            (
                "2x, no normalize, legacy roles",
                EditDecisionList::build(500, 7_500, &cuts, 2.0),
                AudioMixConfig {
                    normalize_lufs: false,
                    ..full.clone()
                },
                Vec::new(),
            ),
        ];
        for (name, edl, cfg, tracks) in cases {
            let (want, want_lufs) = reference_mix(&video, &edl, &cfg, &tracks)?;
            let (got, got_lufs) = streamed(&video, &edl, &cfg, &tracks, &fixture.0)?;
            assert_eq!(got.len(), want.len(), "{name}: length");
            let differ = got.iter().zip(&want).filter(|(a, b)| a != b).count();
            assert_eq!(differ, 0, "{name}: samples differ");
            assert_eq!(got_lufs.to_bits(), want_lufs.to_bits(), "{name}: loudness");
        }
        Ok(())
    }

    /// ffmpeg processes started by this test process that name `needle` on their command line.
    fn helpers_naming(needle: &Path) -> Vec<String> {
        let me = std::process::id().to_string();
        let needle = needle.to_string_lossy().into_owned();
        fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let stat = fs::read_to_string(e.path().join("stat")).ok()?;
                let ppid = stat.rsplit(')').next()?.split_whitespace().nth(1)?.to_string();
                let cmd = fs::read(e.path().join("cmdline")).ok()?;
                let cmd = String::from_utf8_lossy(&cmd).replace('\0', " ");
                (ppid == me && cmd.contains(&needle)).then_some(cmd)
            })
            .collect()
    }

    #[test]
    fn a_cancelled_mix_stops_and_leaves_no_helper_running() -> Result<()> {
        let fixture = AudioFixture::new()?;
        let video = two_stream_take(&fixture, 20.0)?;
        let ramp = SpeedRamp {
            id: "r".into(),
            start_ms: 1000,
            end_ms: 9000,
            speed: 2.0,
        };
        let edl = EditDecisionList::build_with_ramps(0, 20_000, &[], 1.0, &[ramp]);
        let cfg = AudioMixConfig::default();
        let roles: Vec<String> = vec!["system".into(), "mic".into()];
        let cancel = AtomicBool::new(false);
        let mut blocks = 0;
        let err = mix_pcm(&video, &edl, &cfg, &roles, &fixture.0, &cancel, &mut |_| {
            blocks += 1;
            cancel.store(true, Ordering::Relaxed);
            Ok(())
        })
        .expect_err("a cancelled mix fails");
        assert_eq!(err.to_string(), MIX_CANCELLED);
        assert!(blocks <= 1, "the mix went on for {blocks} blocks");
        assert_eq!(helpers_naming(&video), Vec::<String>::new());
        let left: Vec<_> = fs::read_dir(&fixture.0)?
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".reaper-mix"))
            .collect();
        assert!(left.is_empty(), "the parked mix stayed behind");
        Ok(())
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
    fn decode_keeps_a_late_starting_track_in_place() -> Result<()> {
        let fixture = AudioFixture::new()?;
        let input = fixture.0.join("late.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=160x90:rate=30:duration=2",
                "-itsoffset",
                "0.5",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=1.5",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-c:a",
                "aac",
            ])
            .arg(&input)
            .status()?;
        if !status.success() {
            bail!("ffmpeg fixture generation failed ({status})");
        }
        let samples = decode_audio_stream_f32(&input, 0)?;
        let frames = samples.len() / 2;
        assert!(
            frames >= 48_000 * 19 / 10,
            "decoded {frames} frames; the 0.5 s lead-in was dropped"
        );
        let lead_in = &samples[..2 * 48_000 * 4 / 10];
        let peak = lead_in.iter().fold(0.0_f32, |m, v| m.max(v.abs()));
        assert!(peak < 0.01, "lead-in should be silent, peak {peak}");
        Ok(())
    }

    fn take(id: &str, path: &Path, start_ms: u64) -> VoiceOverClip {
        VoiceOverClip {
            id: id.into(),
            path: path.to_string_lossy().into_owned(),
            start_ms,
            duration_ms: 2000,
            gain: 1.0,
            anchor: Some(VoiceOverAnchor::Output),
            in_ms: None,
            out_ms: None,
            group: None,
            take: None,
            active: true,
        }
    }

    fn quiet_mix(voiceovers: Vec<VoiceOverClip>) -> AudioMixConfig {
        AudioMixConfig {
            normalize_lufs: false,
            denoise_mic: false,
            voiceovers,
            ..AudioMixConfig::default()
        }
    }

    /// First and last millisecond whose level is within 20 dB of the loudest one.
    fn audible_span_ms(pcm: &[f32]) -> Option<(f64, f64)> {
        let per_ms = SAMPLE_RATE as usize / 1000 * CHANNELS;
        let rms: Vec<f32> = pcm
            .chunks(per_ms)
            .map(|c| (c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32).sqrt())
            .collect();
        let peak = rms.iter().copied().fold(0.0_f32, f32::max);
        if peak < 1e-4 {
            return None;
        }
        let first = rms.iter().position(|v| *v > peak * 0.1)?;
        let last = rms.iter().rposition(|v| *v > peak * 0.1)?;
        Some((first as f64, (last + 1) as f64))
    }

    fn render_span(
        fixture: &AudioFixture,
        name: &str,
        source: &Path,
        edl: &EditDecisionList,
        cfg: &AudioMixConfig,
    ) -> Result<(Option<(f64, f64)>, f64)> {
        let output = fixture.0.join(format!("{name}.opus"));
        render_studio_mix_with_tracks(source, edl, cfg, &["mic".into()], &output)?;
        let pcm = decode_audio_stream_f32(&output, 0)?;
        let total_ms = (pcm.len() / CHANNELS) as f64 / 48.0;
        Ok((audible_span_ms(&pcm), total_ms))
    }

    fn assert_near(actual: f64, expected: f64, tolerance: f64, what: &str) {
        eprintln!("{what}: {actual} ms (expected {expected} ms)");
        assert!(
            (actual - expected).abs() <= tolerance,
            "{what}: expected {expected} ms, got {actual} ms"
        );
    }

    #[test]
    fn narration_take_keeps_its_length_at_double_speed() -> Result<()> {
        let fixture = AudioFixture::new()?;
        let video = fixture.silence("video", 4.0)?;
        let narration = fixture.tone("take", 2.0)?;
        let edl = EditDecisionList::build(0, 4000, &[], 2.0);
        let cfg = quiet_mix(vec![take("vo-1", &narration, 0)]);
        let (span, total) = render_span(&fixture, "double", &video, &edl, &cfg)?;
        let (start, end) = span.context("the take should be audible")?;
        assert_near(total, 2000.0, 30.0, "mix length follows the edit");
        assert_near(start, 0.0, 20.0, "take start");
        assert_near(end - start, 2000.0, 20.0, "take length");
        Ok(())
    }

    #[test]
    fn narration_take_starts_at_its_mapped_output_time() -> Result<()> {
        let fixture = AudioFixture::new()?;
        let video = fixture.silence("video", 8.0)?;
        let narration = fixture.tone("take", 2.0)?;
        let edl = EditDecisionList::build(0, 8000, &[], 2.0);
        let cfg = quiet_mix(vec![take("vo-1", &narration, 2000)]);
        let (span, _) = render_span(&fixture, "mapped", &video, &edl, &cfg)?;
        let (start, end) = span.context("the take should be audible")?;
        assert_near(start, edl.source_to_output_ms(2000.0), 20.0, "take start");
        assert_near(end - start, 2000.0, 20.0, "take length");
        Ok(())
    }

    #[test]
    fn a_cut_inside_the_take_does_not_shorten_it() -> Result<()> {
        let fixture = AudioFixture::new()?;
        let video = fixture.silence("video", 4.0)?;
        let narration = fixture.tone("take", 2.0)?;
        let edl = EditDecisionList::build(0, 4000, &[[1000, 1800]], 1.0);
        let cfg = quiet_mix(vec![take("vo-1", &narration, 500)]);
        let (span, _) = render_span(&fixture, "cut", &video, &edl, &cfg)?;
        let (start, end) = span.context("the take should be audible")?;
        assert_near(start, 500.0, 20.0, "take start");
        assert_near(end - start, 2000.0, 20.0, "take length across a cut");
        Ok(())
    }

    #[test]
    fn a_speed_ramp_before_the_take_shifts_its_start() -> Result<()> {
        let fixture = AudioFixture::new()?;
        let video = fixture.silence("video", 5.0)?;
        let narration = fixture.tone("take", 2.0)?;
        let ramp = SpeedRamp {
            id: "r".into(),
            start_ms: 0,
            end_ms: 1000,
            speed: 2.0,
        };
        let edl = EditDecisionList::build_with_ramps(0, 5000, &[], 1.0, &[ramp]);
        let cfg = quiet_mix(vec![take("vo-1", &narration, 2000)]);
        let (span, _) = render_span(&fixture, "ramp", &video, &edl, &cfg)?;
        let (start, end) = span.context("the take should be audible")?;
        assert_near(start, 1500.0, 20.0, "take start after a 2x ramp");
        assert_near(end - start, 2000.0, 20.0, "take length");
        Ok(())
    }

    #[test]
    fn a_muted_track_and_inactive_takes_are_silent() -> Result<()> {
        let fixture = AudioFixture::new()?;
        let video = fixture.silence("video", 4.0)?;
        let narration = fixture.tone("take", 2.0)?;
        let edl = EditDecisionList::build(0, 4000, &[], 1.0);

        let mut muted = quiet_mix(vec![take("vo-1", &narration, 0)]);
        muted.voiceover_mute = true;
        assert!(!muted.narration_audible());
        let (span, _) = render_span(&fixture, "muted", &video, &edl, &muted)?;
        assert_eq!(span, None, "a muted voice-over track is silent");

        let alternate = VoiceOverClip {
            active: false,
            ..take("vo-old", &narration, 0)
        };
        let (span, _) = render_span(&fixture, "alt", &video, &edl, &quiet_mix(vec![alternate]))?;
        assert_eq!(span, None, "an alternate take is not exported");
        Ok(())
    }

    #[test]
    fn solo_keeps_only_the_narration() -> Result<()> {
        let fixture = AudioFixture::new()?;
        let video = fixture.sine_wave()?;
        let narration = fixture.tone("take", 0.5)?;
        let edl = EditDecisionList::build(0, 2000, &[], 1.0);
        let mut cfg = quiet_mix(vec![take("vo-1", &narration, 1000)]);
        cfg.voiceover_solo = true;
        assert!(has_unmuted_source_audio(&video, &cfg, &["system".into()])?);
        let (span, _) = render_span(&fixture, "solo", &video, &edl, &cfg)?;
        let (start, end) = span.context("the take should be audible")?;
        assert_near(start, 1000.0, 20.0, "solo keeps the take");
        assert_near(end, 1500.0, 20.0, "and nothing after it");
        cfg.voiceover_mute = true;
        assert!(!has_unmuted_source_audio(&video, &cfg, &["system".into()])?);
        Ok(())
    }

    #[test]
    fn music_ducks_under_a_retimed_mic_and_narration() -> Result<()> {
        let fixture = AudioFixture::new()?;
        let video = fixture.sine_wave()?;
        let music = fixture.tone("music", 1.0)?;
        let narration = fixture.tone("take", 0.5)?;
        let edl = EditDecisionList::build(0, 2000, &[], 2.0);
        let cfg = AudioMixConfig {
            music_path: Some(music.to_string_lossy().into_owned()),
            ..quiet_mix(vec![take("vo-1", &narration, 0)])
        };
        let (span, total) = render_span(&fixture, "duck", &video, &edl, &cfg)?;
        assert!(span.is_some());
        assert_near(total, 1000.0, 30.0, "a ducked mix still follows the edit");
        Ok(())
    }

    #[test]
    fn take_trim_plays_only_the_kept_part() -> Result<()> {
        let fixture = AudioFixture::new()?;
        let narration = fixture.tone("take", 2.0)?;
        let edl = EditDecisionList::build(0, 4000, &[], 1.0);
        let clip = VoiceOverClip {
            in_ms: Some(500),
            out_ms: Some(1500),
            ..take("vo-1", &narration, 1000)
        };
        let placed = place_voiceovers(&[clip], &edl, output_frames(&edl))?;
        assert_eq!(placed.len(), output_frames(&edl) * CHANNELS);
        let (start, end) = audible_span_ms(&placed).context("trimmed take is audible")?;
        assert_near(start, 1000.0, 20.0, "trimmed start");
        assert_near(end - start, 1000.0, 20.0, "trimmed length");
        Ok(())
    }

    #[test]
    fn legacy_takes_deserialize_as_active_and_round_trip_quietly() -> Result<()> {
        let legacy: VoiceOverClip = serde_json::from_str(
            r#"{"id":"vo-1","path":"/m/a.webm","start_ms":1200,"duration_ms":4000,"gain":1}"#,
        )?;
        assert!(legacy.active && legacy.anchor.is_none() && legacy.group.is_none());
        let json = serde_json::to_value(&legacy)?;
        assert!(json.get("active").is_none() && json.get("anchor").is_none());
        let mix: AudioMixConfig = serde_json::from_str(r#"{"voiceovers":[]}"#)?;
        assert!(!mix.voiceover_mute && !mix.voiceover_solo);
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
