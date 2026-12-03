//! The Studio mix, a block at a time: helpers that are killed and reaped if dropped, PCM
//! readers, the mic filters with their state, the cut assembler, the take placer and the
//! looping music bed. Each piece holds a few blocks, so a 45 minute take mixes in the same
//! memory as a 5 minute one.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread::JoinHandle;

use anyhow::{bail, Context, Result};
use nnnoiseless::DenoiseState;

use crate::{write_pcm_f32le, EditDecisionList, VoiceOverClip, CHANNELS, SAMPLE_RATE};

/// Frames handled per step: about 85 ms at 48 kHz.
pub(crate) const BLOCK_FRAMES: usize = 4096;

/// How much of a failing helper's error output is kept for its message.
const STDERR_KEEP: usize = 4096;

pub(crate) fn ffmpeg_command() -> Command {
    let mut cmd = if Path::new("/usr/bin/setpriv").is_file() {
        let mut c = Command::new("/usr/bin/setpriv");
        c.args(["--pdeathsig=TERM", "--", "ffmpeg"]);
        c
    } else {
        Command::new("ffmpeg")
    };
    cmd.arg("-nostdin");
    cmd
}

/// A child process that is killed and reaped when dropped before `finish`.
pub(crate) struct Helper {
    child: Child,
    stderr: Option<JoinHandle<String>>,
    what: String,
    reaped: bool,
}

impl Helper {
    pub(crate) fn spawn(cmd: &mut Command, what: impl Into<String>) -> Result<Self> {
        let what = what.into();
        let mut child = cmd
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("failed to spawn {what}"))?;
        let stderr = child.stderr.take().map(|mut err| {
            std::thread::spawn(move || {
                let mut kept = Vec::new();
                let mut buf = [0u8; 1024];
                while let Ok(n @ 1..) = err.read(&mut buf) {
                    kept.extend_from_slice(&buf[..n]);
                    if kept.len() > 2 * STDERR_KEEP {
                        kept.drain(..kept.len() - STDERR_KEEP);
                    }
                }
                String::from_utf8_lossy(&kept).trim().to_string()
            })
        });
        Ok(Self {
            child,
            stderr,
            what,
            reaped: false,
        })
    }

    pub(crate) fn stdout(&mut self) -> Result<ChildStdout> {
        self.child
            .stdout
            .take()
            .with_context(|| format!("missing stdout for {}", self.what))
    }

    pub(crate) fn stdin(&mut self) -> Result<ChildStdin> {
        self.child
            .stdin
            .take()
            .with_context(|| format!("missing stdin for {}", self.what))
    }

    pub(crate) fn kill(&mut self) {
        let _ = self.child.kill();
    }

    /// Waits for the helper and fails with its error output when it did not succeed.
    pub(crate) fn finish(mut self) -> Result<()> {
        let status = self.child.wait()?;
        self.reaped = true;
        let stderr = self
            .stderr
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        if !status.success() {
            bail!("{} failed ({status}): {stderr}", self.what);
        }
        Ok(())
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(h) = self.stderr.take() {
            let _ = h.join();
        }
    }
}

/// Interleaved little-endian f32 PCM from a pipe or file, read in whole frames.
pub(crate) struct PcmReader<R> {
    inner: R,
    channels: usize,
    bytes: Vec<u8>,
    samples: u64,
    ended: bool,
}

impl<R: Read> PcmReader<R> {
    pub(crate) fn new(inner: R, channels: usize) -> Self {
        Self {
            inner,
            channels,
            bytes: Vec::new(),
            samples: 0,
            ended: false,
        }
    }

