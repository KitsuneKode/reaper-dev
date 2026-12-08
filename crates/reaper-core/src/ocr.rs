//! Reading the words in a picture with `tesseract`: in a language checked to be nothing but
//! language codes, within a time budget, with each word's box in the picture's own pixels,
//! and kept beside the picture as `<picture>.ocr.json` so an indexer never has to run the
//! recogniser again.
//!
//! The sidecar (schema version 1):
//!
//! ```json
//! { "version": 1, "image": "Screenshot_20261208_101500.png", "lang": "eng",
//!   "created_at": "2026-12-08T10:15:00Z", "text": "Hello world",
//!   "words": [ { "text": "Hello", "x": 12, "y": 8, "w": 61, "h": 18, "conf": 96.1 } ] }
//! ```
//!
//! `image` is the picture's file name, in the same folder as the sidecar; `x`, `y`, `w`, `h`
//! are pixels of that picture, from its top-left; `conf` is tesseract's 0–100 confidence.

use crate::probe_cache::ProbeCache;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// The language `tesseract -l` gets when none is set.
pub const DEFAULT_LANGUAGE: &str = "eng";
/// The sidecar schema this build writes.
pub const SIDECAR_VERSION: u32 = 1;
/// What a sidecar's name adds to its picture's.
pub const SIDECAR_SUFFIX: &str = ".ocr.json";
/// How long one recognition may take before it is stopped.
pub const OCR_BUDGET: Duration = Duration::from_secs(20);
/// The longest `-l` value accepted.
const MAX_LANGUAGE_LEN: usize = 64;
/// The longest single language code accepted.
const MAX_CODE_LEN: usize = 32;
/// The largest sidecar read back.
const MAX_SIDECAR_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum OcrError {
    #[error("“{0}” isn't a tesseract language (use codes like eng, deu or eng+chi_sim)")]
    BadLanguage(String),
    #[error("tesseract has no data for {0}")]
    MissingLanguage(String),
    #[error("tesseract took too long")]
    TimedOut,
    #[error("tesseract failed: {0}")]
    Failed(String),
    #[error("{0}")]
    Io(#[from] io::Error),
}

/// A `tesseract -l` value: language codes (`eng`, `chi_sim`, `deu`…) joined by `+`, each
/// letters, digits, `_` and inner `-` only. Anything else is refused, never passed on.
pub fn parse_language(raw: &str) -> Result<String, OcrError> {
    let trimmed = raw.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= MAX_LANGUAGE_LEN
        && trimmed.split('+').all(|code| {
            !code.is_empty()
                && code.len() <= MAX_CODE_LEN
                && !code.starts_with('-')
                && code
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        });
    if valid {
        Ok(trimmed.to_owned())
    } else {
        Err(OcrError::BadLanguage(
            trimmed.chars().take(MAX_LANGUAGE_LEN).collect(),
        ))
    }
}

/// [`parse_language`], or the default when `raw` isn't a language.
pub fn language_or_default(raw: &str) -> String {
    parse_language(raw).unwrap_or_else(|_| DEFAULT_LANGUAGE.to_owned())
}

/// One recognised word and where it sits, in the picture's pixels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrWord {
    pub text: String,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub conf: f32,
}

/// The words of a picture and the text they make, line by line.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OcrResult {
    pub text: String,
    pub words: Vec<OcrWord>,
}

/// Reads `tesseract … tsv` output: every word row (level 5) with text and a confidence,
/// and the text they make, a line per line, a blank line between paragraphs.
pub fn parse_tsv(tsv: &str) -> OcrResult {
    let mut words = Vec::new();
    let mut text = String::new();
    let mut last: Option<(u32, u32, u32, u32)> = None;
    for row in tsv.lines() {
        let cols: Vec<&str> = row.splitn(12, '\t').collect();
        if cols.len() < 12 || cols[0] != "5" {
            continue;
        }
        let num = |i: usize| cols[i].trim().parse::<i64>().ok();
        let place = (|| {
            Some((
                u32::try_from(num(1)?).ok()?,
                u32::try_from(num(2)?).ok()?,
                u32::try_from(num(3)?).ok()?,
                u32::try_from(num(4)?).ok()?,
            ))
        })();
        let (Some(place), Some(left), Some(top), Some(width), Some(height)) =
            (place, num(6), num(7), num(8), num(9))
        else {
            continue;
        };
        let Ok(conf) = cols[10].trim().parse::<f32>() else {
            continue;
        };
        let word = cols[11].trim_end_matches(['\r', '\n']).trim();
        if word.is_empty() || !conf.is_finite() || conf < 0.0 {
            continue;
        }
        let clamp = |v: i64| u32::try_from(v.max(0)).unwrap_or(u32::MAX);
        if let Some((page, block, par, line)) = last {
            let separator = if (page, block, par) != (place.0, place.1, place.2) {
                "\n\n"
            } else if line != place.3 {
                "\n"
            } else {
                " "
            };
            text.push_str(separator);
        }
        text.push_str(word);
        last = Some(place);
        words.push(OcrWord {
            text: word.to_owned(),
            x: clamp(left),
            y: clamp(top),
            w: clamp(width),
            h: clamp(height),
            conf: conf.min(100.0),
        });
    }
    OcrResult { text, words }
}

