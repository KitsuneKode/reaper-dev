//! Warm speech-to-text through `voxtype transcribe --json --words <file>`: a running
//! voxtype daemon (`$XDG_RUNTIME_DIR/voxtype/transcribe.sock`) transcribes with its model
//! already loaded, and the JSON carries a time for each word.
//!
//! `timing_source` says how far those times can be trusted: `tdt`, `rnnt` and `whisper`
//! come from the decoder, `estimated` spreads the words over the audio by their length.
//! Cues are grouped from decoder times at natural pauses; estimated times have no real
//! pauses in them, so those cues break only on length and sentence ends.
//!
//! The file reaches voxtype as an argument, never through a shell, and the run is stopped
//! after a budget so a stuck daemon can't hold a caption job forever.

use crate::project::{CaptionCue, CaptionWord};
use serde::{Deserialize, Serialize};
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// The most stdout read back from one transcription.
const MAX_JSON_BYTES: u64 = 4 * 1024 * 1024;
/// The most stderr kept for an error message.
const MAX_STDERR_BYTES: u64 = 64 * 1024;

/// Where the word times in a transcript come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TimingSource {
    /// Parakeet TDT decoder frames and durations.
    Tdt,
    /// Transducer decoder frames.
    Rnnt,
    /// Whisper segments.
    Whisper,
    /// Spread over the audio by word length.
    #[serde(other)]
    Estimated,
}

impl TimingSource {
    /// True when the word times come from the decoder rather than an even spread.
    pub fn is_precise(self) -> bool {
        !matches!(self, Self::Estimated)
    }
}

/// One recognised word, in milliseconds from the start of the file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct VoxWord {
    pub word: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

/// What `voxtype transcribe --json --words` prints.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct VoxTranscript {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub engine: String,
    #[serde(default = "estimated")]
    pub timing_source: TimingSource,
    #[serde(default)]
    pub words: Vec<VoxWord>,
}

fn estimated() -> TimingSource {
    TimingSource::Estimated
}

#[derive(Debug, thiserror::Error)]
pub enum VoxError {
    #[error("voxtype isn't installed")]
    Missing,
    #[error("voxtype took longer than {0:?}")]
    TimedOut(Duration),
    #[error("voxtype failed: {0}")]
    Failed(String),
    #[error("voxtype printed something that isn't a transcript: {0}")]
    BadJson(String),
    #[error("{0}")]
    Io(#[from] io::Error),
}

/// Reads the JSON object voxtype prints. Text before the object (a progress line on an
/// old build that still writes it to stdout) is skipped.
pub fn parse_transcript(raw: &str) -> Result<VoxTranscript, VoxError> {
    let start = raw
        .find('{')
        .ok_or_else(|| VoxError::BadJson("no JSON object".into()))?;
    let end = raw
        .rfind('}')
        .filter(|&end| end >= start)
        .ok_or_else(|| VoxError::BadJson("no JSON object".into()))?;
    serde_json::from_str(&raw[start..=end]).map_err(|e| VoxError::BadJson(e.to_string()))
}

impl VoxTranscript {
    /// The words placed on the recording's timeline: shifted by `base_ms`, kept inside
    /// `[base_ms, end_ms]`, in time order, each at least 40 ms long. A transcript with text
    /// but no words has its text spread over the span.
    pub fn caption_words(&self, base_ms: u64, end_ms: u64) -> Vec<CaptionWord> {
        let end_ms = end_ms.max(base_ms);
        let mut words: Vec<CaptionWord> = self
            .words
            .iter()
            .filter_map(|w| {
                let word = w.word.trim();
                if word.is_empty() || is_bracketed(word) {
                    return None;
                }
                let start = base_ms.saturating_add(w.start_ms).min(end_ms);
                let end = base_ms
                    .saturating_add(w.end_ms.max(w.start_ms))
                    .max(start + 40)
                    .min(end_ms.max(start + 40));
                Some(CaptionWord {
                    word: word.to_owned(),
                    start_ms: start,
                    end_ms: end,
                })
            })
            .collect();
        words.sort_by_key(|w| w.start_ms);
        if words.is_empty() && !self.text.trim().is_empty() && end_ms > base_ms {
            return crate::ai_cut::build_caption_cues_for_span(base_ms, end_ms, &self.text, 64, 0)
                .into_iter()
                .flat_map(|c| c.words)
                .collect();
        }
        words
    }
}

fn is_bracketed(word: &str) -> bool {
    (word.starts_with('[') && word.ends_with(']')) || (word.starts_with('<') && word.ends_with('>'))
}

/// How words are gathered into subtitle cues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CueRules {
    /// The most characters in a cue's text, spaces included.
    pub max_chars: usize,
    /// The most words in a cue.
    pub max_words: usize,
    /// The longest a cue stays on screen.
    pub max_duration_ms: u64,
    /// A silence this long between two words starts a new cue; `None` ignores pauses.
    pub pause_ms: Option<u64>,
    /// The shortest a cue stays on screen.
    pub min_duration_ms: u64,
}