    /// Appends up to `frames` frames to `out`. Fewer than asked means the stream ended.
    pub(crate) fn read(&mut self, frames: usize, out: &mut Vec<f32>) -> io::Result<usize> {
        if self.ended {
            return Ok(0);
        }
        let want = frames * self.channels * 4;
        self.bytes.resize(want, 0);
        let mut filled = 0;
        while filled < want {
            match self.inner.read(&mut self.bytes[filled..]) {
                Ok(0) => {
                    self.ended = true;
                    break;
                }
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        let samples = filled / 4;
        self.samples += samples as u64;
        let whole = samples / self.channels;
        let used = &self.bytes[..whole * self.channels * 4];
        out.extend(used.as_chunks::<4>().0.iter().map(|&b| f32::from_le_bytes(b)));
        Ok(whole)
    }
}

/// One audio stream of a file, decoded to 48 kHz stereo as it is read.
pub(crate) struct Decoder {
    helper: Option<Helper>,
    reader: PcmReader<ChildStdout>,
    what: String,
}

impl Decoder {
    pub(crate) fn open(path: &Path, stream: usize) -> Result<Self> {
        let map = format!("0:a:{stream}");
        let mut cmd = ffmpeg_command();
        cmd.args(["-loglevel", "error", "-i"])
            .arg(path)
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
            .stdout(Stdio::piped());
        let what = format!(
            "ffmpeg audio decode for stream {stream} of {}",
            path.display()
        );
        let mut helper = Helper::spawn(&mut cmd, what.clone())?;
        let reader = PcmReader::new(helper.stdout()?, CHANNELS);
        Ok(Self {
            helper: Some(helper),
            reader,
            what,
        })
    }

    /// Appends up to `frames` frames. Fewer than asked means the stream ended cleanly.
    pub(crate) fn read(&mut self, frames: usize, out: &mut Vec<f32>) -> Result<usize> {
        let n = self
            .reader
            .read(frames, out)
            .with_context(|| format!("reading {}", self.what))?;
        if n < frames {
            if let Some(helper) = self.helper.take() {
                helper.finish()?;
                if self.reader.samples < 2 {
                    bail!("{} produced no audio", self.what);
                }
            }
        }
        Ok(n)
    }

    pub(crate) fn read_all(mut self) -> Result<Vec<f32>> {
        let mut out = Vec::new();
        while self.read(BLOCK_FRAMES * 16, &mut out)? == BLOCK_FRAMES * 16 {}
        Ok(out)
    }
}

/// The streams that make one track, summed as they are read.
pub(crate) struct Track {
    decoders: Vec<Decoder>,
    scratch: Vec<f32>,
}

impl Track {
    pub(crate) fn open(path: &Path, streams: &[usize]) -> Result<Self> {
        Ok(Self {
            decoders: streams
                .iter()
                .map(|&s| Decoder::open(path, s))
                .collect::<Result<_>>()?,
            scratch: Vec::new(),
        })
    }

    /// Appends up to `frames` frames; a stream that ended adds silence while others play.
    fn read(&mut self, frames: usize, out: &mut Vec<f32>) -> Result<usize> {
        let base = out.len();
        let mut longest = 0;
        for (i, decoder) in self.decoders.iter_mut().enumerate() {
            if i == 0 {
                longest = decoder.read(frames, out)?;
                continue;
            }
            self.scratch.clear();
            let n = decoder.read(frames, &mut self.scratch)?;
            if n > longest {
                out.resize(base + n * CHANNELS, 0.0);
                longest = n;
            }
            for (dst, src) in out[base..].iter_mut().zip(&self.scratch) {
                *dst += src;
            }
        }
        Ok(longest)
    }
}

/// First-order 80 Hz high-pass filter.
#[derive(Default)]
pub(crate) struct Highpass {
    prev_in: [f32; CHANNELS],
    prev_out: [f32; CHANNELS],
}

impl Highpass {
    pub(crate) fn process(&mut self, pcm: &mut [f32]) {
        let rc = 1.0 / (2.0 * std::f32::consts::PI * 80.0);
        let dt = 1.0 / SAMPLE_RATE as f32;
        let alpha = rc / (rc + dt);
        for frame in pcm.as_chunks_mut::<CHANNELS>().0 {
            for ch in 0..CHANNELS {
                let y = alpha * (self.prev_out[ch] + frame[ch] - self.prev_in[ch]);
                self.prev_in[ch] = frame[ch];
                self.prev_out[ch] = y;
                frame[ch] = y;
            }
        }
    }
}

/// RNNoise on stereo in 10 ms frames. A partial frame waits for the next block; the last
/// one passes through untouched.
pub(crate) struct Denoiser {
    left: Box<DenoiseState<'static>>,
    right: Box<DenoiseState<'static>>,
    pending: Vec<f32>,
}

impl Denoiser {
    const FRAME: usize = DenoiseState::FRAME_SIZE;

    pub(crate) fn new() -> Self {
        Self {
            left: DenoiseState::new(),
            right: DenoiseState::new(),
            pending: Vec::new(),
        }
    }

    /// Denoises every whole frame of `pcm` in place and leaves a partial tail as it is.
    pub(crate) fn process_whole_frames(&mut self, pcm: &mut [f32]) {
        let mut in_l = [0.0f32; Self::FRAME];
        let mut in_r = [0.0f32; Self::FRAME];
        let mut out_l = [0.0f32; Self::FRAME];
        let mut out_r = [0.0f32; Self::FRAME];
        for chunk in pcm.as_chunks_mut::<{ Self::FRAME * CHANNELS }>().0 {
            for (i, frame) in chunk.as_chunks::<CHANNELS>().0.iter().enumerate() {
                in_l[i] = frame[0] * 32767.0;
                in_r[i] = frame[1] * 32767.0;
            }
            self.left.process_frame(&mut out_l, &in_l);
            self.right.process_frame(&mut out_r, &in_r);
            for (i, frame) in chunk.as_chunks_mut::<CHANNELS>().0.iter_mut().enumerate() {
                frame[0] = (out_l[i] / 32767.0).clamp(-1.0, 1.0);
                frame[1] = (out_r[i] / 32767.0).clamp(-1.0, 1.0);
            }
        }
    }

    fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.pending.extend_from_slice(input);
        let whole = self.pending.len() / (Self::FRAME * CHANNELS) * Self::FRAME * CHANNELS;
        let mut pending = std::mem::take(&mut self.pending);
        self.process_whole_frames(&mut pending[..whole]);
        out.extend_from_slice(&pending[..whole]);
        pending.drain(..whole);
        self.pending = pending;
    }

    fn finish(&mut self, out: &mut Vec<f32>) {
        out.append(&mut self.pending);
    }
}

/// Soft-knee vocal compressor: -18 dBFS threshold, 3:1.
#[derive(Default)]
pub(crate) struct Compressor {
    env: f32,
}

impl Compressor {
    pub(crate) fn process(&mut self, pcm: &mut [f32]) {
        let thresh = 10.0f32.powf(-18.0 / 20.0);
        let ratio = 3.0f32;
        let attack = (-1.0f32 / (0.008 * SAMPLE_RATE as f32)).exp();
        let release = (-1.0f32 / (0.120 * SAMPLE_RATE as f32)).exp();
        for frame in pcm.as_chunks_mut::<CHANNELS>().0 {
            let peak = frame[0].abs().max(frame[1].abs());
            let coeff = if peak > self.env { attack } else { release };
            self.env = coeff * self.env + (1.0 - coeff) * peak;
            let gain = if self.env > thresh {
                let over_db = 20.0 * (self.env / thresh).log10();
                let reduced_db = over_db * (1.0 - 1.0 / ratio);
                10.0f32.powf(-reduced_db / 20.0)
            } else {
                1.0
            };
            frame[0] *= gain;
            frame[1] *= gain;
        }
    }
}

/// The mic's cleanup in order: high-pass, RNNoise, compressor.
pub(crate) struct MicChain {
    highpass: Option<Highpass>,
    denoiser: Option<Denoiser>,
    compressor: Compressor,
}

impl MicChain {
    pub(crate) fn new(highpass: bool, denoise: bool) -> Self {
        Self {
            highpass: highpass.then(Highpass::default),
            denoiser: denoise.then(Denoiser::new),
            compressor: Compressor::default(),
        }
    }