/// Waits for `child` until `budget` runs out, then kills and reaps it.
fn wait_within(child: &mut Child, budget: Duration) -> Result<ExitStatus, OcrError> {
    let deadline = Instant::now() + budget;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(OcrError::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The words in the picture at `path` in `lang` (checked with [`parse_language`]), or
/// `None` when `tesseract` isn't installed. Stops the recogniser after `budget`.
pub fn recognize(path: &Path, lang: &str, budget: Duration) -> Result<Option<OcrResult>, OcrError> {
    let lang = parse_language(lang)?;
    let mut child = match Command::new("tesseract")
        .arg(path)
        .args(["stdout", "--psm", "3", "-l", &lang, "tsv"])
        .env("OMP_THREAD_LIMIT", "1")
        .env("OPENBLAS_NUM_THREADS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            bytes
        })
    };
    let out = drain(stdout.map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = drain(stderr.map(|p| Box::new(p) as Box<dyn Read + Send>));
    let status = wait_within(&mut child, budget)?;
    let out = out.join().unwrap_or_default();
    let problem = err.join().unwrap_or_default();
    if !status.success() {
        let problem = String::from_utf8_lossy(&problem);
        if problem.contains("Failed loading language") || problem.contains("Error opening data") {
            return Err(OcrError::MissingLanguage(lang));
        }
        return Err(OcrError::Failed(problem.trim().chars().take(240).collect()));
    }
    Ok(Some(parse_tsv(&String::from_utf8_lossy(&out))))
}

/// Reads `tesseract --list-langs`: the language names after its heading line.
pub fn parse_list_langs(output: &str) -> Vec<String> {
    let mut langs: Vec<String> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("List of available languages"))
        .filter(|l| parse_language(l).is_ok() && !l.contains('+'))
        .map(String::from)
        .collect();
    langs.sort();
    langs.dedup();
    langs
}

fn probe_languages() -> Option<Vec<String>> {
    let out = Command::new("tesseract")
        .arg("--list-langs")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| parse_list_langs(&String::from_utf8_lossy(&out.stdout)))
}

/// The languages tesseract has data for, kept for the boot; `None` without tesseract.
pub fn installed_languages(cache: &ProbeCache) -> Option<Vec<String>> {
    cache.get_or_probe_tool("tesseract-langs", "tesseract", probe_languages)
}

/// The first code in `lang` that `installed` lacks.
pub fn missing_language<'a>(lang: &'a str, installed: &[String]) -> Option<&'a str> {
    lang.split('+')
        .find(|code| !installed.iter().any(|have| have == code))
}

/// Fails fast, with the code to install, when `lang` names data tesseract doesn't have.
/// A kept list that lacks it is probed once more first, in case a language pack was added
/// since. Without tesseract, or when the list can't be read, it lets the run decide.
pub fn ensure_language(cache: &ProbeCache, lang: &str) -> Result<(), OcrError> {
    let lang = parse_language(lang)?;
    let Some(installed) = installed_languages(cache) else {
        return Ok(());
    };
    if missing_language(&lang, &installed).is_none() {
        return Ok(());
    }
    cache.invalidate("tesseract-langs");
    let installed = installed_languages(cache).unwrap_or_default();
    match missing_language(&lang, &installed) {
        Some(code) => Err(OcrError::MissingLanguage(code.to_owned())),
        None => Ok(()),
    }
}

/// What is kept beside a picture once its words are read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrSidecar {
    pub version: u32,
    pub image: String,
    pub lang: String,
    pub created_at: String,
    pub text: String,
    pub words: Vec<OcrWord>,
}

