use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SttWord {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SttCue {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    pub words: Vec<SttWord>,
}

/// NDJSON progress events emitted by the `reaper-stt` sidecar over stdout.
/// The sidecar loads the Whisper model once per job (never reloading per chunk).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SttProgressEvent {
    ModelLoaded {
        engine: String,
        model_path: String,
        backend: String,
    },
    Progress {
        percent: u8,
        processed_ms: u64,
        total_ms: u64,
    },
    Cue {
        cue: SttCue,
    },
    Done {
        cues: Vec<SttCue>,
        elapsed_ms: u64,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SttJobRequest {
    pub input_media: PathBuf,
    pub model_path: Option<PathBuf>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default = "default_max_words")]
    pub max_words_per_cue: usize,
}

fn default_max_words() -> usize {
    7
}

pub fn emit_ndjson<W: Write>(writer: &mut W, event: &SttProgressEvent) -> std::io::Result<()> {
    serde_json::to_writer(&mut *writer, event)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    writer.write_all(b"\n")?;
    writer.flush()
}

/// Groups word-timed tokens into readable caption cues, breaking at sentence punctuation,
/// natural speech pauses (>= 650 ms), or `max_words`.
pub fn group_words_into_cues(words: &[SttWord], max_words: usize) -> Vec<SttCue> {
    let limit = max_words.clamp(2, 16);
    let mut cues = Vec::new();
    let mut buf: Vec<SttWord> = Vec::new();
    let flush = |buf: &mut Vec<SttWord>, cues: &mut Vec<SttCue>| {
        let (Some(first), Some(last)) = (buf.first(), buf.last()) else {
            return;
        };
        let text = buf
            .iter()
            .map(|w| w.text.trim())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !text.is_empty() {
            cues.push(SttCue {
                id: format!("cap-{}", cues.len() + 1),
                start_ms: first.start_ms,
                end_ms: last.end_ms.max(first.start_ms + 120),
                text,
                words: std::mem::take(buf),
            });
        } else {
            buf.clear();
        }
    };

    for word in words {
        let trimmed = word.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(prev) = buf.last() {
            let pause_gap = word.start_ms.saturating_sub(prev.end_ms);
            if pause_gap >= 650 || buf.len() >= limit {
                flush(&mut buf, &mut cues);
            }
        }
        let ends_sentence =
            trimmed.ends_with('.') || trimmed.ends_with('?') || trimmed.ends_with('!');
        buf.push(SttWord {
            start_ms: word.start_ms,
            end_ms: word.end_ms,
            text: trimmed.to_string(),
        });
        if ends_sentence && buf.len() >= 3 {
            flush(&mut buf, &mut cues);
        }
    }
    flush(&mut buf, &mut cues);
    cues
}

/// Simple energy-based VAD speech span detector on 16 kHz mono PCM samples (`f32` in `[-1, 1]`).
/// Returns `(start_ms, end_ms)` voiced intervals to skip long silences before Whisper decoding.
pub fn detect_voiced_spans(
    samples_16khz: &[f32],
    threshold: f32,
    min_silence_ms: u64,
) -> Vec<(u64, u64)> {
    const FRAME_SAMPLES: usize = 320; // 20 ms at 16 kHz
    const FRAME_MS: u64 = 20;
    let mut spans = Vec::new();
    let mut in_speech = false;
    let mut start_ms = 0u64;
    let mut last_voiced_ms = 0u64;

    for (idx, chunk) in samples_16khz.chunks(FRAME_SAMPLES).enumerate() {
        let t_ms = (idx as u64).saturating_mul(FRAME_MS);
        let rms = if chunk.is_empty() {
            0.0
        } else {
            let sum_sq: f32 = chunk.iter().map(|&s| s * s).sum();
            (sum_sq / chunk.len() as f32).sqrt()
        };
        if rms >= threshold {
            if !in_speech {
                in_speech = true;
                start_ms = t_ms;
            }
            last_voiced_ms = t_ms + FRAME_MS;
        } else if in_speech && t_ms.saturating_sub(last_voiced_ms) >= min_silence_ms {
            spans.push((start_ms, last_voiced_ms));
            in_speech = false;
        }
    }
    if in_speech {
        spans.push((start_ms, last_voiced_ms));
    }
    spans
}

pub fn compiled_backend_name() -> &'static str {
    if cfg!(feature = "whisper-vulkan") {
        "whisper-rs-vulkan"
    } else if cfg!(feature = "whisper-cpu") {
        "whisper-rs-cpu"
    } else {
        "cli-single-load"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_words_on_pauses_and_sentence_boundaries() {
        let words = vec![
            SttWord {
                start_ms: 0,
                end_ms: 200,
                text: "Hello".into(),
            },
            SttWord {
                start_ms: 210,
                end_ms: 420,
                text: "from".into(),
            },
            SttWord {
                start_ms: 430,
                end_ms: 700,
                text: "Reaper.".into(),
            },
            SttWord {
                start_ms: 1600,
                end_ms: 1900,
                text: "Next".into(),
            },
            SttWord {
                start_ms: 1920,
                end_ms: 2200,
                text: "sentence".into(),
            },
        ];
        let cues = group_words_into_cues(&words, 7);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "Hello from Reaper.");
        assert_eq!(cues[0].words.len(), 3);
        assert_eq!(cues[1].text, "Next sentence");
    }

    #[test]
    fn energy_vad_finds_voiced_segments_and_skips_long_silence() {
        let mut pcm = vec![0.0f32; 16_000 * 3];
        // 0.2s..0.8s voiced
        for s in &mut pcm[3_200..12_800] {
            *s = 0.25;
        }
        // 2.0s..2.5s voiced
        for s in &mut pcm[32_000..40_000] {
            *s = 0.30;
        }
        let spans = detect_voiced_spans(&pcm, 0.05, 400);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0], (200, 800));
        assert_eq!(spans[1], (2000, 2500));
    }

    #[test]
    fn ndjson_emitter_serializes_tagged_events() -> Result<(), Box<dyn std::error::Error>> {
        let mut buf = Vec::new();
        emit_ndjson(
            &mut buf,
            &SttProgressEvent::Progress {
                percent: 42,
                processed_ms: 4200,
                total_ms: 10000,
            },
        )?;
        let line = String::from_utf8(buf)?;
        assert!(line.contains("\"event\":\"progress\""));
        assert!(line.contains("\"percent\":42"));
        assert!(line.ends_with('\n'));
        Ok(())
    }
}