    fn push(&mut self, block: &mut [f32], out: &mut Vec<f32>) {
        if let Some(hp) = &mut self.highpass {
            hp.process(block);
        }
        let start = out.len();
        match &mut self.denoiser {
            Some(d) => d.push(block, out),
            None => out.extend_from_slice(block),
        }
        self.compressor.process(&mut out[start..]);
    }

    fn finish(&mut self, out: &mut Vec<f32>) {
        let start = out.len();
        if let Some(d) = &mut self.denoiser {
            d.finish(out);
        }
        self.compressor.process(&mut out[start..]);
    }
}

/// Keeps the kept parts of a source in order with 10 ms equal-power joins, as
/// `assemble_edl_audio` does, reading the source once from the start. It holds back the
/// last 10 ms of a part until it knows where the part ends.
pub(crate) struct EdlAssembler {
    segments: Vec<(usize, usize)>,
    fade: usize,
    at: usize,
    seg: usize,
    seen: usize,
    emitted: usize,
    pending: Vec<f32>,
}

impl EdlAssembler {
    pub(crate) fn new(edl: &EditDecisionList) -> Self {
        let frame = |ms: u64| ((ms as f64 / 1000.0) * SAMPLE_RATE as f64).round() as usize;
        Self {
            segments: edl
                .segments_ms
                .iter()
                .map(|&(a, b)| (frame(a), frame(b)))
                .collect(),
            fade: ((SAMPLE_RATE as f64) * 0.010).round() as usize,
            at: 0,
            seg: 0,
            seen: 0,
            emitted: 0,
            pending: Vec::new(),
        }
    }