impl CueRules {
    /// Two short lines of subtitle; pauses count only when the word times are real.
    pub fn for_timing(precise: bool) -> Self {
        Self {
            max_chars: 42,
            max_words: 8,
            max_duration_ms: 5_000,
            pause_ms: precise.then_some(450),
            min_duration_ms: 700,
        }
    }
}

fn ends_sentence(word: &str) -> bool {
    word.trim_end_matches(['"', '\'', ')', '”', '’'])
        .ends_with(['.', '!', '?', ';', ':', '…'])
}

/// Groups timed words into subtitle cues: a cue ends before it would pass `max_chars`,
/// `max_words` or `max_duration_ms`, at a pause of `pause_ms`, and after a word that ends
/// a sentence once it holds three words. Each cue lasts at least `min_duration_ms`
/// without running into the next one. Ids count from `cap-{id_offset + 1}`.
pub fn group_cues(words: &[CaptionWord], rules: CueRules, id_offset: usize) -> Vec<CaptionCue> {
    let mut groups: Vec<Vec<CaptionWord>> = Vec::new();
    let mut current: Vec<CaptionWord> = Vec::new();
    let mut chars = 0usize;
    for word in words {
        let len = word.word.chars().count();
        if let (Some(first), Some(last)) = (current.first(), current.last()) {
            let too_long = chars + 1 + len > rules.max_chars.max(1);
            let too_many = current.len() >= rules.max_words.max(1);
            let too_slow = word.end_ms.saturating_sub(first.start_ms) > rules.max_duration_ms;
            let paused = rules
                .pause_ms
                .is_some_and(|gap| word.start_ms.saturating_sub(last.end_ms) >= gap);
            if too_long || too_many || too_slow || paused {
                groups.push(std::mem::take(&mut current));
                chars = 0;
            }
        }
        chars += if current.is_empty() { len } else { len + 1 };
        current.push(word.clone());
        if current.len() >= 3 && ends_sentence(&word.word) {
            groups.push(std::mem::take(&mut current));
            chars = 0;
        }
    }
    if !current.is_empty() {
        groups.push(current);
    }
    let starts: Vec<u64> = groups
        .iter()
        .map(|g| g.first().map_or(0, |w| w.start_ms))
        .collect();
    groups
        .into_iter()
        .enumerate()
        .map(|(i, group)| {
            let start = starts[i];
            let spoken_end = group.last().map_or(start, |w| w.end_ms).max(start + 1);
            let wanted = spoken_end.max(start + rules.min_duration_ms);
            let end = match starts.get(i + 1) {
                Some(&next) => wanted.min(next).max(start + 1),
                None => wanted,
            };
            CaptionCue {
                id: format!("cap-{}", id_offset + i + 1),
                start_ms: start,
                end_ms: end,
                text: group
                    .iter()
                    .map(|w| w.word.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
                words: group,
            }
        })
        .collect()
}

/// How long to give voxtype for `audio_ms` of audio: a daemon with its model loaded is
/// far quicker than real time, a cold load is not.
pub fn budget_for(audio_ms: u64) -> Duration {
    Duration::from_millis(
        20_000u64
            .saturating_add(audio_ms.saturating_mul(4))
            .min(180_000),
    )
}

/// Runs `<bin> transcribe --json --words <audio>` and reads its transcript, stopping it
/// after `budget`.
pub fn transcribe_file(
    bin: &Path,
    audio: &Path,
    budget: Duration,
) -> Result<VoxTranscript, VoxError> {
    let mut cmd = crate::capture::pdeathsig_command(&bin.to_string_lossy());
    cmd.args(["transcribe", "--json", "--words"])
        .arg(audio)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(VoxError::Missing),
        other => other?,
    };
    let out = drain(child.stdout.take(), MAX_JSON_BYTES);
    let err = drain(child.stderr.take(), MAX_STDERR_BYTES);
    let status = wait_within(&mut child, budget)?;
    let out = out.join().unwrap_or_default();
    let problem = err.join().unwrap_or_default();
    if !status.success() {
        let problem = String::from_utf8_lossy(&problem);
        let last = problem
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("exited without a transcript");
        return Err(VoxError::Failed(last.trim().chars().take(240).collect()));
    }
    parse_transcript(&String::from_utf8_lossy(&out))
}

fn drain<R: Read + Send + 'static>(pipe: Option<R>, cap: u64) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            let mut limited = pipe.take(cap);
            let _ = limited.read_to_end(&mut bytes);
            let _ = io::copy(&mut limited.into_inner(), &mut io::sink());
        }
        bytes
    })
}