/// `<picture>.ocr.json`, beside `image`.
pub fn sidecar_path(image: &Path) -> Option<PathBuf> {
    let name = image.file_name()?.to_str()?;
    Some(image.with_file_name(format!("{name}{SIDECAR_SUFFIX}")))
}

/// Writes `result` as `image`'s sidecar: whole to a private (0600) temporary file in the
/// same folder, then renamed over the old one, so a reader never sees half a sidecar.
pub fn write_sidecar(image: &Path, lang: &str, result: &OcrResult) -> Result<PathBuf, OcrError> {
    let lang = parse_language(lang)?;
    let path = sidecar_path(image)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "picture has no file name"))?;
    let name = image
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();
    let sidecar = OcrSidecar {
        version: SIDECAR_VERSION,
        image: name,
        lang,
        created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        text: result.text.clone(),
        words: result.words.clone(),
    };
    let body = serde_json::to_vec_pretty(&sidecar).map_err(io::Error::other)?;
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "sidecar has no folder"))?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        sidecar.image,
        uuid::Uuid::new_v4().simple()
    ));
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&body)?;
        file.write_all(b"\n")?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.sync_all()?;
        fs::rename(&tmp, &path)
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&tmp);
        return Err(error.into());
    }
    Ok(path)
}

/// Reads a sidecar back; `None` when it is missing, too big, not ours, or a newer schema.
pub fn read_sidecar(path: &Path) -> Option<OcrSidecar> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_SIDECAR_BYTES {
        return None;
    }
    let mut body = Vec::new();
    file.take(MAX_SIDECAR_BYTES).read_to_end(&mut body).ok()?;
    serde_json::from_slice::<OcrSidecar>(&body)
        .ok()
        .filter(|s| s.version == SIDECAR_VERSION)
}