    /// Takes the next source frames and appends whatever output is settled.
    pub(crate) fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let start = self.at;
        let end = start + input.len() / CHANNELS;
        let mut cur = start;
        while let Some(&(s, e)) = self.segments.get(self.seg) {
            if cur >= e {
                self.close(out);
                continue;
            }
            if end <= s {
                break;
            }
            let (a, b) = (cur.max(s), end.min(e));
            self.pending
                .extend_from_slice(&input[(a - start) * CHANNELS..(b - start) * CHANNELS]);
            self.seen += b - a;
            cur = b;
            if b < e {
                break;
            }
            self.close(out);
        }
        self.at = end;
        self.emit_settled(out);
    }

    /// The source ended: a part it cut short ends here, and later parts are empty.
    pub(crate) fn finish(&mut self, out: &mut Vec<f32>) {
        while self.seg < self.segments.len() {
            self.close(out);
        }
    }

    fn fade_in(&self) -> bool {
        self.seg > 0
    }

    fn fade_out(&self) -> bool {
        self.seg + 1 < self.segments.len()
    }

    fn emit_settled(&mut self, out: &mut Vec<f32>) {
        if self.seen < 2 * self.fade {
            return;
        }
        let settled = self.seen - self.fade;
        if settled <= self.emitted {
            return;
        }
        let count = settled - self.emitted;
        let first = out.len();
        out.extend_from_slice(&self.pending[..count * CHANNELS]);
        if self.fade_in() {
            Self::ramp_in(&mut out[first..], self.emitted, self.fade);
        }
        self.pending.drain(..count * CHANNELS);
        self.emitted = settled;
    }

    fn close(&mut self, out: &mut Vec<f32>) {
        let len = self.seen;
        if len > 0 {
            let fade = self.fade.min(len / 2);
            let first = out.len();
            out.append(&mut self.pending);
            let part = &mut out[first..];
            if self.fade_in() && fade > 0 {
                Self::ramp_in(part, self.emitted, fade);
            }
            if self.fade_out() && fade > 0 {
                for i in 0..fade {
                    let Some(at) = (len - fade + i).checked_sub(self.emitted) else {
                        continue;
                    };
                    let u = i as f32 / fade as f32;
                    let g = (u * std::f32::consts::FRAC_PI_2).cos();
                    part[at * CHANNELS] *= g;
                    part[at * CHANNELS + 1] *= g;
                }
            }
        }
        self.pending.clear();
        self.seen = 0;
        self.emitted = 0;
        self.seg += 1;
    }

