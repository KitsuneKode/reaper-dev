//! Reading text with `tesseract`, in the languages the person chose, never for longer than a
//! budget: a stalled recogniser is killed so nothing waits on it. The work is
//! [`reaper_core::ocr`]'s; this side picks the language and keeps sidecars.

use anyhow::{anyhow, Result};
use reaper_core::ocr::{self as core_ocr, OcrError, OcrResult};
use reaper_core::probe_cache::ProbeCache;
use std::path::{Path, PathBuf};

/// The language `tesseract -l` gets when none is set.
pub const DEFAULT_LANGUAGE: &str = core_ocr::DEFAULT_LANGUAGE;

/// A `tesseract -l` value: language codes (`eng`, `chi_sim`, `deu`…) joined by `+`, or the
/// default when `raw` is anything else.
pub fn language(raw: &str) -> String {
    core_ocr::language_or_default(raw)
}

/// The language set in the overlay's preferences.
pub fn preferred_language() -> String {
    language(&crate::pins_tray::Prefs::load().ocr_lang)
}

/// The words and their boxes in the picture at `path`, or `None` when `tesseract` isn't
/// installed. A language without data fails at once, from the boot's kept language list.
pub fn read(path: &Path, lang: &str) -> Result<Option<OcrResult>> {
    core_ocr::ensure_language(&ProbeCache::open(), lang).map_err(|e| anyhow!("{e}"))?;
    core_ocr::recognize(path, lang, core_ocr::OCR_BUDGET).map_err(|e| anyhow!("{e}"))
}

/// The words in the picture at `path`, or `None` when `tesseract` isn't installed.
pub fn read_text(path: &Path, lang: &str) -> Result<Option<String>> {
    Ok(read(path, lang)?.map(|r| r.text))
}

/// Reads a saved picture and keeps `<picture>.ocr.json` beside it, when the preferences
/// keep sidecars. Returns the text.
pub fn read_saved(path: &Path, lang: &str) -> Result<Option<String>> {
    let Some(result) = read(path, lang)? else {
        return Ok(None);
    };
    if crate::pins_tray::Prefs::load().ocr_sidecar {
        keep_sidecar(path, lang, &result);
    }
    Ok(Some(result.text))
}

/// Writes `picture`'s sidecar, saying so on stderr when it can't.
pub fn keep_sidecar(picture: &Path, lang: &str, result: &OcrResult) -> Option<PathBuf> {
    core_ocr::write_sidecar(picture, lang, result)
        .map_err(|e| {
            eprintln!(
                "reaper-overlay: couldn't keep the text of {}: {e}",
                picture.display()
            )
        })
        .ok()
}

/// Reads a saved picture in the background and keeps its sidecar, for a shot taken with
/// `--ocr-json`. Holds the overlay open until it is done.
pub fn index_in_background(picture: PathBuf, lang: String) {
    let busy = crate::BusyGuard::new();
    gtk4::glib::spawn_future_local(async move {
        let done = gtk4::gio::spawn_blocking(move || match read(&picture, &lang) {
            Ok(Some(result)) => {
                keep_sidecar(&picture, &lang, &result);
            }
            Ok(None) => eprintln!("reaper-overlay: tesseract isn't installed; no text kept"),
            Err(error) => eprintln!("reaper-overlay: couldn't read text: {error:#}"),
        })
        .await;
        let _ = done;
        drop(busy);
    });
}

/// What `--ocr-file` was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRequest {
    pub path: PathBuf,
    pub lang: String,
    pub json: bool,
}

