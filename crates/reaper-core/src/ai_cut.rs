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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SttModelEntry {
    pub id: String,
    pub filename: String,
    pub label: String,
    pub description: String,
    pub size_mb: u32,
    pub installed: bool,
    pub active: bool,
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SttCapabilities {
    pub active_engine: Option<String>,
    pub word_timestamps: bool,
    pub whisper_cli_installed: bool,
    pub models_dir: String,
    pub models: Vec<SttModelEntry>,
}

struct ModelCatalogSpec {
    id: &'static str,
    filename: &'static str,
    label: &'static str,
    description: &'static str,
    size_mb: u32,
    url: &'static str,
}

const WHISPER_MODEL_CATALOG: &[ModelCatalogSpec] = &[
    ModelCatalogSpec {
        id: "tiny.en-q5_1",
        filename: "ggml-tiny.en-q5_1.bin",
        label: "Tiny English",
        description: "Fastest · low RAM",
        size_mb: 32,
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.en-q5_1.bin",
    },
    ModelCatalogSpec {
        id: "base.en-q5_1",
        filename: "ggml-base.en-q5_1.bin",
        label: "Base English",
        description: "Recommended · fast & accurate",
        size_mb: 60,
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.en-q5_1.bin",
    },
    ModelCatalogSpec {
        id: "small.en-q5_1",
        filename: "ggml-small.en-q5_1.bin",
        label: "Small English",
        description: "High accuracy · technical terms",
        size_mb: 190,
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.en-q5_1.bin",
    },
    ModelCatalogSpec {
        id: "large-v3-turbo-q5_0",
        filename: "ggml-large-v3-turbo-q5_0.bin",
        label: "Large v3 Turbo",
        description: "Studio grade · multilingual",
        size_mb: 574,
        url:
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin",
    },
];

pub fn models_dir() -> std::path::PathBuf {
    crate::project::data_dir().join("models")
}

fn find_binary_in_path(name: &str) -> Option<std::path::PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        let local = home.join(".local/bin").join(name);
        if local.is_file() {
            return Some(local);
        }
    }
    None
}

fn find_stt_engine() -> Option<(&'static str, std::path::PathBuf)> {
    let whisper_cli = find_binary_in_path("whisper-cli");
    if let Some(bin) = whisper_cli.as_ref() {
        if find_whisper_model().is_some() {
            return Some(("whisper-cli", bin.clone()));
        }
    }
    for name in ["faster-whisper", "whisper", "voxtype"] {
        if let Some(bin) = find_binary_in_path(name) {
            return Some((name, bin));
        }
    }
    whisper_cli.map(|bin| ("whisper-cli", bin))
}

fn whisper_model_rank(name: &str) -> u8 {
    let lower = name.to_ascii_lowercase();
    if lower.contains("large-v3-turbo") {
        60
    } else if lower.contains("large") {
        50
    } else if lower.contains("medium") {
        40
    } else if lower.contains("small") {
        30
    } else if lower.contains("base") {
        20
    } else if lower.contains("tiny") {
        10
    } else {
        15
    }
}

fn whisper_search_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs_to_check = vec![models_dir()];
    if let Some(home) = dirs::home_dir() {
        dirs_to_check.push(home.join(".local/share/whisper.cpp"));
        dirs_to_check.push(home.join(".local/share/whisper"));
        dirs_to_check.push(home.join(".cache/whisper.cpp"));
        dirs_to_check.push(home.join(".cache/whisper"));
    }
    dirs_to_check.push(std::path::PathBuf::from("/usr/share/whisper.cpp"));
    dirs_to_check.push(std::path::PathBuf::from("/usr/share/whisper.cpp/models"));
    dirs_to_check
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
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    for dir in whisper_search_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.extension().and_then(|e| e.to_str()) == Some("bin")
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("ggml-"))
            {
                candidates.push(p);
            }
        }
    }
    candidates.sort_by(|a, b| {
        let ra = a
            .file_name()
            .and_then(|n| n.to_str())
            .map_or(0, whisper_model_rank);
        let rb = b
            .file_name()
            .and_then(|n| n.to_str())
            .map_or(0, whisper_model_rank);
        rb.cmp(&ra).then_with(|| a.cmp(b))
    });
    candidates.into_iter().next()
}

pub fn list_stt_capabilities() -> SttCapabilities {
    let active_model = find_whisper_model();
    let engine = find_stt_engine();
    let active_engine = engine.as_ref().map(|(name, _)| (*name).to_string());
    let word_timestamps = matches!(
        active_engine.as_deref(),
        Some("whisper-cli") | Some("faster-whisper") | Some("whisper")
    ) && (active_engine.as_deref() != Some("whisper-cli")
        || active_model.is_some());
    let search_dirs = whisper_search_dirs();
    let models = WHISPER_MODEL_CATALOG
        .iter()
        .map(|spec| {
            let found = search_dirs
                .iter()
                .map(|d| d.join(spec.filename))
                .find(|p| p.is_file());
            let active = found.is_some() && found == active_model;
            SttModelEntry {
                id: spec.id.to_string(),
                filename: spec.filename.to_string(),
                label: spec.label.to_string(),
                description: spec.description.to_string(),
                size_mb: spec.size_mb,
                installed: found.is_some(),
                active,
                path: found.map(|p| p.to_string_lossy().into_owned()),
            }
        })
        .collect();
    SttCapabilities {
        active_engine,
        word_timestamps,
        whisper_cli_installed: find_binary_in_path("whisper-cli").is_some(),
        models_dir: models_dir().to_string_lossy().into_owned(),
        models,
    }
}