    /// Fades in the first `fade` frames of a part, given `part` starts at frame `from`.
    fn ramp_in(part: &mut [f32], from: usize, fade: usize) {
        for (k, frame) in part.as_chunks_mut::<CHANNELS>().0.iter_mut().enumerate() {
            let i = from + k;
            if i >= fade {
                break;
            }
            let u = i as f32 / fade as f32;
            let g = (u * std::f32::consts::FRAC_PI_2).sin();
            frame[0] *= g;
            frame[1] *= g;
        }
    }
}

/// One track on its way to the bed: decoded, cleaned when it is the mic, cut.
pub(crate) struct TrackPipe {
    track: Track,
    chain: Option<MicChain>,
    assembler: EdlAssembler,
    block: Vec<f32>,
    cleaned: Vec<f32>,
    queue: Vec<f32>,
    head: usize,
    done: bool,
}

impl TrackPipe {
    pub(crate) fn new(track: Track, chain: Option<MicChain>, edl: &EditDecisionList) -> Self {
        Self {
            track,
            chain,
            assembler: EdlAssembler::new(edl),
            block: Vec::new(),
            cleaned: Vec::new(),
            queue: Vec::new(),
            head: 0,
            done: false,
        }
    }

    fn available(&self) -> usize {
        self.queue.len() / CHANNELS - self.head
    }

    fn fill(&mut self, frames: usize) -> Result<()> {
        while !self.done && self.available() < frames {
            if self.head > 0 {
                self.queue.drain(..self.head * CHANNELS);
                self.head = 0;
            }
            self.block.clear();
            let n = self.track.read(BLOCK_FRAMES, &mut self.block)?;
            let input = match &mut self.chain {
                Some(chain) => {
                    self.cleaned.clear();
                    chain.push(&mut self.block, &mut self.cleaned);
                    if n < BLOCK_FRAMES {
                        chain.finish(&mut self.cleaned);
                    }
                    &self.cleaned
                }
                None => &self.block,
            };
            self.assembler.push(input, &mut self.queue);
            if n < BLOCK_FRAMES {
                self.assembler.finish(&mut self.queue);
                self.done = true;
            }
        }
        Ok(())
    }

    fn sample(&self, frame: usize, ch: usize) -> f32 {
        self.queue
            .get((self.head + frame) * CHANNELS + ch)
            .copied()
            .unwrap_or(0.0)
    }

    fn consume(&mut self, frames: usize) {
        self.head += frames.min(self.available());
    }
}

/// System plus mic in kept-source time; the mic rides in two more channels when the music
/// ducks under it.
pub(crate) struct BedProducer {
    pub(crate) system: Option<TrackPipe>,
    pub(crate) mic: Option<TrackPipe>,
    pub(crate) system_gain: f32,
    pub(crate) mic_gain: f32,
    pub(crate) duck_on_mic: bool,
}

impl BedProducer {
    pub(crate) fn channels(&self) -> usize {
        if self.duck_on_mic {
            CHANNELS * 2
        } else {
            CHANNELS
        }
    }

    pub(crate) fn is_silent(&self) -> bool {
        self.system.is_none() && self.mic.is_none()
    }

    /// Appends up to `frames` bed frames. Fewer than asked means every track ended.
    pub(crate) fn read(&mut self, frames: usize, out: &mut Vec<f32>) -> Result<usize> {
        let mut n = 0;
        for pipe in [&mut self.system, &mut self.mic].into_iter().flatten() {
            pipe.fill(frames)?;
            n = n.max(pipe.available().min(frames));
        }
        let zero = |p: &Option<TrackPipe>, f, ch| p.as_ref().map_or(0.0, |p| p.sample(f, ch));
        for f in 0..n {
            for ch in 0..CHANNELS {
                let mic = zero(&self.mic, f, ch);
                out.push(zero(&self.system, f, ch) * self.system_gain + mic * self.mic_gain);
            }
            if self.duck_on_mic {
                for ch in 0..CHANNELS {
                    out.push(zero(&self.mic, f, ch));
                }
            }
        }
        for pipe in [&mut self.system, &mut self.mic].into_iter().flatten() {
            pipe.consume(n);
        }
        Ok(n)
    }

