//! Reading text with `tesseract`, in the languages the person chose, never for longer than a
//! budget: a stalled recogniser is killed so nothing waits on it.

use anyhow::{bail, Context, Result};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// How long one recognition may take before it is stopped.
const OCR_BUDGET: Duration = Duration::from_secs(20);

/// The language `tesseract -l` gets when none is set.
pub const DEFAULT_LANGUAGE: &str = "eng";

/// A `tesseract -l` value: language codes (`eng`, `chi_sim`, `deu`…) joined by `+`, or the
/// default when `raw` is anything else.
pub fn language(raw: &str) -> String {
    let raw = raw.trim();
    let valid = !raw.is_empty()
        && raw.len() <= 64
        && raw.split('+').all(|code| {
            !code.is_empty()
                && code
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        });
    if valid {
        raw.to_owned()
    } else {
        DEFAULT_LANGUAGE.to_owned()
    }
}

/// The language set in the overlay's preferences.
pub fn preferred_language() -> String {
    language(&crate::pins_tray::Prefs::load().ocr_lang)
}

/// The words in the picture at `path`, or `None` when `tesseract` isn't installed.
pub fn read_text(path: &Path, lang: &str) -> Result<Option<String>> {
    let mut child = match Command::new("tesseract")
        .arg(path)
        .args(["stdout", "--psm", "3", "-l", lang])
        .env("OMP_THREAD_LIMIT", "1")
        .env("OPENBLAS_NUM_THREADS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other.context("start tesseract")?,
    };
    let mut stdout = child
        .stdout
        .take()
        .context("tesseract has no output pipe")?;
    let mut stderr = child.stderr.take().context("tesseract has no error pipe")?;
    let out = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = stdout.read_to_end(&mut text);
        text
    });
    let err = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = stderr.read_to_end(&mut text);
        text
    });
    let status = crate::freeze_shot::wait_within(&mut child, OCR_BUDGET)
        .context("tesseract took too long")?;
    let text = out.join().unwrap_or_default();
    let problem = err.join().unwrap_or_default();
    if !status.success() {
        let problem = String::from_utf8_lossy(&problem);
        if problem.contains("Failed loading language") {
            bail!("tesseract has no data for {lang}");
        }
        bail!("tesseract failed: {}", problem.trim());
    }
    Ok(Some(String::from_utf8_lossy(&text).trim().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_language_codes_reach_tesseract() {
        assert_eq!(language("eng"), "eng");
        assert_eq!(language("eng+deu"), "eng+deu");
        assert_eq!(language(" chi_sim "), "chi_sim");
        assert_eq!(language(""), "eng");
        assert_eq!(language("eng+"), "eng");
        assert_eq!(language("--oem 0"), "eng");
        assert_eq!(language("eng;rm -rf"), "eng");
        assert_eq!(language("../../etc"), "eng");
        assert_eq!(language(&"a".repeat(65)), "eng");
    }
}
