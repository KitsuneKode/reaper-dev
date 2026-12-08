use crate::project::{
    BackdropConfig, CaptionCue, CaptionStyle, CaptionWord, ChapterMarker, FrameStyle, SpeedRamp,
    VideoProject, WebcamConfig,
};
use crate::telemetry::ZoomKeyframe;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CutSuggestion {
    pub start_ms: u64,
    pub end_ms: u64,
    pub reason: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptWord {
    pub word: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalyzeOptions {
    #[serde(default = "default_noise_db")]
    pub noise_db: f64,
    #[serde(default = "default_min_silence_s")]
    pub min_silence_s: f64,
    #[serde(default = "default_margin_ms")]
    pub keep_margin_ms: u64,
    #[serde(default)]
    pub apply: bool,
    #[serde(default)]
    pub transcript: Vec<TranscriptWord>,
}

fn default_noise_db() -> f64 {
    -34.0
}
fn default_min_silence_s() -> f64 {
    0.65
}
fn default_margin_ms() -> u64 {
    180
}

impl Default for AnalyzeOptions {
    fn default() -> Self {
        Self {
            noise_db: default_noise_db(),
            min_silence_s: default_min_silence_s(),
            keep_margin_ms: default_margin_ms(),
            apply: false,
            transcript: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisReport {
    pub cuts: Vec<CutSuggestion>,
    pub chapters: Vec<ChapterMarker>,
    pub total_saved_ms: u64,
    pub applied: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AgentVideoPatch {
    pub title: Option<String>,
    pub transition: Option<String>,
    pub speed: Option<f64>,
    pub trim_start_ms: Option<u64>,
    pub trim_end_ms: Option<u64>,
    pub cuts: Option<Vec<[u64; 2]>>,
    pub keep_pause_near_ms: Option<u64>,
    pub clear_cuts: Option<bool>,
    pub zooms: Option<Vec<ZoomKeyframe>>,
    pub chapters: Option<Vec<ChapterMarker>>,
    pub backdrop: Option<BackdropConfig>,
    pub frame: Option<FrameStyle>,
    pub webcam: Option<WebcamConfig>,
    pub smooth_cursor: Option<bool>,
    pub click_ripples: Option<bool>,
    pub show_keystrokes: Option<bool>,
    pub cursor_style: Option<String>,
    pub speed_ramps: Option<Vec<SpeedRamp>>,
    pub captions: Option<Vec<CaptionCue>>,
    pub show_captions: Option<bool>,
    #[serde(default)]
    pub caption_style: Option<CaptionStyle>,
    #[serde(default)]
    pub audio_mix: Option<reaper_audio::AudioMixConfig>,
}

const FILLER_WORDS: &[&str] = &["um", "uh", "uhh", "umm", "erm", "hmm", "ah", "ahh"];

pub fn parse_silencedetect_stderr(
    stderr: &str,
    duration_ms: u64,
    keep_margin_ms: u64,
) -> Vec<CutSuggestion> {
    let mut raw_spans: Vec<(u64, u64)> = Vec::new();
    let mut open_start: Option<u64> = None;

    for line in stderr.lines() {
        if let Some(pos) = line.find("silence_start:") {
            let val_s = line[pos + "silence_start:".len()..]
                .split_whitespace()
                .next()
                .unwrap_or("");
            if let Ok(sec) = val_s.parse::<f64>() {
                open_start = Some((sec.max(0.0) * 1000.0).round() as u64);
            }
        } else if let Some(pos) = line.find("silence_end:") {
            let val_s = line[pos + "silence_end:".len()..]
                .split('|')
                .next()
                .unwrap_or("")
                .trim();
            if let Ok(sec) = val_s.parse::<f64>() {
                let end_ms = (sec.max(0.0) * 1000.0).round() as u64;
                let start_ms = open_start.take().unwrap_or(0);
                if end_ms > start_ms {
                    raw_spans.push((start_ms, end_ms));
                }
            }
        }
    }
    if let Some(s) = open_start {
        if duration_ms > s {
            raw_spans.push((s, duration_ms));
        }
    }

    let mut out = Vec::new();
    for (s, e) in raw_spans {
        let is_edge_start = s <= 150;
        let is_edge_end = duration_ms > 0 && e + 150 >= duration_ms;
        let cut_s = if is_edge_start {
            s
        } else {
            s.saturating_add(keep_margin_ms)
        };
        let cut_e = if is_edge_end {
            e
        } else {
            e.saturating_sub(keep_margin_ms)
        };
        if cut_e > cut_s + 220 {
            let secs = (cut_e - cut_s) as f64 / 1000.0;
            let reason = if is_edge_start {
                "dead_intro"
            } else if is_edge_end {
                "dead_outro"
            } else {
                "silence"
            };
            out.push(CutSuggestion {
                start_ms: cut_s,
                end_ms: cut_e,
                reason: reason.into(),
                label: format!("Silence ({secs:.1}s)"),
            });
        }
    }
    out
}

pub fn detect_filler_cuts(words: &[TranscriptWord]) -> Vec<CutSuggestion> {
    let mut cuts = Vec::new();
    for w in words {
        let norm = w
            .word
            .trim()
            .trim_matches(|c: char| !c.is_ascii_alphanumeric())
            .to_ascii_lowercase();
        if FILLER_WORDS.contains(&norm.as_str()) && w.end_ms > w.start_ms + 80 {
            cuts.push(CutSuggestion {
                start_ms: w.start_ms.saturating_sub(30),
                end_ms: w.end_ms.saturating_add(30),
                reason: "filler".into(),
                label: format!("Filler \"{}\"", norm),
            });
        }
    }
    cuts
}

pub fn merge_cut_ranges(mut cuts: Vec<CutSuggestion>) -> Vec<CutSuggestion> {
    cuts.sort_by_key(|c| c.start_ms);
    let mut merged: Vec<CutSuggestion> = Vec::new();
    for c in cuts {
        if let Some(last) = merged.last_mut() {
            if c.start_ms <= last.end_ms + 120 {
                last.end_ms = last.end_ms.max(c.end_ms);
                if last.reason != c.reason {
                    last.reason = "cleanup".into();
                    last.label = "Silence & filler".into();
                }
                continue;
            }
        }
        merged.push(c);
    }
    merged
}

pub fn suggest_chapters(project: &VideoProject) -> Vec<ChapterMarker> {
    if !project.chapters.is_empty() {
        return project.chapters.clone();
    }
    let mut chapters = vec![ChapterMarker {
        t_ms: 0,
        title: "Intro".into(),
    }];
    for (idx, z) in project.zooms.iter().enumerate() {
        chapters.push(ChapterMarker {
            t_ms: z.start_ms,
            title: format!("Highlight {}", idx + 1),
        });
    }
    chapters.sort_by_key(|c| c.t_ms);
    chapters.dedup_by(|a, b| a.t_ms.abs_diff(b.t_ms) < 500);
    chapters
}

fn preferred_speech_audio_map(project: &VideoProject) -> String {
    if let Some(idx) = project.audio_tracks.iter().position(|r| r == "mic") {
        return format!("0:a:{idx}");
    }
    if let Some(idx) = project.audio_tracks.iter().position(|r| r == "mix") {
        return format!("0:a:{idx}");
    }
    "0:a:0".into()
}

fn coalesce_voiced_spans(
    spans: Vec<(u64, u64)>,
    max_gap_ms: u64,
    max_chunk_ms: u64,
) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (s, e) in spans {
        if let Some(last) = out.last_mut() {
            if s.saturating_sub(last.1) <= max_gap_ms && e.saturating_sub(last.0) <= max_chunk_ms {
                last.1 = last.1.max(e);
                continue;
            }
        }
        out.push((s, e));
    }
    out
}

pub fn analyze_video_project(
    project: &VideoProject,
    opts: &AnalyzeOptions,
) -> Result<AnalysisReport, String> {
    let mut cuts = Vec::new();
    if project.video_path.is_empty() || !Path::new(&project.video_path).exists() {
        return Err("source video file does not exist for silence analysis".into());
    }
    let noise = opts.noise_db.clamp(-60.0, -10.0);
    let min_d = opts.min_silence_s.clamp(0.2, 5.0);
    let filter = format!("silencedetect=noise={noise:.1}dB:d={min_d:.2}");
    let audio_map = preferred_speech_audio_map(project);
    let out = crate::capture::pdeathsig_command("ffmpeg")
        .args([
            "-hide_banner",
            "-i",
            &project.video_path,
            "-map",
            &audio_map,
            "-vn",
            "-af",
            &filter,
            "-f",
            "null",
            "-",
        ])
        .output()
        .map_err(|e| format!("ffmpeg silencedetect failed: {e}"))?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        if stderr.contains("does not contain any stream")
            || stderr.contains("Output file does not contain any stream")
        {
            return Err("recording has no audio track to analyze".into());
        }
        let tail = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("decode error");
        return Err(format!("silence analysis failed: {tail}"));
    }
    cuts.extend(parse_silencedetect_stderr(
        &stderr,
        project.duration_ms,
        opts.keep_margin_ms,
    ));
    if !opts.transcript.is_empty() {
        cuts.extend(detect_filler_cuts(&opts.transcript));
    }
    let merged = merge_cut_ranges(cuts);
    let total_saved_ms = merged
        .iter()
        .map(|c| c.end_ms.saturating_sub(c.start_ms))
        .sum();
    let chapters = suggest_chapters(project);
    Ok(AnalysisReport {
        cuts: merged,
        chapters,
        total_saved_ms,
        applied: opts.apply,
    })
}

pub fn apply_agent_patch(project: &mut VideoProject, patch: AgentVideoPatch) {
    if let Some(t) = patch.title {
        if !t.trim().is_empty() {
            project.title = t;
        }
    }
    if let Some(tr) = patch.transition {
        if matches!(tr.as_str(), "cut" | "fade" | "dissolve" | "zoom-punch") {
            project.transition = tr;
        }
    }
    if let Some(sp) = patch.speed {
        project.trim.speed = sp.clamp(0.5, 4.0);
    }
    if let Some(s) = patch.trim_start_ms {
        project.trim.start_ms = s.min(project.duration_ms);
    }
    if let Some(e) = patch.trim_end_ms {
        let dur = project.duration_ms.max(250);
        let lo = project.trim.start_ms.saturating_add(250).min(dur);
        project.trim.end_ms = e.clamp(lo, dur);
    }
    if patch.clear_cuts == Some(true) {
        project.trim.cuts.clear();
    }
    if let Some(cuts) = patch.cuts {
        project.trim.cuts = cuts.into_iter().filter(|[a, b]| b > a).collect();
    }
    if let Some(keep_ms) = patch.keep_pause_near_ms {
        project
            .trim
            .cuts
            .retain(|[a, b]| !(keep_ms + 450 >= *a && keep_ms <= *b + 450));
    }
    if let Some(zooms) = patch.zooms {
        project.zooms = zooms;
    }
    if let Some(chapters) = patch.chapters {
        project.chapters = chapters;
    }
    if let Some(bg) = patch.backdrop {
        project.backdrop = bg;
    }
    if let Some(fr) = patch.frame {
        project.frame = fr;
    }
    if let Some(wc) = patch.webcam {
        project.webcam = wc;
    }
    if let Some(sc) = patch.smooth_cursor {
        project.smooth_cursor = sc;
    }
    if let Some(cr) = patch.click_ripples {
        project.click_ripples = cr;
    }
    if let Some(sk) = patch.show_keystrokes {
        project.show_keystrokes = sk;
    }
    if let Some(cs) = patch.cursor_style {
        if matches!(cs.as_str(), "default" | "pointer" | "ibeam" | "dot") {
            project.cursor_style = cs;
        }
    }
    if let Some(ramps) = patch.speed_ramps {
        project.trim.speed_ramps = ramps
            .into_iter()
            .filter(|r| r.end_ms > r.start_ms && r.speed.is_finite())
            .collect();
    }
    if let Some(captions) = patch.captions {
        project.captions = captions;
    }
    if let Some(sc) = patch.show_captions {
        project.show_captions = sc;
    }
    if let Some(style) = patch.caption_style {
        project.caption_style = style;
    }
    if let Some(mix) = patch.audio_mix {
        project.audio_mix = mix;
    }
}

/// Splits a transcribed phrase over `[start_ms, end_ms]` into readable multi-word cues
/// with proportional per-word timing for animated highlight captions.
pub fn build_caption_cues_for_span(
    start_ms: u64,
    end_ms: u64,
    text: &str,
    max_words_per_cue: usize,
    id_offset: usize,
) -> Vec<CaptionCue> {
    let words: Vec<&str> = text.split_whitespace().filter(|w| !w.is_empty()).collect();
    if words.is_empty() || end_ms <= start_ms {
        return Vec::new();
    }
    let chunk_size = max_words_per_cue.max(1);
    let total_chars: usize = words.iter().map(|w| w.chars().count().max(1)).sum();
    let total_dur = (end_ms - start_ms) as f64;
    let mut timed_words = Vec::with_capacity(words.len());
    let mut cursor_chars = 0usize;
    for w in &words {
        let len = w.chars().count().max(1);
        let ws = start_ms + ((cursor_chars as f64 / total_chars as f64) * total_dur).round() as u64;
        cursor_chars += len;
        let we = start_ms + ((cursor_chars as f64 / total_chars as f64) * total_dur).round() as u64;
        timed_words.push(CaptionWord {
            word: (*w).to_string(),
            start_ms: ws.min(end_ms),
            end_ms: we.max(ws + 40).min(end_ms),
        });
    }
    timed_words
        .chunks(chunk_size)
        .enumerate()
        .map(|(i, chunk)| {
            let cue_start = chunk.first().map_or(start_ms, |w| w.start_ms);
            let cue_end = chunk.last().map_or(end_ms, |w| w.end_ms);
            let cue_text = chunk
                .iter()
                .map(|w| w.word.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            CaptionCue {
                id: format!("cap-{}", id_offset + i + 1),
                start_ms: cue_start,
                end_ms: cue_end.max(cue_start + 120),
                text: cue_text,
                words: chunk.to_vec(),
            }
        })
        .collect()
}

/// Converts detected silence spans into voiced speech spans within `[0, duration_ms]`.
pub fn voiced_spans_from_silences(silences: &[CutSuggestion], duration_ms: u64) -> Vec<(u64, u64)> {
    if duration_ms == 0 {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let mut cursor = 0u64;
    for s in silences {
        let a = s.start_ms.min(duration_ms);
        let b = s.end_ms.min(duration_ms);
        if a > cursor + 180 {
            spans.push((cursor, a));
        }
        cursor = cursor.max(b);
    }
    if duration_ms > cursor + 180 {
        spans.push((cursor, duration_ms));
    }
    if spans.is_empty() && duration_ms >= 200 {
        spans.push((0, duration_ms));
    }
    // Split spans longer than 8s into comfortable chunks for local STT models.
    let mut chunked = Vec::new();
    for (a, b) in spans {
        let mut s = a;
        while s < b {
            let e = (s + 8_000).min(b);
            if e > s + 180 {
                chunked.push((s, e));
            }
            s = e;
        }
    }
    chunked
}

/// Every local speech-to-text tool installed, best first: `voxtype` (warm daemon, word
/// times), then `whisper-cli`, then `whisper`.
fn find_stt_engines() -> Vec<(&'static str, std::path::PathBuf)> {
    let mut found = Vec::new();
    'names: for name in ["voxtype", "whisper-cli", "whisper"] {
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let cand = dir.join(name);
                if cand.is_file() {
                    found.push((name, cand));
                    continue 'names;
                }
            }
        }
        if let Some(home) = dirs::home_dir() {
            let local = home.join(".local/bin").join(name);
            if local.is_file() {
                found.push((name, local));
            }
        }
    }
    found
}

/// One slice's transcript: its text, its words on the recording's timeline, and whether
/// those word times came from the decoder.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SliceTranscript {
    pub text: String,
    pub words: Vec<CaptionWord>,
    pub precise: bool,
}

/// Runs `run` with the first engine in `engines`; when it fails and another engine is
/// left, that engine is dropped for the rest of the job and the next one is tried, so a
/// voxtype without `--json` or a whisper-cli without a model costs one attempt.
pub fn transcribe_with_fallback<F>(
    engines: &mut Vec<(&'static str, std::path::PathBuf)>,
    mut run: F,
) -> Result<SliceTranscript, String>
where
    F: FnMut(&str, &Path) -> Result<SliceTranscript, String>,
{
    loop {
        let Some((engine, bin)) = engines.first().cloned() else {
            return Err("no speech-to-text tool is left to try".into());
        };
        match run(engine, &bin) {
            Ok(transcript) => return Ok(transcript),
            Err(error) if engines.len() > 1 => {
                eprintln!("reaper: {engine} failed ({error}); trying {}", engines[1].0);
                engines.remove(0);
            }
            Err(error) => return Err(error),
        }
    }
}

fn find_whisper_model() -> Option<std::path::PathBuf> {
    for env_key in ["REAPER_WHISPER_MODEL", "WHISPER_MODEL", "WHISPER_CPP_MODEL"] {
        if let Ok(val) = std::env::var(env_key) {
            let p = std::path::PathBuf::from(val);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let mut dirs_to_check = Vec::new();
    if let Some(home) = dirs::home_dir() {
        dirs_to_check.push(home.join(".local/share/reaper/models"));
        dirs_to_check.push(home.join(".local/share/whisper.cpp"));
        dirs_to_check.push(home.join(".local/share/whisper"));
        dirs_to_check.push(home.join(".cache/whisper.cpp"));
        dirs_to_check.push(home.join(".cache/whisper"));
    }
    dirs_to_check.push(std::path::PathBuf::from("/usr/share/whisper.cpp"));
    dirs_to_check.push(std::path::PathBuf::from("/usr/share/whisper.cpp/models"));
    for dir in dirs_to_check {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut candidates: Vec<std::path::PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension().and_then(|e| e.to_str()) == Some("bin")
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("ggml-"))
            })
            .collect();
        candidates.sort();
        if let Some(best) = candidates.into_iter().next() {
            return Some(best);
        }
    }
    None
}

pub fn parse_whisper_json_words(raw_json: &str, base_ms: u64, end_ms: u64) -> Vec<CaptionWord> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json) else {
        return Vec::new();
    };
    let Some(segments) = val.get("transcription").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for seg in segments {
        if let Some(tokens) = seg.get("tokens").and_then(|v| v.as_array()) {
            for tok in tokens {
                let text = tok.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let trimmed = text.trim();
                if trimmed.is_empty()
                    || (trimmed.starts_with('[') && trimmed.ends_with(']'))
                    || (trimmed.starts_with('<') && trimmed.ends_with('>'))
                {
                    continue;
                }
                let off_from = tok
                    .get("offsets")
                    .and_then(|o| o.get("from"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let off_to = tok
                    .get("offsets")
                    .and_then(|o| o.get("to"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(off_from + 80);
                let ws = base_ms.saturating_add(off_from).min(end_ms);
                let we = base_ms.saturating_add(off_to).max(ws + 40).min(end_ms);
                if text.starts_with(' ') || out.is_empty() {
                    out.push(CaptionWord {
                        word: trimmed.to_string(),
                        start_ms: ws,
                        end_ms: we,
                    });
                } else if let Some(prev) = out.last_mut() {
                    prev.word.push_str(trimmed);
                    prev.end_ms = prev.end_ms.max(we);
                }
            }
            continue;
        }
        let text = transcript_text(seg.get("text").and_then(|v| v.as_str()).unwrap_or(""));
        if text.is_empty() {
            continue;
        }
        let off_from = seg
            .get("offsets")
            .and_then(|o| o.get("from"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let off_to = seg
            .get("offsets")
            .and_then(|o| o.get("to"))
            .and_then(|v| v.as_u64())
            .unwrap_or(off_from + 200);
        let ws = base_ms.saturating_add(off_from).min(end_ms);
        let we = base_ms.saturating_add(off_to).max(ws + 80).min(end_ms);
        for cue in build_caption_cues_for_span(ws, we, &text, 64, 0) {
            out.extend(cue.words);
        }
    }
    out
}

pub fn build_caption_cues_from_words(
    words: Vec<CaptionWord>,
    max_words_per_cue: usize,
    id_offset: usize,
) -> Vec<CaptionCue> {
    if words.is_empty() {
        return Vec::new();
    }
    let chunk_size = max_words_per_cue.max(1);
    let mut cues = Vec::new();
    let mut current: Vec<CaptionWord> = Vec::new();
    for word in words {
        let ends_sentence = word
            .word
            .chars()
            .last()
            .is_some_and(|c| matches!(c, '.' | '!' | '?' | ';' | ':'));
        let pause_gap = current
            .last()
            .is_some_and(|prev| word.start_ms.saturating_sub(prev.end_ms) >= 480);
        if !current.is_empty() && (current.len() >= chunk_size || pause_gap) {
            let cue_start = current.first().map_or(0, |w| w.start_ms);
            let cue_end = current.last().map_or(cue_start + 120, |w| w.end_ms);
            let cue_text = current
                .iter()
                .map(|w| w.word.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            cues.push(CaptionCue {
                id: format!("cap-{}", id_offset + cues.len() + 1),
                start_ms: cue_start,
                end_ms: cue_end.max(cue_start + 120),
                text: cue_text,
                words: std::mem::take(&mut current),
            });
        }
        current.push(word);
        if ends_sentence && current.len() >= 3 {
            let cue_start = current.first().map_or(0, |w| w.start_ms);
            let cue_end = current.last().map_or(cue_start + 120, |w| w.end_ms);
            let cue_text = current
                .iter()
                .map(|w| w.word.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            cues.push(CaptionCue {
                id: format!("cap-{}", id_offset + cues.len() + 1),
                start_ms: cue_start,
                end_ms: cue_end.max(cue_start + 120),
                text: cue_text,
                words: std::mem::take(&mut current),
            });
        }
    }
    if !current.is_empty() {
        let cue_start = current.first().map_or(0, |w| w.start_ms);
        let cue_end = current.last().map_or(cue_start + 120, |w| w.end_ms);
        let cue_text = current
            .iter()
            .map(|w| w.word.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        cues.push(CaptionCue {
            id: format!("cap-{}", id_offset + cues.len() + 1),
            start_ms: cue_start,
            end_ms: cue_end.max(cue_start + 120),
            text: cue_text,
            words: current,
        });
    }
    cues
}

fn transcribe_wav_slice(
    engine: &str,
    bin: &Path,
    wav_path: &Path,
    start_ms: u64,
    end_ms: u64,
) -> Result<SliceTranscript, String> {
    if engine == "voxtype" {
        let budget = crate::voxtype::budget_for(end_ms.saturating_sub(start_ms));
        let t =
            crate::voxtype::transcribe_file(bin, wav_path, budget).map_err(|e| e.to_string())?;
        let words = t.caption_words(start_ms, end_ms);
        let text = if t.text.trim().is_empty() {
            words
                .iter()
                .map(|w| w.word.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            transcript_text(&t.text)
        };
        return Ok(SliceTranscript {
            text,
            precise: t.timing_source.is_precise() && !t.words.is_empty(),
            words,
        });
    }
    let mut cmd = crate::capture::pdeathsig_command(&bin.to_string_lossy());
    let json_prefix = wav_path.with_extension("out");
    let json_path = wav_path.with_extension("out.json");
    match engine {
        "whisper-cli" => {
            let model = find_whisper_model().ok_or_else(|| {
                "whisper-cli needs a GGML model (set REAPER_WHISPER_MODEL or place ggml-*.bin in ~/.local/share/whisper.cpp)".to_string()
            })?;
            cmd.arg("-m")
                .arg(model)
                .args(["-np", "-ojf", "-sow", "-ml", "1", "-f"])
                .arg(wav_path)
                .arg("-of")
                .arg(&json_prefix);
        }
        _ => {
            cmd.arg(wav_path).args(["--output_format", "txt"]);
            if let Some(dir) = wav_path.parent() {
                cmd.arg("--output_dir").arg(dir).current_dir(dir);
            }
        }
    }
    let out = cmd
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("failed running {engine}: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("{engine} failed: {}", stderr.trim()));
    }
    if engine == "whisper-cli" {
        if let Ok(raw_json) = std::fs::read_to_string(&json_path) {
            let words = parse_whisper_json_words(&raw_json, start_ms, end_ms);
            if !words.is_empty() {
                let text = words
                    .iter()
                    .map(|w| w.word.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                return Ok(SliceTranscript {
                    text,
                    words,
                    precise: true,
                });
            }
        }
    }
    Ok(SliceTranscript {
        text: transcript_text(&String::from_utf8_lossy(&out.stdout)),
        words: Vec::new(),
        precise: false,
    })
}

const FRAME_MS: u64 = 20;
const CHUNK_MIN_MS: u64 = 3_000;
const CHUNK_TARGET_MS: u64 = 6_000;
const CHUNK_MAX_MS: u64 = 14_000;
const CHUNK_OVERLAP_MS: u64 = 1_500;
const VALLEY_MIN_FRAMES: usize = 8; // 160 ms
const VALLEY_DROP_DB: f64 = 10.0;
const QUIET_FLOOR_MIN_DB: f64 = -70.0;

/// Computes DC-offset-removed RMS energy in dBFS per 20 ms frame (adapted from Hex's
/// `pause_segmenter.rs` so built-in mics with DC bias don't pin energy to the floor).
pub fn frame_levels_db(pcm: &[i16], sample_rate: u32) -> Vec<f64> {
    let spf = ((sample_rate as u64 * FRAME_MS) / 1000).max(1) as usize;
    if pcm.len() < spf {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(pcm.len() / spf);
    for frame in pcm.chunks_exact(spf) {
        let mean = frame.iter().map(|&s| s as f64).sum::<f64>() / spf as f64;
        let power = frame
            .iter()
            .map(|&s| {
                let d = (s as f64 - mean) / 32768.0;
                d * d
            })
            .sum::<f64>()
            / spf as f64;
        let db = if power > 1e-12 {
            10.0 * power.log10()
        } else {
            -120.0
        };
        out.push(db);
    }
    out
}

/// Plans speech chunks for a voiced span using Hex's 3 s min / 6 s target / 14 s soft-valley
/// ceiling: prefers splitting at the quietest >=160 ms breath dip (>=10 dB below active speech),
/// falling back to a 1.5 s overlapped cut only when continuous speech exceeds 14 s.
pub fn plan_breath_chunks(
    span_start_ms: u64,
    span_end_ms: u64,
    pcm: &[i16],
    sample_rate: u32,
) -> Vec<(u64, u64)> {
    let dur = span_end_ms.saturating_sub(span_start_ms);
    if dur <= CHUNK_TARGET_MS || pcm.is_empty() {
        return vec![(span_start_ms, span_end_ms)];
    }
    let levels = frame_levels_db(pcm, sample_rate);
    if levels.len() < VALLEY_MIN_FRAMES * 2 {
        return vec![(span_start_ms, span_end_ms)];
    }
    // Estimate active speech level from the 75th percentile frame.
    let mut sorted = levels.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let active_db = sorted[(sorted.len() * 3) / 4].max(QUIET_FLOOR_MIN_DB + 12.0);
    let valley_thresh = (active_db - VALLEY_DROP_DB).max(QUIET_FLOOR_MIN_DB);

    let mut chunks = Vec::new();
    let mut cursor_ms = span_start_ms;
    while span_end_ms.saturating_sub(cursor_ms) > CHUNK_TARGET_MS {
        let rel_min = cursor_ms.saturating_sub(span_start_ms) + CHUNK_MIN_MS;
        let rel_target = cursor_ms.saturating_sub(span_start_ms) + CHUNK_TARGET_MS;
        let rel_max = (cursor_ms.saturating_sub(span_start_ms) + CHUNK_MAX_MS).min(dur);
        let f_min = (rel_min / FRAME_MS) as usize;
        let f_max = ((rel_max / FRAME_MS) as usize).min(levels.len());
        let f_target = (rel_target / FRAME_MS) as usize;

        // Find best contiguous >=160 ms breath valley inside [f_min, f_max).
        let mut best: Option<(usize, f64)> = None;
        let mut i = f_min;
        while i < f_max {
            if levels[i] <= valley_thresh {
                let run_start = i;
                let mut sum_db = 0.0;
                while i < f_max && levels[i] <= valley_thresh {
                    sum_db += levels[i];
                    i += 1;
                }
                let run_len = i - run_start;
                if run_len >= VALLEY_MIN_FRAMES {
                    let mid = run_start + run_len / 2;
                    let mean_db = sum_db / run_len as f64;
                    let dist_pen = (mid.abs_diff(f_target) as f64) * 0.04;
                    let score = mean_db + dist_pen;
                    if best.is_none_or(|(_, bs)| score < bs) {
                        best = Some((mid, score));
                    }
                }
            } else {
                i += 1;
            }
        }

        if let Some((mid_frame, _)) = best {
            let cut_ms = (span_start_ms + (mid_frame as u64) * FRAME_MS).min(span_end_ms);
            if cut_ms > cursor_ms + 200 {
                chunks.push((cursor_ms, cut_ms));
                cursor_ms = cut_ms;
                continue;
            }
        }
        // No breath valley before 14 s ceiling: hard-cut with overlap for seam stitching.
        let cut_ms = (cursor_ms + CHUNK_MAX_MS).min(span_end_ms);
        chunks.push((cursor_ms, cut_ms));
        if cut_ms >= span_end_ms {
            break;
        }
        cursor_ms = cut_ms.saturating_sub(CHUNK_OVERLAP_MS);
    }
    if span_end_ms > cursor_ms + 180 {
        chunks.push((cursor_ms, span_end_ms));
    }
    chunks
}

fn norm_word(w: &str) -> String {
    w.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Stitches timed words from an overlapped next chunk onto `acc`, anchoring on matching
/// normalized words inside the overlap window and stripping repeated boundary prefixes
/// (adapted from Hex's `meeting/transcript/seam.rs`).
pub fn stitch_overlapped_words(acc: &mut Vec<CaptionWord>, mut next: Vec<CaptionWord>) {
    if next.is_empty() {
        return;
    }
    if acc.is_empty() {
        acc.extend(next);
        return;
    }
    let last_end = acc.last().map_or(0, |w| w.end_ms);
    let next_start = next.first().map_or(u64::MAX, |w| w.start_ms);
    if next_start <= last_end + 350 {
        let tail_len = acc.len().min(8);
        let head_len = next.len().min(8);
        let tail_norm: Vec<String> = acc[acc.len() - tail_len..]
            .iter()
            .map(|w| norm_word(&w.word))
            .collect();
        let head_norm: Vec<String> = next[..head_len]
            .iter()
            .map(|w| norm_word(&w.word))
            .collect();
        // Longest suffix of `acc` matching a prefix of `next`.
        let max_k = tail_len.min(head_len);
        let mut drop_n = 0usize;
        for k in (1..=max_k).rev() {
            if tail_norm[tail_len - k..] == head_norm[..k]
                && tail_norm[tail_len - k..].iter().any(|s| !s.is_empty())
            {
                drop_n = k;
                break;
            }
        }
        if drop_n > 0 {
            next.drain(..drop_n);
        } else {
            // Timestamp midpoint fallback when overlap has minor spelling drift.
            let seam_ms = (next_start + last_end) / 2;
            acc.retain(|w| w.start_ms < seam_ms);
            next.retain(|w| w.start_ms >= seam_ms);
        }
    }
    acc.extend(next);
}

/// Detects Whisper phantom subtitle-credit hallucinations on quiet/edge clips.
pub fn is_hallucination_phrase(text: &str) -> bool {
    let norm = text
        .trim()
        .to_ascii_lowercase()
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string();
    if norm.is_empty() {
        return true;
    }
    matches!(
        norm.as_str(),
        "thanks for watching"
            | "thank you for watching"
            | "thanks for listening"
            | "thank you for listening"
            | "please subscribe"
            | "subscribe"
            | "blank audio"
            | "music"
            | "applause"
            | "you"
    ) || norm.starts_with("subtitles by ")
        || norm.starts_with("transcribed by ")
        || norm.starts_with("captioned by ")
}

fn read_wav_pcm_s16le(path: &Path) -> Option<Vec<i16>> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() < 44 {
        return None;
    }
    // Locate "data" subchunk cleanly instead of assuming fixed 44-byte header.
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        pos += 8;
        if id == b"data" {
            let end = (pos + size).min(bytes.len());
            let mut out = Vec::with_capacity((end - pos) / 2);
            for &pair in bytes[pos..end].as_chunks::<2>().0 {
                out.push(i16::from_le_bytes(pair));
            }
            return Some(out);
        }
        pos = pos.saturating_add(size + (size % 2));
    }
    None
}

pub fn transcript_text(stdout: &str) -> String {
    let joined = stdout
        .lines()
        .map(|line| {
            let mut rest = line.trim();
            while let Some(after) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
                rest = after.1.trim_start();
            }
            rest.trim()
        })
        .filter(|l| !l.is_empty() && !l.to_ascii_lowercase().starts_with("detected language:"))
        .collect::<Vec<_>>()
        .join(" ");
    if is_hallucination_phrase(&joined) {
        String::new()
    } else {
        joined
    }
}

/// Runs local speech-to-text across voiced spans to produce timed caption cues with
/// per-word highlight timing: the warm `voxtype transcribe --json --words` first, falling
/// back to `whisper-cli` / `whisper` when voxtype is missing or fails.
pub fn transcribe_video_project(project: &VideoProject) -> Result<Vec<CaptionCue>, String> {
    if project.video_path.is_empty() || !Path::new(&project.video_path).exists() {
        return Err("source video file does not exist for transcription".into());
    }
    let mut engines = find_stt_engines();
    if engines.is_empty() {
        return Err("No local speech-to-text tool found (install voxtype or whisper-cli)".into());
    }
    let silences = analyze_video_project(
        project,
        &AnalyzeOptions {
            noise_db: -36.0,
            min_silence_s: 0.45,
            keep_margin_ms: 80,
            apply: false,
            transcript: Vec::new(),
        },
    )
    .map(|r| r.cuts)
    .unwrap_or_default();
    let spans = coalesce_voiced_spans(
        voiced_spans_from_silences(&silences, project.duration_ms),
        1_500,
        25_000,
    );
    if spans.is_empty() {
        return Ok(Vec::new());
    }
    let tmp_dir =
        std::env::temp_dir().join(format!("reaper-stt-{}", uuid::Uuid::new_v4().simple()));
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&tmp_dir)
            .map_err(|e| format!("failed to create STT tmpdir: {e}"))?;
    }
    struct TmpCleanup(std::path::PathBuf);
    impl Drop for TmpCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = TmpCleanup(tmp_dir.clone());
    let audio_map = preferred_speech_audio_map(project);

    let mut all_words: Vec<CaptionWord> = Vec::new();
    let mut all_precise = true;
    let mut last_err = None;
    let mut slice_counter = 0usize;
    for (idx, (start_ms, end_ms)) in spans.into_iter().enumerate() {
        let span_wav = tmp_dir.join(format!("span-{idx}.wav"));
        let dur_s = (end_ms - start_ms) as f64 / 1000.0;
        let status = crate::capture::pdeathsig_command("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-ss",
                &format!("{:.3}", start_ms as f64 / 1000.0),
                "-t",
                &format!("{dur_s:.3}"),
                "-i",
                &project.video_path,
                "-map",
                &audio_map,
                "-vn",
                "-ac",
                "1",
                "-ar",
                "16000",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&span_wav)
            .status()
            .map_err(|e| format!("ffmpeg audio extract failed: {e}"))?;
        if !status.success() || !span_wav.exists() {
            last_err = Some(format!(
                "ffmpeg audio extract failed for segment {}..{}ms",
                start_ms, end_ms
            ));
            continue;
        }
        let sub_chunks = if end_ms.saturating_sub(start_ms) > CHUNK_TARGET_MS {
            read_wav_pcm_s16le(&span_wav)
                .map(|pcm| plan_breath_chunks(start_ms, end_ms, &pcm, 16_000))
                .unwrap_or_else(|| vec![(start_ms, end_ms)])
        } else {
            vec![(start_ms, end_ms)]
        };
        for (cs, ce) in sub_chunks {
            let wav = if cs == start_ms && ce == end_ms {
                span_wav.clone()
            } else {
                slice_counter += 1;
                let sub_wav = tmp_dir.join(format!("seg-{slice_counter}.wav"));
                let rel_s = (cs.saturating_sub(start_ms)) as f64 / 1000.0;
                let sub_dur_s = (ce.saturating_sub(cs)) as f64 / 1000.0;
                let sub_ok = crate::capture::pdeathsig_command("ffmpeg")
                    .args([
                        "-y",
                        "-loglevel",
                        "error",
                        "-ss",
                        &format!("{rel_s:.3}"),
                        "-t",
                        &format!("{sub_dur_s:.3}"),
                        "-i",
                    ])
                    .arg(&span_wav)
                    .args(["-c:a", "copy"])
                    .arg(&sub_wav)
                    .status()
                    .is_ok_and(|s| s.success() && sub_wav.exists());
                if !sub_ok {
                    continue;
                }
                sub_wav
            };
            let slice = transcribe_with_fallback(&mut engines, |engine, bin| {
                transcribe_wav_slice(engine, bin, &wav, cs, ce)
            });
            match slice {
                Ok(SliceTranscript {
                    text,
                    words: timed_words,
                    precise,
                }) => {
                    if !timed_words.is_empty() {
                        let joined: String = timed_words
                            .iter()
                            .map(|w| w.word.as_str())
                            .collect::<Vec<_>>()
                            .join(" ");
                        if !is_hallucination_phrase(&joined) {
                            all_precise &= precise;
                            stitch_overlapped_words(&mut all_words, timed_words);
                        }
                    } else if !text.is_empty() {
                        let approx: Vec<CaptionWord> =
                            build_caption_cues_for_span(cs, ce, &text, 64, 0)
                                .into_iter()
                                .flat_map(|c| c.words)
                                .collect();
                        all_precise = false;
                        stitch_overlapped_words(&mut all_words, approx);
                    }
                }
                Err(e) => last_err = Some(e),
            }
        }
    }
    let cues = crate::voxtype::group_cues(
        &all_words,
        crate::voxtype::CueRules::for_timing(all_precise),
        0,
    );
    match last_err {
        Some(e) if cues.is_empty() => Err(e),
        _ => Ok(cues),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{BackdropConfig, FrameStyle, VideoTrimRange, WebcamConfig};

    #[test]
    fn parses_silencedetect_with_natural_breath_margin_and_filler_words() {
        let log = "\
[silencedetect @ 0x1] silence_start: 0.000
[silencedetect @ 0x1] silence_end: 1.200 | silence_duration: 1.200
[silencedetect @ 0x1] silence_start: 4.500
[silencedetect @ 0x1] silence_end: 6.100 | silence_duration: 1.600
";
        let sil = parse_silencedetect_stderr(log, 10_000, 180);
        assert_eq!(sil.len(), 2);
        assert_eq!(sil[0].reason, "dead_intro");
        assert_eq!(sil[0].start_ms, 0);
        assert_eq!(sil[0].end_ms, 1020);
        assert_eq!(sil[1].reason, "silence");
        assert_eq!(sil[1].start_ms, 4680);
        assert_eq!(sil[1].end_ms, 5920);

        let fillers = detect_filler_cuts(&[
            TranscriptWord {
                word: "Just".into(),
                start_ms: 1200,
                end_ms: 1450,
            },
            TranscriptWord {
                word: "um,".into(),
                start_ms: 1500,
                end_ms: 1760,
            },
            TranscriptWord {
                word: "record".into(),
                start_ms: 1850,
                end_ms: 2200,
            },
        ]);
        assert_eq!(fillers.len(), 1);
        assert_eq!(fillers[0].reason, "filler");
    }

    #[test]
    fn agent_patch_can_keep_pause_and_set_transition() {
        let mut proj = VideoProject {
            id: "vid-ai".into(),
            revision: 1,
            title: "Take".into(),
            created_at: "2026-12-01T00:00:00Z".into(),
            video_path: "".into(),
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
            width: 1920,
            height: 1080,
            fps: 60,
            duration_ms: 20_000,
            backdrop: BackdropConfig::default(),
            frame: FrameStyle::default(),
            trim: VideoTrimRange {
                start_ms: 0,
                end_ms: 20_000,
                cuts: vec![[2000, 3200], [8000, 9400]],
                speed: 1.0,
                speed_ramps: vec![],
            },
            zooms: vec![],
            chapters: vec![],
            transition: "cut".into(),
            smooth_cursor: true,
            click_ripples: true,
            show_keystrokes: false,
            cursor_scale: 1.0,
            cursor_style: "default".into(),
            captions: vec![],
            show_captions: false,
            caption_style: CaptionStyle::default(),
            webcam: WebcamConfig::default(),
            audio_mix: reaper_audio::AudioMixConfig::default(),
            preview_audio_path: None,
            monitor_tracks: vec![],
            monitor_switches: vec![],
            monitor_transition_ms: 320,
            telemetry: None,
            format: None,
            watermark: None,
            min_reader: 0,
            annotations: Vec::new(),
            extra: serde_json::Map::new(),
        };
        apply_agent_patch(
            &mut proj,
            AgentVideoPatch {
                transition: Some("dissolve".into()),
                keep_pause_near_ms: Some(8500),
                ..Default::default()
            },
        );
        assert_eq!(proj.transition, "dissolve");
        assert_eq!(proj.trim.cuts, vec![[2000, 3200]]);
    }

    #[test]
    fn builds_word_timed_caption_cues_and_voiced_spans() {
        let cues = build_caption_cues_for_span(
            1_000,
            4_000,
            "Reaper renders crisp ten bit demos on Linux",
            4,
            0,
        );
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "Reaper renders crisp ten");
        assert_eq!(cues[1].text, "bit demos on Linux");
        assert_eq!(cues[0].words.len(), 4);
        assert!(cues[0].start_ms == 1_000 && cues[1].end_ms <= 4_000);

        let silences = vec![
            CutSuggestion {
                start_ms: 0,
                end_ms: 800,
                reason: "dead_intro".into(),
                label: "Intro".into(),
            },
            CutSuggestion {
                start_ms: 3_000,
                end_ms: 4_000,
                reason: "silence".into(),
                label: "Pause".into(),
            },
        ];
        let spans = voiced_spans_from_silences(&silences, 6_500);
        assert_eq!(spans, vec![(800, 3_000), (4_000, 6_500)]);

        assert_eq!(
            transcript_text(
                "[00:00.000 --> 00:02.000]  Hello there\n[BLANK_AUDIO]\n\n  general Kenobi \n[Music] [laughs] ok\n"
            ),
            "Hello there general Kenobi ok"
        );
        assert_eq!(transcript_text("[BLANK_AUDIO]\n"), "");
    }

    #[test]
    fn frame_levels_removes_dc_offset_and_distinguishes_speech_from_breath() {
        let sr = 16_000u32;
        let spf = 320usize; // 20 ms
                            // Constant DC bias of +4000 should still measure as silence (-120 dBFS).
        let mut pcm = vec![4000i16; spf * 5];
        // Active sine wave around DC +4000 (~-10 dBFS AC).
        for i in 0..(spf * 5) {
            let t = i as f64 / sr as f64;
            let ac = (2.0 * std::f64::consts::PI * 440.0 * t).sin() * 12_000.0;
            pcm.push((4000.0 + ac) as i16);
        }
        let levels = frame_levels_db(&pcm, sr);
        assert_eq!(levels.len(), 10);
        assert!(levels[..5].iter().all(|&db| db < -100.0));
        assert!(levels[5..].iter().all(|&db| db > -20.0));
    }

    #[test]
    fn breath_chunker_splits_at_valley_and_falls_back_with_overlap() {
        let sr = 16_000u32;
        let total_ms = 12_000u64;
        let total_samples = (sr as u64 * total_ms / 1000) as usize;
        // Continuous 440 Hz tone with a 300 ms breath dip centered around 6.0 s.
        let mut pcm = Vec::with_capacity(total_samples);
        for i in 0..total_samples {
            let ms = (i as u64 * 1000) / sr as u64;
            let amp = if (5_850..6_150).contains(&ms) {
                200.0
            } else {
                12_000.0
            };
            let t = i as f64 / sr as f64;
            pcm.push(((2.0 * std::f64::consts::PI * 440.0 * t).sin() * amp) as i16);
        }
        let chunks = plan_breath_chunks(1_000, 13_000, &pcm, sr);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].0, 1_000);
        assert!(
            (6_800..=7_200).contains(&chunks[0].1),
            "cut at {:?}",
            chunks[0]
        );
        assert_eq!(chunks[1].0, chunks[0].1);
        assert_eq!(chunks[1].1, 13_000);

        // Unbroken 18 s tone with no breath dip should hit 14 s ceiling + 1.5 s overlap.
        let long_samples = (sr as u64 * 18_000 / 1000) as usize;
        let long_pcm: Vec<i16> = (0..long_samples)
            .map(|i| {
                let t = i as f64 / sr as f64;
                ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 12_000.0) as i16
            })
            .collect();
        let overlapped = plan_breath_chunks(0, 18_000, &long_pcm, sr);
        assert_eq!(overlapped, vec![(0, 14_000), (12_500, 18_000)]);
    }

    #[test]
    fn stitches_overlapped_words_and_filters_hallucinations() {
        let mk = |w: &str, s: u64, e: u64| CaptionWord {
            word: w.into(),
            start_ms: s,
            end_ms: e,
        };
        let mut acc = vec![
            mk("reaper", 10_000, 10_400),
            mk("captures", 10_500, 11_000),
            mk("crisp", 11_100, 11_500),
            mk("demos.", 11_600, 12_000),
        ];
        let next = vec![
            mk("crisp", 11_120, 11_520),
            mk("demos", 11_610, 12_010),
            mk("on", 12_100, 12_300),
            mk("Linux", 12_350, 12_800),
        ];
        stitch_overlapped_words(&mut acc, next);
        let words: Vec<&str> = acc.iter().map(|w| w.word.as_str()).collect();
        assert_eq!(
            words,
            vec!["reaper", "captures", "crisp", "demos.", "on", "Linux"]
        );

        assert!(is_hallucination_phrase("Thanks for watching!"));
        assert!(is_hallucination_phrase("Subtitles by Amara.org"));
        assert!(is_hallucination_phrase("   "));
        assert!(!is_hallucination_phrase(
            "Thanks for watching the demo together"
        ));
        assert_eq!(transcript_text("Thanks for watching."), "");
    }

    #[test]
    fn a_failing_voxtype_falls_back_to_whisper_for_the_rest_of_the_job() {
        let mut engines = vec![
            ("voxtype", std::path::PathBuf::from("/x/voxtype")),
            ("whisper-cli", std::path::PathBuf::from("/x/whisper-cli")),
        ];
        let mut tried = Vec::new();
        let first = transcribe_with_fallback(&mut engines, |engine, _| {
            tried.push(engine.to_owned());
            if engine == "voxtype" {
                Err("voxtype failed: unexpected argument '--json'".into())
            } else {
                Ok(SliceTranscript {
                    text: "hello there".into(),
                    words: Vec::new(),
                    precise: false,
                })
            }
        });
        assert_eq!(first.map(|t| t.text).ok().as_deref(), Some("hello there"));
        assert_eq!(tried, ["voxtype", "whisper-cli"]);
        assert_eq!(engines.len(), 1, "voxtype isn't asked again");

        tried.clear();
        let second = transcribe_with_fallback(&mut engines, |engine, _| {
            tried.push(engine.to_owned());
            Err("whisper-cli failed: no model".into())
        });
        assert!(second.is_err());
        assert_eq!(tried, ["whisper-cli"]);
        assert_eq!(engines.len(), 1, "the last engine stays for the next slice");

        let mut warm = vec![("voxtype", std::path::PathBuf::from("/x/voxtype"))];
        let ok = transcribe_with_fallback(&mut warm, |_, _| {
            let t = crate::voxtype::parse_transcript(
                r#"{"text":"Ship it.","timing_source":"tdt","words":[{"word":"Ship","start_ms":0,"end_ms":200},{"word":"it.","start_ms":210,"end_ms":400}]}"#,
            )
            .map_err(|e| e.to_string())?;
            Ok(SliceTranscript {
                text: t.text.clone(),
                words: t.caption_words(1_000, 3_000),
                precise: t.timing_source.is_precise(),
            })
        });
        let ok = ok.unwrap_or_default();
        assert!(ok.precise);
        assert_eq!(ok.words[1].start_ms, 1_210);
        assert!(
            transcribe_with_fallback(&mut Vec::new(), |_, _| Ok(SliceTranscript::default()))
                .is_err()
        );
    }
}