    /// Writes the whole bed to `stdin` (the tempo pass), stopping when `cancel` is set.
    pub(crate) fn feed(
        mut self,
        mut stdin: ChildStdin,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<()> {
        let channels = self.channels();
        let mut block = Vec::with_capacity(BLOCK_FRAMES * channels);
        loop {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                bail!(crate::MIX_CANCELLED);
            }
            block.clear();
            let n = self.read(BLOCK_FRAMES, &mut block)?;
            write_pcm_f32le(&mut stdin, &block).context("failed writing PCM to the tempo pass")?;
            if n < BLOCK_FRAMES {
                return Ok(());
            }
        }
    }
}

/// Lays narration takes on the output clock as the mix reaches them; a take is decoded
/// and cleaned when the mix arrives at it and dropped once it has played.
pub(crate) struct VoicePlacer<'a> {
    waiting: Vec<(usize, usize, &'a VoiceOverClip)>,
    playing: Vec<(usize, usize, Vec<f32>, f32)>,
}

impl<'a> VoicePlacer<'a> {
    pub(crate) fn new(clips: &'a [VoiceOverClip], edl: &EditDecisionList, frames: usize) -> Self {
        let mut waiting: Vec<_> = clips
            .iter()
            .filter(|c| c.is_audible())
            .enumerate()
            .filter_map(|(order, clip)| {
                let start_ms = edl.source_to_output_ms(clip.start_ms as f64);
                let at = (start_ms * f64::from(SAMPLE_RATE) / 1000.0).round() as usize;
                (at < frames).then_some((at, order, clip))
            })
            .collect();
        waiting.sort_by_key(|&(at, order, _)| std::cmp::Reverse((at, order)));
        Self {
            waiting,
            playing: Vec::new(),
        }
    }

    /// Adds the takes heard in output frames `start..` to `out`.
    pub(crate) fn add_into(&mut self, start: usize, out: &mut [f32]) -> Result<()> {
        let end = start + out.len() / CHANNELS;
        while self.waiting.last().is_some_and(|&(at, _, _)| at < end) {
            let Some((at, order, clip)) = self.waiting.pop() else {
                break;
            };
            self.playing
                .push((order, at, prepare_take(clip)?, clip.gain));
        }
        self.playing.sort_by_key(|p| p.0);
        for (_, at, pcm, gain) in &self.playing {
            let from = start.max(*at);
            let to = end.min(at + pcm.len() / CHANNELS);
            if from >= to {
                continue;
            }
            let dst = &mut out[(from - start) * CHANNELS..(to - start) * CHANNELS];
            let src = &pcm[(from - at) * CHANNELS..(to - at) * CHANNELS];
            for (d, s) in dst.iter_mut().zip(src) {
                *d += s * gain;
            }
        }
        self.playing
            .retain(|(_, at, pcm, _)| at + pcm.len() / CHANNELS > end);
        Ok(())
    }
}

/// A take's kept part, cleaned like the mic.
fn prepare_take(clip: &VoiceOverClip) -> Result<Vec<f32>> {
    let mut pcm = Decoder::open(Path::new(&clip.path), 0)
        .and_then(Decoder::read_all)
        .with_context(|| format!("failed to decode voice-over {}", clip.id))?;
    let frames = pcm.len() / CHANNELS;
    let at = |ms: u64| (ms as usize).saturating_mul(SAMPLE_RATE as usize) / 1000;
    let first = clip.in_ms.map_or(0, at).min(frames);
    let last = clip.out_ms.map_or(frames, at).clamp(first, frames);
    pcm.truncate(last * CHANNELS);
    pcm.drain(..first * CHANNELS);
    // RNNoise answers one frame late: feed a frame of silence past the end, then drop the
    // frame it delayed so the take starts on its sample.
    let delay = DenoiseState::FRAME_SIZE * CHANNELS;
    pcm.resize(pcm.len() + delay, 0.0);
    Highpass::default().process(&mut pcm);
    Denoiser::new().process_whole_frames(&mut pcm);
    pcm.drain(..delay.min(pcm.len()));
    Compressor::default().process(&mut pcm);
    Ok(pcm)
}

