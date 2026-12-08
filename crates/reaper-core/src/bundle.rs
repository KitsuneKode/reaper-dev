//! `.reapercap`: one small JSON manifest naming everything a capture has (the picture or
//! video, its OCR sidecar, its narrated notes, its captions), so an agent reads one file
//! and knows what to open instead of guessing at sidecar names.
//!
//! ```json
//! {"version": 1, "kind": "screenshot", "media": "shot.png",
//!  "ocr_sidecar": "shot.png.ocr.json", "created_at": "2026-12-08T10:00:00Z",
//!  "dims": {"width": 1920, "height": 1080}}
//! ```
//!
//! A relative path is read against the manifest's folder and may not climb out of it; an
//! absolute path is taken as written. [`inspect`] reads a manifest, a bare picture or
//! video (finding its sidecars by name), and returns what each part holds. Sidecars are
//! read only by their own suffix, never through a symlink, and never past a size cap.

use crate::notes::{self, Note};
use crate::project::{CaptionCue, ChapterMarker, ReaperProject};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

/// The suffix of a manifest written beside its media: `<media>.reapercap`.
pub const MANIFEST_SUFFIX: &str = ".reapercap";
/// The manifest schema this build writes and reads.
pub const MANIFEST_VERSION: u32 = 1;
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_CAPTIONS_BYTES: u64 = 4 * 1024 * 1024;
/// The most caption or OCR text carried in a summary.
pub const MAX_SUMMARY_TEXT_CHARS: usize = 20_000;

/// What was captured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureKind {
    Screenshot,
    Recording,
}

/// Pixel size of the media.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dims {
    pub width: u32,
    pub height: u32,
}

/// The `.reapercap` manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureManifest {
    pub version: u32,
    pub kind: CaptureKind,
    pub media: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_sidecar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captions: Option<String>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dims: Option<Dims>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    #[error("{0} isn't a picture, a video or a .reapercap manifest")]
    NotACapture(String),
    #[error("the manifest is version {0}; this Reaper reads version {MANIFEST_VERSION}")]
    Version(u32),
    #[error("the manifest path “{0}” leaves the manifest's folder")]
    Escapes(String),
    #[error("the manifest names a {0} file with the wrong suffix")]
    WrongSuffix(&'static str),
    #[error("the manifest isn't valid JSON: {0}")]
    BadJson(String),
    #[error("{0}")]
    Io(#[from] io::Error),
}

/// The OCR a capture carries.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OcrSummary {
    pub path: String,
    pub lang: String,
    pub word_count: usize,
    pub text: String,
}

/// The captions a capture carries.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CaptionsSummary {
    /// The subtitle file, or `None` for captions kept in the project.
    pub path: Option<String>,
    pub cue_count: usize,
    pub text: String,
}

/// Everything one read of a capture tells an agent.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CaptureSummary {
    pub manifest: CaptureManifest,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_path: Option<String>,
    pub media_path: String,
    pub media_exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocr: Option<OcrSummary>,
    pub notes: Vec<Note>,
    pub chapters: Vec<ChapterMarker>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub captions: Option<CaptionsSummary>,
}

/// The capture kind a media file's extension names.
pub fn kind_for_media(path: &Path) -> Option<CaptureKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" => Some(CaptureKind::Screenshot),
        "mp4" | "mkv" | "webm" | "mov" => Some(CaptureKind::Recording),
        _ => None,
    }
}

/// `<media>.reapercap`, beside `media`.
pub fn manifest_path_for(media: &Path) -> Option<PathBuf> {
    let name = media.file_name()?.to_str()?;
    Some(media.with_file_name(format!("{name}{MANIFEST_SUFFIX}")))
}

fn is_manifest(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(MANIFEST_SUFFIX))
}

/// Where `reference` in a manifest in `base` points: an absolute path as written, a
/// relative one inside `base` (no `..`, no root, no prefix).
pub fn resolve(base: &Path, reference: &str) -> Result<PathBuf, BundleError> {
    let path = Path::new(reference);
    if reference.is_empty() {
        return Err(BundleError::Escapes(reference.into()));
    }
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    if path.components().all(|c| matches!(c, Component::Normal(_))) {
        Ok(base.join(path))
    } else {
        Err(BundleError::Escapes(reference.chars().take(200).collect()))
    }
}