pub fn download_whisper_model(model_id: &str) -> Result<SttModelEntry, String> {
    let spec = WHISPER_MODEL_CATALOG
        .iter()
        .find(|m| m.id == model_id)
        .ok_or_else(|| format!("unknown speech model id: {model_id}"))?;
    let dir = models_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("failed creating models directory: {e}"))?;
    let dest = dir.join(spec.filename);
    if !dest.is_file() {
        let part = dir.join(format!("{}.part", spec.filename));
        let status = crate::capture::pdeathsig_command("curl")
            .args(["-fsSL", "--retry", "2", "--max-time", "600", "-o"])
            .arg(&part)
            .arg(spec.url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .status()
            .map_err(|e| format!("failed launching curl for model download: {e}"))?;
        if !status.success() {
            let _ = std::fs::remove_file(&part);
            return Err(format!("download failed for {} ({status})", spec.label));
        }
        let len = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if len < 1024 * 1024 {
            let _ = std::fs::remove_file(&part);
            return Err("downloaded model file was unexpectedly small".into());
        }
        std::fs::rename(&part, &dest)
            .map_err(|e| format!("failed saving downloaded model: {e}"))?;
    }
    Ok(SttModelEntry {
        id: spec.id.to_string(),
        filename: spec.filename.to_string(),
        label: spec.label.to_string(),
        description: spec.description.to_string(),
        size_mb: spec.size_mb,
        installed: true,
        active: find_whisper_model().as_ref() == Some(&dest),
        path: Some(dest.to_string_lossy().into_owned()),
    })
}

pub fn parse_faster_whisper_json_words(
    raw_json: &str,
    base_ms: u64,
    end_ms: u64,
) -> Vec<CaptionWord> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json) else {
        return Vec::new();
    };
    let Some(segments) = val.get("segments").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for seg in segments {
        if let Some(words) = seg.get("words").and_then(|v| v.as_array()) {
            for w in words {
                let text = w
                    .get("word")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if text.is_empty() {
                    continue;
                }
                let start_s = w
                    .get("start")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0)
                    .max(0.0);
                let end_s = w
                    .get("end")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(start_s + 0.08)
                    .max(start_s);
                let ws = base_ms
                    .saturating_add((start_s * 1000.0).round() as u64)
                    .min(end_ms);
                let we = base_ms
                    .saturating_add((end_s * 1000.0).round() as u64)
                    .max(ws + 40)
                    .min(end_ms);
                out.push(CaptionWord {
                    word: text.to_string(),
                    start_ms: ws,
                    end_ms: we,
                });
            }
        }
    }
    out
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
) -> Result<(String, Vec<CaptionWord>), String> {
    let mut cmd = crate::capture::pdeathsig_command(&bin.to_string_lossy());
    let json_prefix = wav_path.with_extension("out");
    let json_path = wav_path.with_extension("out.json");
    match engine {
        "voxtype" => {
            cmd.args(["transcribe"]).arg(wav_path);
        }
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
            cmd.arg(wav_path)
                .args(["--output_format", "json", "--word_timestamps", "True"]);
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
                return Ok((text, words));
            }
        }
    } else if engine == "faster-whisper" || engine == "whisper" {
        let fw_json = wav_path.with_extension("json");
        if let Ok(raw_json) = std::fs::read_to_string(&fw_json) {
            let words = parse_faster_whisper_json_words(&raw_json, start_ms, end_ms);
            if !words.is_empty() {
                let text = words
                    .iter()
                    .map(|w| w.word.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                return Ok((text, words));
            }
        }
    }
    Ok((
        transcript_text(&String::from_utf8_lossy(&out.stdout)),
        Vec::new(),
    ))
}

pub fn transcript_text(stdout: &str) -> String {
    stdout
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
        .join(" ")
}

/// Runs local speech-to-text (`voxtype` / `whisper-cli`) across voiced spans to produce
/// timed caption cues with per-word highlight timing.
pub fn transcribe_video_project(project: &VideoProject) -> Result<Vec<CaptionCue>, String> {
    if project.video_path.is_empty() || !Path::new(&project.video_path).exists() {
        return Err("source video file does not exist for transcription".into());
    }
    let Some((engine, bin)) = find_stt_engine() else {
        return Err("No local speech-to-text tool found (install voxtype or whisper-cli)".into());
    };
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

    let mut cues = Vec::new();
    let mut last_err = None;
    for (idx, (start_ms, end_ms)) in spans.into_iter().enumerate() {
        let wav = tmp_dir.join(format!("seg-{idx}.wav"));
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
            .arg(&wav)
            .status()
            .map_err(|e| format!("ffmpeg audio extract failed: {e}"))?;
        if !status.success() || !wav.exists() {
            last_err = Some(format!(
                "ffmpeg audio extract failed for segment {}..{}ms",
                start_ms, end_ms
            ));
            continue;
        }
        match transcribe_wav_slice(engine, &bin, &wav, start_ms, end_ms) {
            Ok((text, timed_words)) => {
                let span_cues = if !timed_words.is_empty() {
                    build_caption_cues_from_words(timed_words, 7, cues.len())
                } else {
                    build_caption_cues_for_span(start_ms, end_ms, &text, 7, cues.len())
                };
                cues.extend(span_cues);
            }
            Err(e) => last_err = Some(e),
        }
    }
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
            masks: vec![],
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
}