/// The music track played on a loop, decoded as it is needed.
pub(crate) struct MusicLoop {
    path: PathBuf,
    decoder: Option<Decoder>,
    pass_frames: usize,
}

impl MusicLoop {
    pub(crate) fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            decoder: None,
            pass_frames: 0,
        }
    }

    /// Appends exactly `frames` frames, starting the track again whenever it ends.
    pub(crate) fn read(&mut self, frames: usize, out: &mut Vec<f32>) -> Result<()> {
        let mut got = 0;
        while got < frames {
            let decoder = match &mut self.decoder {
                Some(d) => d,
                None => {
                    self.pass_frames = 0;
                    self.decoder.insert(Decoder::open(&self.path, 0)?)
                }
            };
            let ask = frames - got;
            let n = decoder.read(ask, out)?;
            got += n;
            self.pass_frames += n;
            if n < ask {
                self.decoder = None;
                if self.pass_frames == 0 {
                    bail!("the music track has no audio");
                }
            }
        }
        Ok(())
    }
}

/// Lowers the music by 12 dB while a voice is above -32 dBFS.
#[derive(Debug)]
pub(crate) struct Ducker {
    env: f32,
    gain: f32,
}

impl Default for Ducker {
    fn default() -> Self {
        Self {
            env: 0.0,
            gain: 1.0,
        }
    }
}

impl Ducker {
    /// Adds `music` (as long as `mix`) under `mix`, ducked by `voice` when given.
    pub(crate) fn process(
        &mut self,
        mix: &mut [f32],
        voice: Option<&[f32]>,
        music: &[f32],
        music_gain: f32,
    ) {
        let thresh = 10.0f32.powf(-32.0 / 20.0);
        let duck_floor = 10.0f32.powf(-12.0 / 20.0);
        let atk = (-1.0f32 / (0.150 * SAMPLE_RATE as f32)).exp();
        let rel = (-1.0f32 / (0.600 * SAMPLE_RATE as f32)).exp();
        let frames = mix.len() / CHANNELS;
        for i in 0..frames {
            if let Some(v) = voice.and_then(|v| v.get(i * CHANNELS..i * CHANNELS + 2)) {
                let level = v[0].abs().max(v[1].abs());
                self.env = 0.995 * self.env + 0.005 * level;
                let target = if self.env > thresh { duck_floor } else { 1.0 };
                let c = if target < self.gain { atk } else { rel };
                self.gain = c * self.gain + (1.0 - c) * target;
            }
            let g = music_gain * self.gain;
            mix[i * CHANNELS] += music[i * CHANNELS] * g;
            mix[i * CHANNELS + 1] += music[i * CHANNELS + 1] * g;
        }
    }
}

/// Opus at 160 kbit/s, written as blocks arrive.
pub(crate) struct OpusEncoder {
    helper: Helper,
    stdin: Option<ChildStdin>,
}

impl OpusEncoder {
    pub(crate) fn open(out: &Path) -> Result<Self> {
        let mut cmd = ffmpeg_command();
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
            "-c:a",
            "libopus",
            "-b:a",
            "160k",
        ])
        .arg(out)
        .stdin(Stdio::piped())
        .stdout(Stdio::null());
        let mut helper = Helper::spawn(&mut cmd, "ffmpeg opus encode")?;
        let stdin = Some(helper.stdin()?);
        Ok(Self { helper, stdin })
    }

    pub(crate) fn write(&mut self, pcm: &[f32]) -> Result<()> {
        let stdin = self.stdin.as_mut().context("the opus encoder is closed")?;
        write_pcm_f32le(stdin, pcm).context("failed writing PCM to ffmpeg")
    }

    pub(crate) fn finish(mut self) -> Result<()> {
        drop(self.stdin.take());
        self.helper.finish()
    }
}