fn ends_with_any(path: &Path, suffixes: &[&str]) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|n| suffixes.iter().any(|s| n.ends_with(s)))
}

fn open_private_read(path: &Path) -> io::Result<fs::File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a file"));
    }
    Ok(file)
}

fn read_capped(path: &Path, cap: u64) -> io::Result<String> {
    let file = open_private_read(path)?;
    if file.metadata()?.len() > cap {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "file too large"));
    }
    let mut body = String::new();
    file.take(cap).read_to_string(&mut body)?;
    Ok(body)
}

/// Reads the manifest at `path`, refusing one written by a newer Reaper.
pub fn read_manifest(path: &Path) -> Result<CaptureManifest, BundleError> {
    let body = read_capped(path, MAX_MANIFEST_BYTES)?;
    let manifest: CaptureManifest =
        serde_json::from_str(&body).map_err(|e| BundleError::BadJson(e.to_string()))?;
    if manifest.version == 0 || manifest.version > MANIFEST_VERSION {
        return Err(BundleError::Version(manifest.version));
    }
    Ok(manifest)
}

/// Writes `manifest` to `path` whole: a private (0600) temporary file in the same folder,
/// renamed into place.
pub fn write_manifest(path: &Path, manifest: &CaptureManifest) -> Result<(), BundleError> {
    let mut body = serde_json::to_vec_pretty(manifest).map_err(io::Error::other)?;
    body.push(b'\n');
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "manifest has no folder"))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("capture.reapercap");
    let tmp = dir.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&body)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&tmp);
        return Err(error.into());
    }
    Ok(())
}