/// `--ocr-file <image>`: reads the picture without opening any window, prints its text (the
/// sidecar JSON with `--ocr-json`, which is also kept beside the picture) and returns the
/// exit status.
pub fn run_file(request: &FileRequest) -> i32 {
    let picture = match request.path.canonicalize() {
        Ok(path) if path.is_file() => path,
        _ => {
            eprintln!("reaper-overlay: no picture at {}", request.path.display());
            return 2;
        }
    };
    let result = match read(&picture, &request.lang) {
        Ok(Some(result)) => result,
        Ok(None) => {
            eprintln!("reaper-overlay: tesseract isn't installed");
            return 69;
        }
        Err(error) => {
            eprintln!("reaper-overlay: {error:#}");
            return 1;
        }
    };
    if !request.json {
        println!("{}", result.text);
        return 0;
    }
    let Some(sidecar) = keep_sidecar(&picture, &request.lang, &result) else {
        return 1;
    };
    match core_ocr::read_sidecar(&sidecar).map(|s| serde_json::to_string(&s)) {
        Some(Ok(json)) => {
            println!("{json}");
            0
        }
        _ => 1,
    }
}

/// The language a command line asks for with `-l <lang>`, `--ocr-lang <lang>` or
/// `--ocr-lang=<lang>`: `None` when it asks for none, an error when it isn't a language.
pub fn lang_arg(args: &[String]) -> Result<Option<String>, OcrError> {
    let raw = args
        .windows(2)
        .find(|w| w[0] == "-l" || w[0] == "--ocr-lang")
        .map(|w| w[1].as_str())
        .or_else(|| args.iter().find_map(|a| a.strip_prefix("--ocr-lang=")));
    raw.map(core_ocr::parse_language).transpose()
}

/// `--ocr-file <path>` (or `--ocr-file=<path>`) with its language and `--ocr-json`.
pub fn file_request(args: &[String]) -> Option<Result<FileRequest, OcrError>> {
    let path = args
        .windows(2)
        .find(|w| w[0] == "--ocr-file")
        .map(|w| w[1].as_str())
        .or_else(|| args.iter().find_map(|a| a.strip_prefix("--ocr-file=")))
        .filter(|p| !p.trim().is_empty())?;
    Some(lang_arg(args).map(|lang| FileRequest {
        path: PathBuf::from(path),
        lang: lang.unwrap_or_else(preferred_language),
        json: args.iter().any(|a| a == "--ocr-json"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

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

    #[test]
    fn the_language_flag_is_read_and_checked() {
        assert_eq!(lang_arg(&args(&["x", "--ocr-shot"])).ok(), Some(None));
        assert_eq!(
            lang_arg(&args(&["x", "--ocr-shot", "-l", "deu+eng"])).ok(),
            Some(Some("deu+eng".into()))
        );
        assert_eq!(
            lang_arg(&args(&["x", "--ocr-lang", "jpn"])).ok(),
            Some(Some("jpn".into()))
        );
        assert_eq!(
            lang_arg(&args(&["x", "--ocr-lang=chi_sim"])).ok(),
            Some(Some("chi_sim".into()))
        );
        for bad in ["eng;id", "--psm", "../x", "", "a b"] {
            assert!(
                matches!(
                    lang_arg(&args(&["x", "-l", bad])),
                    Err(OcrError::BadLanguage(_))
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn an_ocr_file_request_carries_its_language_and_json_choice() {
        assert!(file_request(&args(&["x", "--ocr-shot"])).is_none());
        let request = file_request(&args(&[
            "x",
            "--ocr-file",
            "/tmp/a.png",
            "-l",
            "deu",
            "--ocr-json",
        ]));
        assert_eq!(
            request.and_then(Result::ok),
            Some(FileRequest {
                path: PathBuf::from("/tmp/a.png"),
                lang: "deu".into(),
                json: true,
            })
        );
        let plain = file_request(&args(&["x", "--ocr-file=/tmp/b.png", "--ocr-lang=eng"]));
        assert_eq!(plain.and_then(Result::ok).map(|r| r.json), Some(false));
        assert!(matches!(
            file_request(&args(&["x", "--ocr-file", "/tmp/a.png", "-l", "x;y"])),
            Some(Err(_))
        ));
    }
}