/// Reads `image` and keeps its sidecar: the result and where it was written. `None` when
/// tesseract isn't installed.
pub fn recognize_with_sidecar(
    image: &Path,
    lang: &str,
    budget: Duration,
) -> Result<Option<(OcrResult, PathBuf)>, OcrError> {
    let Some(result) = recognize(image, lang, budget)? else {
        return Ok(None);
    };
    let path = write_sidecar(image, lang, &result)?;
    Ok(Some((result, path)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    const TSV: &str = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext
1\t1\t0\t0\t0\t0\t0\t0\t800\t600\t-1\t
2\t1\t1\t0\t0\t0\t10\t10\t300\t60\t-1\t
3\t1\t1\t1\t0\t0\t10\t10\t300\t60\t-1\t
4\t1\t1\t1\t1\t0\t10\t10\t300\t20\t-1\t
5\t1\t1\t1\t1\t1\t10\t10\t60\t20\t96.512\tHello
5\t1\t1\t1\t1\t2\t80\t10\t70\t20\t91.0\tworld,
4\t1\t1\t1\t2\t0\t10\t40\t300\t20\t-1\t
5\t1\t1\t1\t2\t1\t10\t40\t90\t20\t88\tsecond
5\t1\t1\t1\t2\t2\t110\t40\t40\t20\t-1\t
5\t1\t1\t1\t2\t3\t160\t40\t40\t20\t87\tline
2\t1\t2\t0\t0\t0\t10\t300\t300\t20\t-1\t
5\t1\t2\t1\t1\t1\t10\t300\t80\t20\t79.25\tNext\tblock
5\t1\t2\t1\t1\t2\tx\t300\t80\t20\t70\tbroken
";

    #[test]
    fn words_come_with_their_boxes_and_the_text_keeps_its_lines() {
        let result = parse_tsv(TSV);
        assert_eq!(result.text, "Hello world,\nsecond line\n\nNext\tblock");
        let texts: Vec<&str> = result.words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["Hello", "world,", "second", "line", "Next\tblock"]);
        assert_eq!(
            result.words[0],
            OcrWord {
                text: "Hello".into(),
                x: 10,
                y: 10,
                w: 60,
                h: 20,
                conf: 96.512,
            }
        );
        assert_eq!((result.words[3].x, result.words[3].y), (160, 40));
    }

    #[test]
    fn empty_or_headless_output_reads_as_no_words() {
        assert_eq!(parse_tsv(""), OcrResult::default());
        assert_eq!(parse_tsv("level\tpage_num\n"), OcrResult::default());
        let negative = "5\t1\t1\t1\t1\t1\t-4\t-2\t10\t10\t50\tedge\n";
        let words = parse_tsv(negative).words;
        assert_eq!(
            (words[0].x, words[0].y),
            (0, 0),
            "boxes stay on the picture"
        );
        let crlf = "5\t1\t1\t1\t1\t1\t1\t2\t3\t4\t150\tword\r\n";
        let words = parse_tsv(crlf).words;
        assert_eq!(words[0].text, "word");
        assert!((words[0].conf - 100.0).abs() < f32::EPSILON);
    }

    #[test]
    fn only_language_codes_reach_tesseract() {
        for good in [
            "eng",
            "eng+deu",
            " chi_sim ",
            "chi_tra_vert",
            "Latin",
            "sr-Latn",
        ] {
            assert_eq!(
                parse_language(good).ok().as_deref(),
                Some(good.trim()),
                "{good}"
            );
        }
        for bad in [
            "",
            "+",
            "eng+",
            "+eng",
            "--oem 0",
            "-psm",
            "eng;rm -rf",
            "../../etc/passwd",
            "script/Latin",
            "eng deu",
            "eng\0",
            "en\ng",
            "$(id)",
            "ëng",
        ] {
            assert!(
                matches!(parse_language(bad), Err(OcrError::BadLanguage(_))),
                "{bad:?}"
            );
        }
        assert!(parse_language(&"a".repeat(65)).is_err());
        assert!(
            parse_language(&"a".repeat(33)).is_err(),
            "one code too long"
        );
        assert_eq!(language_or_default("eng;rm"), "eng");
        assert_eq!(language_or_default("deu"), "deu");
    }

    #[test]
    fn installed_languages_are_read_and_checked() {
        let listing = "List of available languages in \"/usr/share/tessdata/\" (4):\neng\nosd\ndeu\nchi_sim\n\n";
        let langs = parse_list_langs(listing);
        assert_eq!(langs, ["chi_sim", "deu", "eng", "osd"]);
        assert_eq!(missing_language("eng+deu", &langs), None);
        assert_eq!(missing_language("eng+jpn", &langs), Some("jpn"));
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "reaper-ocr-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn the_sidecar_round_trips_privately_and_atomically() -> Result<(), OcrError> {
        let dir = temp_dir("sidecar");
        let image = dir.join("Screenshot_20261208_101500.png");
        fs::write(&image, b"png")?;
        let result = parse_tsv(TSV);
        let path = write_sidecar(&image, "eng+deu", &result)?;
        assert_eq!(path, dir.join("Screenshot_20261208_101500.png.ocr.json"));
        assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o600);
        let read = read_sidecar(&path).ok_or_else(|| io::Error::other("unreadable"))?;
        assert_eq!(read.version, 1);
        assert_eq!(read.image, "Screenshot_20261208_101500.png");
        assert_eq!(read.lang, "eng+deu");
        assert_eq!(read.text, result.text);
        assert_eq!(read.words, result.words);
        assert!(read.created_at.ends_with('Z'), "{}", read.created_at);

        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(&path)?).map_err(io::Error::other)?;
        let keys: Vec<&str> = raw
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        for key in ["version", "image", "lang", "created_at", "text", "words"] {
            assert!(keys.contains(&key), "{key}");
        }
        let word = &raw["words"][0];
        for key in ["text", "x", "y", "w", "h", "conf"] {
            assert!(word.get(key).is_some(), "{key}");
        }

        let again = write_sidecar(&image, "eng", &OcrResult::default())?;
        assert_eq!(again, path, "a re-read replaces the old sidecar");
        assert_eq!(read_sidecar(&path).map(|s| s.words.len()), Some(0));
        let names: Vec<String> = fs::read_dir(&dir)?
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 2, "no temporary file stays: {names:?}");

        assert!(matches!(
            write_sidecar(&image, "eng;rm", &result),
            Err(OcrError::BadLanguage(_))
        ));
        fs::write(
            &path,
            br#"{"version":2,"image":"x","lang":"eng","created_at":"","text":"","words":[]}"#,
        )?;
        assert!(
            read_sidecar(&path).is_none(),
            "a newer schema isn't misread"
        );
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn a_bad_language_never_starts_tesseract() {
        let result = recognize(Path::new("/nonexistent.png"), "eng; rm -rf ~", OCR_BUDGET);
        assert!(matches!(result, Err(OcrError::BadLanguage(_))));
    }

    #[test]
    fn sidecar_paths_sit_beside_their_picture() {
        assert_eq!(
            sidecar_path(Path::new("/a/b/shot.png")),
            Some(PathBuf::from("/a/b/shot.png.ocr.json"))
        );
        assert_eq!(sidecar_path(Path::new("/")), None);
    }
}