/// The width and height in a PNG's header.
pub fn png_dims(path: &Path) -> Option<Dims> {
    let mut head = [0u8; 24];
    open_private_read(path).ok()?.read_exact(&mut head).ok()?;
    if &head[..8] != b"\x89PNG\r\n\x1a\n" || &head[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([head[16], head[17], head[18], head[19]]);
    let height = u32::from_be_bytes([head[20], head[21], head[22], head[23]]);
    (width > 0 && height > 0).then_some(Dims { width, height })
}

fn modified_iso(path: &Path) -> String {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .map(|t| {
            chrono::DateTime::<chrono::Utc>::from(t)
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        })
        .unwrap_or_default()
}

fn name_of(path: &Path) -> Option<String> {
    path.file_name()?.to_str().map(str::to_owned)
}

/// A manifest for the media file at `media`, naming the sidecars found beside it:
/// `<media>.ocr.json`, `<stem>.notes.jsonl` or `notes.jsonl`, `<stem>.vtt` or `.srt`.
/// Paths are file names, read against the media's folder.
pub fn discover(media: &Path) -> Result<CaptureManifest, BundleError> {
    let kind = kind_for_media(media)
        .ok_or_else(|| BundleError::NotACapture(media.display().to_string()))?;
    let dir = media.parent().unwrap_or(Path::new("."));
    let stem = media.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let present = |p: PathBuf| p.is_file().then(|| name_of(&p)).flatten();
    let ocr_sidecar = crate::ocr::sidecar_path(media).and_then(present);
    let notes = present(dir.join(format!("{stem}{}", notes::PROJECT_NOTES_SUFFIX))).or_else(|| {
        (kind == CaptureKind::Recording)
            .then(|| present(notes::notes_path_in(dir)))
            .flatten()
    });
    let captions = ["vtt", "srt"]
        .iter()
        .find_map(|ext| present(dir.join(format!("{stem}.{ext}"))));
    Ok(CaptureManifest {
        version: MANIFEST_VERSION,
        kind,
        media: name_of(media).unwrap_or_default(),
        ocr_sidecar,
        notes,
        captions,
        created_at: modified_iso(media),
        dims: png_dims(media),
        project_id: None,
        duration_ms: None,
    })
}

/// A manifest for a saved project, with absolute paths: a screenshot's picture and OCR
/// sidecar, a recording's video and the notes noted while it recorded.
pub fn from_project(project: &ReaperProject, projects: &Path) -> CaptureManifest {
    match project {
        ReaperProject::Screenshot(shot) => {
            let media = PathBuf::from(&shot.image_path);
            CaptureManifest {
                version: MANIFEST_VERSION,
                kind: CaptureKind::Screenshot,
                media: shot.image_path.clone(),
                ocr_sidecar: crate::ocr::sidecar_path(&media)
                    .filter(|p| p.is_file())
                    .map(|p| p.display().to_string()),
                notes: None,
                captions: None,
                created_at: shot.created_at.clone(),
                dims: (shot.width > 0 && shot.height > 0).then_some(Dims {
                    width: shot.width,
                    height: shot.height,
                }),
                project_id: Some(shot.id.clone()),
                duration_ms: None,
            }
        }
        ReaperProject::Video(video) => CaptureManifest {
            version: MANIFEST_VERSION,
            kind: CaptureKind::Recording,
            media: video.video_path.clone(),
            ocr_sidecar: None,
            notes: notes::project_notes_path(projects, &video.id)
                .ok()
                .filter(|p| p.is_file())
                .map(|p| p.display().to_string()),
            captions: None,
            created_at: video.created_at.clone(),
            dims: (video.width > 0 && video.height > 0).then_some(Dims {
                width: video.width,
                height: video.height,
            }),
            project_id: Some(video.id.clone()),
            duration_ms: Some(video.duration_ms),
        },
    }
}

fn clip(text: &str) -> String {
    text.chars().take(MAX_SUMMARY_TEXT_CHARS).collect()
}

/// The cue count and text of a WebVTT or SubRip file.
pub fn summarize_subtitles(body: &str) -> (usize, String) {
    let mut count = 0usize;
    let mut lines = Vec::new();
    let mut in_cue = false;
    for line in body.lines() {
        let line = line.trim();
        if line.contains("-->") {
            count += 1;
            in_cue = true;
        } else if line.is_empty() {
            in_cue = false;
        } else if in_cue {
            lines.push(line);
        }
    }
    (count, clip(&lines.join(" ")))
}

fn summarize_cues(cues: &[CaptionCue]) -> Option<CaptionsSummary> {
    (!cues.is_empty()).then(|| CaptionsSummary {
        path: None,
        cue_count: cues.len(),
        text: clip(
            &cues
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        ),
    })
}

/// Reads every part `manifest` (found in `base`) names into one summary.
pub fn summarize(
    manifest: CaptureManifest,
    base: &Path,
    manifest_path: Option<&Path>,
) -> Result<CaptureSummary, BundleError> {
    let media = resolve(base, &manifest.media)?;
    let meta = fs::metadata(&media).ok().filter(|m| m.is_file());
    let ocr = match &manifest.ocr_sidecar {
        Some(reference) => {
            let path = resolve(base, reference)?;
            if !ends_with_any(&path, &[crate::ocr::SIDECAR_SUFFIX]) {
                return Err(BundleError::WrongSuffix("OCR"));
            }
            crate::ocr::read_sidecar(&path).map(|s| OcrSummary {
                path: path.display().to_string(),
                lang: s.lang,
                word_count: s.words.len(),
                text: clip(&s.text),
            })
        }
        None => None,
    };
    let notes = match &manifest.notes {
        Some(reference) => {
            let path = resolve(base, reference)?;
            if !ends_with_any(&path, &[".jsonl"]) {
                return Err(BundleError::WrongSuffix("notes"));
            }
            notes::read_notes(&path).unwrap_or_default()
        }
        None => Vec::new(),
    };
    let captions = match &manifest.captions {
        Some(reference) => {
            let path = resolve(base, reference)?;
            if !ends_with_any(&path, &[".vtt", ".srt"]) {
                return Err(BundleError::WrongSuffix("captions"));
            }
            read_capped(&path, MAX_CAPTIONS_BYTES).ok().map(|body| {
                let (cue_count, text) = summarize_subtitles(&body);
                CaptionsSummary {
                    path: Some(path.display().to_string()),
                    cue_count,
                    text,
                }
            })
        }
        None => None,
    };
    Ok(CaptureSummary {
        chapters: notes::chapters(&notes),
        notes,
        media_path: media.display().to_string(),
        media_exists: meta.is_some(),
        media_bytes: meta.map(|m| m.len()),
        ocr,
        captions,
        manifest_path: manifest_path.map(|p| p.display().to_string()),
        manifest,
    })
}

/// Inspects `path`: a `.reapercap` manifest, or a picture or video (its manifest beside
/// it when there is one, else what sits beside it).
pub fn inspect(path: &Path) -> Result<CaptureSummary, BundleError> {
    let base = path.parent().unwrap_or(Path::new(".")).to_path_buf();
    if is_manifest(path) {
        return summarize(read_manifest(path)?, &base, Some(path));
    }
    if kind_for_media(path).is_none() {
        return Err(BundleError::NotACapture(path.display().to_string()));
    }
    if let Some(beside) = manifest_path_for(path).filter(|p| p.is_file()) {
        return summarize(read_manifest(&beside)?, &base, Some(&beside));
    }
    summarize(discover(path)?, &base, None)
}

/// Inspects a saved project; a recording's captions come from the project itself.
pub fn inspect_project(
    project: &ReaperProject,
    projects: &Path,
) -> Result<CaptureSummary, BundleError> {
    let manifest = from_project(project, projects);
    let mut summary = summarize(manifest, projects, None)?;
    if let ReaperProject::Video(video) = project {
        if summary.captions.is_none() {
            summary.captions = summarize_cues(&video.captions);
        }
        if summary.chapters.is_empty() {
            summary.chapters = video.chapters.clone();
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::NoteKind;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "reaper-bundle-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes.extend([8, 6, 0, 0, 0]);
        bytes
    }

    #[test]
    fn a_manifest_round_trips_privately() -> Result<(), BundleError> {
        use std::os::unix::fs::MetadataExt;
        let dir = temp_dir("roundtrip");
        let manifest = CaptureManifest {
            version: 1,
            kind: CaptureKind::Recording,
            media: "take.mp4".into(),
            ocr_sidecar: None,
            notes: Some("take.notes.jsonl".into()),
            captions: Some("take.vtt".into()),
            created_at: "2026-12-08T10:00:00Z".into(),
            dims: Some(Dims {
                width: 2560,
                height: 1440,
            }),
            project_id: Some("rec-1".into()),
            duration_ms: Some(61_000),
        };
        let path = dir.join("take.mp4.reapercap");
        write_manifest(&path, &manifest)?;
        assert_eq!(read_manifest(&path)?, manifest);
        assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o600);
        let raw: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path)?).map_err(io::Error::other)?;
        assert_eq!(raw["kind"], "recording");
        assert_eq!(raw["dims"]["width"], 2560);
        assert!(
            raw.get("ocr_sidecar").is_none(),
            "absent parts are left out"
        );
        assert_eq!(fs::read_dir(&dir)?.count(), 1, "no temporary file stays");

        fs::write(
            &path,
            r#"{"version":2,"kind":"screenshot","media":"a.png","created_at":""}"#,
        )?;
        assert!(matches!(read_manifest(&path), Err(BundleError::Version(2))));
        fs::write(&path, "nope")?;
        assert!(matches!(read_manifest(&path), Err(BundleError::BadJson(_))));
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn manifest_paths_never_climb_out_of_their_folder() {
        let base = Path::new("/caps");
        assert_eq!(
            resolve(base, "a.png").ok(),
            Some(PathBuf::from("/caps/a.png"))
        );
        assert_eq!(
            resolve(base, "sub/a.png").ok(),
            Some(PathBuf::from("/caps/sub/a.png"))
        );
        assert_eq!(
            resolve(base, "/media/a.png").ok(),
            Some(PathBuf::from("/media/a.png"))
        );
        for bad in ["", "../a.png", "sub/../../a.png", "./a.png"] {
            assert!(
                matches!(resolve(base, bad), Err(BundleError::Escapes(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_bare_screenshot_is_found_with_its_ocr() -> Result<(), BundleError> {
        let dir = temp_dir("shot");
        let shot = dir.join("shot.png");
        fs::write(&shot, png(1920, 1080))?;
        crate::ocr::write_sidecar(
            &shot,
            "eng",
            &crate::ocr::OcrResult {
                text: "Deploy to prod".into(),
                words: Vec::new(),
            },
        )
        .map_err(io::Error::other)?;
        let summary = inspect(&shot)?;
        assert_eq!(summary.manifest.kind, CaptureKind::Screenshot);
        assert_eq!(summary.manifest.media, "shot.png");
        assert_eq!(
            summary.manifest.ocr_sidecar.as_deref(),
            Some("shot.png.ocr.json")
        );
        assert_eq!(
            summary.manifest.dims,
            Some(Dims {
                width: 1920,
                height: 1080
            })
        );
        assert!(summary.media_exists);
        assert_eq!(
            summary.ocr.as_ref().map(|o| o.text.as_str()),
            Some("Deploy to prod")
        );
        assert!(summary.manifest_path.is_none());

        let beside = manifest_path_for(&shot).ok_or(BundleError::NotACapture("x".into()))?;
        write_manifest(&beside, &summary.manifest)?;
        let again = inspect(&beside)?;
        assert_eq!(again.manifest, summary.manifest);
        assert_eq!(again.ocr, summary.ocr);
        assert!(
            inspect(&shot)?.manifest_path.is_some(),
            "the manifest beside it wins"
        );
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn a_recording_bundle_reads_notes_chapters_and_captions() -> Result<(), BundleError> {
        let dir = temp_dir("rec");
        let video = dir.join("take.mp4");
        fs::write(&video, b"not really a video")?;
        let notes_path = dir.join("take.notes.jsonl");
        notes::append_note(
            &notes_path,
            &Note::new(2_000, NoteKind::Chapter, "Intro", "shuush").map_err(io::Error::other)?,
        )
        .map_err(io::Error::other)?;
        notes::append_note(
            &notes_path,
            &Note::new(5_000, NoteKind::Todo, "trim the pause", "keyboard")
                .map_err(io::Error::other)?,
        )
        .map_err(io::Error::other)?;
        fs::write(
            dir.join("take.vtt"),
            "WEBVTT\n\n1\n00:00.000 --> 00:01.000\nHello there\n\n2\n00:01.200 --> 00:02.000\nand welcome\n",
        )?;
        let summary = inspect(&video)?;
        assert_eq!(summary.manifest.kind, CaptureKind::Recording);
        assert_eq!(summary.manifest.notes.as_deref(), Some("take.notes.jsonl"));
        assert_eq!(summary.manifest.captions.as_deref(), Some("take.vtt"));
        assert_eq!(summary.notes.len(), 2);
        assert_eq!(
            summary.chapters,
            vec![ChapterMarker {
                t_ms: 2_000,
                title: "Intro".into()
            }]
        );
        let captions = summary
            .captions
            .ok_or(BundleError::NotACapture("captions".into()))?;
        assert_eq!(captions.cue_count, 2);
        assert_eq!(captions.text, "Hello there and welcome");
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn a_manifest_cannot_point_sidecars_at_other_files() -> Result<(), BundleError> {
        let dir = temp_dir("hostile");
        fs::write(dir.join("a.png"), png(4, 4))?;
        let path = dir.join("a.png.reapercap");
        let mut manifest = discover(&dir.join("a.png"))?;
        manifest.captions = Some("../../etc/passwd".into());
        write_manifest(&path, &manifest)?;
        assert!(matches!(inspect(&path), Err(BundleError::Escapes(_))));
        manifest.captions = Some("/etc/passwd".into());
        write_manifest(&path, &manifest)?;
        assert!(matches!(
            inspect(&path),
            Err(BundleError::WrongSuffix("captions"))
        ));
        manifest.captions = None;
        manifest.notes = Some("/etc/hostname".into());
        write_manifest(&path, &manifest)?;
        assert!(matches!(
            inspect(&path),
            Err(BundleError::WrongSuffix("notes"))
        ));
        assert!(matches!(
            inspect(&dir.join("notes.txt")),
            Err(BundleError::NotACapture(_))
        ));
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn subtitles_are_counted_from_vtt_and_srt() {
        let srt = "1\n00:00:00,000 --> 00:00:01,000\nOne line\nsecond line\n\n2\n00:00:02,000 --> 00:00:03,000\nTwo\n";
        assert_eq!(
            summarize_subtitles(srt),
            (2, "One line second line Two".into())
        );
        assert_eq!(summarize_subtitles("WEBVTT\n"), (0, String::new()));
    }
}