fn wait_within(child: &mut Child, budget: Duration) -> Result<ExitStatus, VoxError> {
    let deadline = Instant::now() + budget;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(VoxError::TimedOut(budget));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    const TDT: &str = r#"{"text":"Open the settings. Then pick a theme.","duration_ms":4200,"engine":"parakeet","timing_source":"tdt","words":[
        {"word":"Open","start_ms":100,"end_ms":320},
        {"word":"the","start_ms":330,"end_ms":420},
        {"word":"settings.","start_ms":430,"end_ms":900},
        {"word":"Then","start_ms":1800,"end_ms":1950},
        {"word":"pick","start_ms":1960,"end_ms":2150},
        {"word":"a","start_ms":2160,"end_ms":2200},
        {"word":"theme.","start_ms":2210,"end_ms":2600}]}"#;

    fn words(list: &[(&str, u64, u64)]) -> Vec<CaptionWord> {
        list.iter()
            .map(|&(w, s, e)| CaptionWord {
                word: w.into(),
                start_ms: s,
                end_ms: e,
            })
            .collect()
    }

    #[test]
    fn reads_every_timing_source_and_skips_a_progress_line() -> Result<(), VoxError> {
        let tdt = parse_transcript(TDT)?;
        assert_eq!(tdt.timing_source, TimingSource::Tdt);
        assert!(tdt.timing_source.is_precise());
        assert_eq!(tdt.engine, "parakeet");
        assert_eq!(tdt.words.len(), 7);
        for (name, source) in [
            ("rnnt", TimingSource::Rnnt),
            ("whisper", TimingSource::Whisper),
            ("estimated", TimingSource::Estimated),
            ("something-new", TimingSource::Estimated),
        ] {
            let raw = format!(
                "Transcribing take.wav…\n{{\"text\":\"hi\",\"duration_ms\":500,\"engine\":\"x\",\"timing_source\":\"{name}\",\"words\":[{{\"word\":\"hi\",\"start_ms\":0,\"end_ms\":400}}]}}\n"
            );
            assert_eq!(parse_transcript(&raw)?.timing_source, source, "{name}");
        }
        let bare = parse_transcript(r#"{"text":"no words here"}"#)?;
        assert_eq!(bare.timing_source, TimingSource::Estimated);
        assert!(bare.words.is_empty());
        for bad in ["", "plain transcript", "{not json}", "} {"] {
            assert!(
                matches!(parse_transcript(bad), Err(VoxError::BadJson(_))),
                "{bad:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn words_land_on_the_recording_timeline_inside_their_span() -> Result<(), VoxError> {
        let t = parse_transcript(
            r#"{"text":"a b","timing_source":"rnnt","words":[
                {"word":" late ","start_ms":900,"end_ms":5000},
                {"word":"[noise]","start_ms":10,"end_ms":20},
                {"word":"early","start_ms":100,"end_ms":90},
                {"word":"  ","start_ms":0,"end_ms":10}]}"#,
        )?;
        let placed = t.caption_words(10_000, 11_000);
        assert_eq!(
            placed,
            words(&[("early", 10_100, 10_140), ("late", 10_900, 11_000)])
        );
        let spread =
            parse_transcript(r#"{"text":"spread over the span","timing_source":"estimated"}"#)?
                .caption_words(2_000, 4_000);
        assert_eq!(spread.len(), 4);
        assert!(spread.iter().all(|w| (2_000..=4_000).contains(&w.start_ms)));
        Ok(())
    }

    #[test]
    fn decoder_times_break_cues_at_pauses_and_sentence_ends() -> Result<(), VoxError> {
        let t = parse_transcript(TDT)?;
        let cues = group_cues(&t.caption_words(0, 5_000), CueRules::for_timing(true), 0);
        let texts: Vec<&str> = cues.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["Open the settings.", "Then pick a theme."]);
        assert_eq!((cues[0].start_ms, cues[0].end_ms), (100, 900));
        assert_eq!(cues[1].start_ms, 1_800);
        assert_eq!(cues[1].end_ms, 2_600);
        assert_eq!(cues[1].id, "cap-2");
        assert_eq!(cues[1].words.len(), 4);

        let paused = words(&[
            ("so", 0, 200),
            ("we", 210, 300),
            ("wait", 1_000, 1_300),
            ("here", 1_310, 1_500),
        ]);
        let cues = group_cues(&paused, CueRules::for_timing(true), 4);
        assert_eq!(
            cues.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            ["so we", "wait here"]
        );
        assert_eq!(cues[0].id, "cap-5");
        assert_eq!(cues[0].end_ms, 700, "a short cue is held on screen");
        Ok(())
    }

    #[test]
    fn estimated_times_ignore_gaps_and_break_on_length() {
        let gappy = words(&[
            ("one", 0, 300),
            ("two", 900, 1_200),
            ("three", 1_800, 2_100),
            ("four", 2_700, 3_000),
        ]);
        assert_eq!(group_cues(&gappy, CueRules::for_timing(true), 0).len(), 4);
        let even = group_cues(&gappy, CueRules::for_timing(false), 0);
        assert_eq!(even.len(), 1, "an even spread has no real pauses");
        assert_eq!(even[0].text, "one two three four");

        let list: Vec<CaptionWord> = (0..12u64)
            .map(|i| CaptionWord {
                word: format!("word{i}"),
                start_ms: i * 300,
                end_ms: i * 300 + 250,
            })
            .collect();
        let rules = CueRules::for_timing(false);
        let cues = group_cues(&list, rules, 0);
        assert!(cues.len() >= 2);
        for cue in &cues {
            assert!(cue.text.chars().count() <= rules.max_chars, "{}", cue.text);
            assert!(cue.words.len() <= rules.max_words);
        }
        let joined: Vec<&str> = cues
            .iter()
            .flat_map(|c| c.words.iter().map(|w| w.word.as_str()))
            .collect();
        assert_eq!(
            joined,
            list.iter().map(|w| w.word.as_str()).collect::<Vec<_>>()
        );
        for pair in cues.windows(2) {
            assert!(pair[0].end_ms <= pair[1].start_ms, "cues never overlap");
        }
    }

    #[test]
    fn a_long_word_run_is_cut_by_duration_and_a_short_cue_is_held() {
        let slow = words(&[
            ("one", 0, 2_000),
            ("two", 2_000, 4_000),
            ("three", 4_000, 6_000),
        ]);
        let cues = group_cues(&slow, CueRules::for_timing(true), 0);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[1].text, "three");
        let blip = group_cues(&words(&[("ok", 500, 560)]), CueRules::for_timing(true), 0);
        assert_eq!((blip[0].start_ms, blip[0].end_ms), (500, 1_200));
        assert!(group_cues(&[], CueRules::for_timing(true), 0).is_empty());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "reaper-voxtype-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn fake_bin(dir: &Path, body: &str) -> io::Result<PathBuf> {
        let path = dir.join("voxtype");
        fs::write(&path, format!("#!/bin/sh\n{body}\n"))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    #[test]
    fn runs_voxtype_with_the_file_as_an_argument() -> Result<(), VoxError> {
        let dir = temp_dir("run");
        let bin = fake_bin(
            &dir,
            r#"[ "$1 $2 $3" = "transcribe --json --words" ] || exit 9
printf '%s\n' "$4" > "$(dirname "$0")/seen"
echo progress >&2
echo '{"text":"hi","duration_ms":400,"engine":"fake","timing_source":"tdt","words":[{"word":"hi","start_ms":0,"end_ms":300}]}'"#,
        )?;
        let odd = dir.join("take $(touch pwned); 'x'.wav");
        fs::write(&odd, b"")?;
        let t = transcribe_file(&bin, &odd, Duration::from_secs(10))?;
        assert_eq!(t.words.len(), 1);
        assert_eq!(
            fs::read_to_string(dir.join("seen"))?.trim_end(),
            odd.to_string_lossy()
        );
        assert!(!dir.join("pwned").exists());
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn a_failing_or_stuck_voxtype_is_an_error() -> Result<(), VoxError> {
        let dir = temp_dir("fail");
        let bin = fake_bin(
            &dir,
            "echo 'error: unexpected argument --words' >&2; exit 2",
        )?;
        let audio = dir.join("a.wav");
        match transcribe_file(&bin, &audio, Duration::from_secs(10)) {
            Err(VoxError::Failed(msg)) => assert!(msg.contains("--words"), "{msg}"),
            other => return Err(VoxError::Failed(format!("unexpected {other:?}"))),
        }
        let slow = fake_bin(&dir, "exec sleep 5")?;
        let started = Instant::now();
        assert!(matches!(
            transcribe_file(&slow, &audio, Duration::from_millis(200)),
            Err(VoxError::TimedOut(_))
        ));
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(matches!(
            transcribe_file(&dir.join("absent"), &audio, Duration::from_secs(1)),
            Err(VoxError::Missing) | Err(VoxError::Failed(_))
        ));
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn budgets_grow_with_the_audio_and_stop_at_three_minutes() {
        assert_eq!(budget_for(0), Duration::from_secs(20));
        assert_eq!(budget_for(10_000), Duration::from_secs(60));
        assert_eq!(budget_for(u64::MAX), Duration::from_secs(180));
    }
}
