//! Where a capture's pixels live, tracked explicitly: the Studio media file, its
//! `~/Pictures/Screenshots` copy, the Studio project and whether it is still a private draft.
//! Nothing here is ever guessed from file sizes or timestamps.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// One capture and every copy of it Reaper made.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Source {
    /// The pixels to open.
    pub path: PathBuf,
    /// Reaper's `media/shot-*.png`, when it exists.
    pub media: Option<PathBuf>,
    /// The `Pictures/Screenshots/Screenshot_*.png` twin, when one was written.
    pub picture: Option<PathBuf>,
    /// The Studio project that shows it.
    pub project_id: Option<String>,
    /// A private, uncommitted draft: no copy exists anywhere else until the user commits,
    /// and the file is deleted when the editor closes.
    pub draft: bool,
}

impl Source {
    pub fn draft(path: PathBuf) -> Self {
        Self {
            path,
            draft: true,
            ..Self::default()
        }
    }
}

/// The sidecar written next to a media capture naming its twin and project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Links {
    #[serde(default)]
    pub picture: Option<PathBuf>,
    #[serde(default)]
    pub project_id: Option<String>,
}

pub fn links_path(media: &Path) -> PathBuf {
    let stem = media
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("capture");
    media.with_file_name(format!("{stem}.links.json"))
}

pub fn write_links(media: &Path, links: &Links) -> io::Result<()> {
    let path = links_path(media);
    let text = serde_json::to_vec(links).map_err(io::Error::other)?;
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp{}-{seq}", std::process::id()));
    let written = (|| {
        let mut file = File::options()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&text)?;
        fs::rename(&tmp, &path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

pub fn read_links(media: &Path) -> Option<Links> {
    serde_json::from_slice(&fs::read(links_path(media)).ok()?).ok()
}

fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

fn named(path: &Path, prefix: &str, suffix: &str) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(prefix) && n.ends_with(suffix))
}

fn in_dir(path: &Path, dir: &Path) -> bool {
    let (Some(parent), Ok(dir)) = (
        path.parent().and_then(|p| p.canonicalize().ok()),
        dir.canonicalize(),
    ) else {
        return false;
    };
    parent == dir && regular(path)
}

fn lives_in(path: &Path, dir: &Path, prefix: &str) -> bool {
    in_dir(path, dir) && named(path, prefix, ".png")
}

/// A screenshot Reaper saved in the screenshots folder.
fn is_picture(path: &Path, pictures_dir: &Path) -> bool {
    in_dir(path, pictures_dir)
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(reaper_core::user_file::is_screenshot_name)
}

/// The flattened copy for handing pixels to other apps. The media path still identifies the project.
pub fn share_path(path: &Path) -> PathBuf {
    if let Some(picture) = read_links(path).and_then(|links| links.picture) {
        if is_picture(&picture, &crate::pins_tray::pictures_dir()) {
            return picture;
        }
    }
    path.to_owned()
}

fn link_files(media_dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(media_dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| named(p, "shot-", ".links.json"))
                .collect()
        })
        .unwrap_or_default()
}

/// Every picture a media capture names as its twin.
pub fn linked_pictures(media_dir: &Path) -> HashSet<PathBuf> {
    link_files(media_dir)
        .into_iter()
        .filter_map(|p| {
            serde_json::from_slice::<Links>(&fs::read(p).ok()?)
                .ok()?
                .picture
        })
        .collect()
}

/// The provenance of an existing capture at `path`, from the sidecars alone.
pub fn resolve(path: &Path, media_dir: &Path, pictures_dir: &Path) -> Source {
    let mut source = Source {
        path: path.to_path_buf(),
        ..Source::default()
    };
    if lives_in(path, media_dir, "shot-") {
        source.media = Some(path.to_path_buf());
        if let Some(links) = read_links(path) {
            source.picture = links.picture.filter(|p| is_picture(p, pictures_dir));
            source.project_id = links.project_id;
        }
        if source.project_id.is_none() {
            source.project_id = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned);
        }
    } else if is_picture(path, pictures_dir) {
        source.picture = Some(path.to_path_buf());
        for sidecar in link_files(media_dir) {
            let Some(links) = fs::read(&sidecar)
                .ok()
                .and_then(|b| serde_json::from_slice::<Links>(&b).ok())
            else {
                continue;
            };
            if links.picture.as_deref() != Some(path) {
                continue;
            }
            let name = sidecar
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".links.json"))
                .map(|stem| format!("{stem}.png"));
            if let Some(media) = name.map(|n| sidecar.with_file_name(n)) {
                if lives_in(&media, media_dir, "shot-") {
                    source.media = Some(media);
                    source.project_id = links.project_id;
                }
            }
            break;
        }
    }
    source
}

/// Writes `png` to a new private draft in `dir` and returns its path.
pub fn write_draft(dir: &Path, id: &str, png: &[u8]) -> io::Result<PathBuf> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let path = dir.join(format!("reaper-annotate-draft-{id}.png"));
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    if let Err(error) = file.write_all(png) {
        let _ = fs::remove_file(&path);
        return Err(error);
    }
    Ok(path)
}

/// The private copy the bridge OCR fallback reads from Reaper's media folder.
pub const OCR_SCRATCH_PREFIX: &str = ".ocr-";
/// The flattened PNG `tesseract` reads from the runtime folder.
pub const TESSERACT_SCRATCH_PREFIX: &str = "annotate-ocr-";

fn sweep_named(dir: &Path, prefix: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for path in entries.filter_map(Result::ok).map(|e| e.path()) {
        if named(&path, prefix, ".png") && regular(&path) {
            let _ = fs::remove_file(path);
        }
    }
}

/// Deletes every draft and OCR scratch file a crashed run left in the runtime folder `dir`.
pub fn sweep_drafts(dir: &Path) {
    sweep_named(dir, "reaper-annotate-draft-");
    sweep_named(dir, TESSERACT_SCRATCH_PREFIX);
}

/// Deletes the OCR scratch copies a crashed run left in Reaper's media folder `dir`.
pub fn sweep_ocr_scratch(dir: &Path) {
    sweep_named(dir, OCR_SCRATCH_PREFIX);
}

/// The Studio project JSON for a fresh screenshot.
pub fn screenshot_project(
    id: &str,
    title: &str,
    created_at: &str,
    image_path: &str,
    (width, height): (i32, i32),
) -> serde_json::Value {
    serde_json::json!({
        "kind": "screenshot",
        "id": id,
        "title": title,
        "created_at": created_at,
        "image_path": image_path,
        "width": width,
        "height": height,
        "backdrop": {
            "kind": "gradient", "preset_id": "graphite",
            "color_a": "#2A2A2E", "color_b": "#18181B", "color_c": "#0C0C0E",
            "angle": 160.0, "noise": 0.02
        },
        "frame": {
            "padding": 48.0, "radius": 18.0, "shadow": 0.65, "inset": 0.0,
            "aspect": "auto", "browser_bar": false
        },
        "annotations": []
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::time::SystemTime;

    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(tag: &str) -> io::Result<Self> {
            let nanos = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir()
                .join(format!("reaper-prov-{tag}-{}-{nanos}", std::process::id()));
            fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn provenance_comes_from_sidecars_never_from_lookalike_files() -> io::Result<()> {
        let root = TempDir::new("resolve")?;
        let media = root.0.join("media");
        let pics = root.0.join("Screenshots");
        fs::create_dir_all(&media)?;
        fs::create_dir_all(&pics)?;
        let shot = media.join("shot-1.png");
        let twin = pics.join("Reaper_20270101_000000.png");
        let lookalike = pics.join("Reaper_20270101_000001.png");
        fs::write(&shot, b"same")?;
        fs::write(&twin, b"same")?;
        fs::write(&lookalike, b"same")?;

        let bare = resolve(&shot, &media, &pics);
        assert_eq!(bare.media.as_deref(), Some(shot.as_path()));
        assert_eq!(bare.picture, None, "same size and time is not a twin");
        assert_eq!(bare.project_id.as_deref(), Some("shot-1"));
        assert!(!bare.draft);

        write_links(
            &shot,
            &Links {
                picture: Some(twin.clone()),
                project_id: Some("shot-1".into()),
            },
        )?;
        let linked = resolve(&shot, &media, &pics);
        assert_eq!(linked.picture.as_deref(), Some(twin.as_path()));
        let from_twin = resolve(&twin, &media, &pics);
        assert_eq!(from_twin.media.as_deref(), Some(shot.as_path()));
        assert_eq!(from_twin.project_id.as_deref(), Some("shot-1"));
        let other = resolve(&lookalike, &media, &pics);
        assert_eq!(other.media, None, "an unlinked picture has no media twin");
        assert_eq!(linked_pictures(&media), HashSet::from([twin]));

        let outside = root.0.join("x.png");
        fs::write(&outside, b"x")?;
        assert_eq!(
            resolve(&outside, &media, &pics),
            Source {
                path: outside,
                ..Source::default()
            }
        );
        Ok(())
    }

    #[test]
    fn drafts_are_private_and_swept() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let root = TempDir::new("draft")?;
        let path = write_draft(&root.0, "abc", b"png")?;
        assert!(path.ends_with("reaper-annotate-draft-abc.png"));
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        assert!(
            write_draft(&root.0, "abc", b"png").is_err(),
            "never overwrites"
        );
        let keep = root.0.join("other.png");
        fs::write(&keep, b"k")?;
        let tess = root.0.join(format!("{TESSERACT_SCRATCH_PREFIX}1-0.png"));
        fs::write(&tess, b"t")?;
        let media = root.0.join("media");
        fs::create_dir(&media)?;
        let scratch = media.join(format!("{OCR_SCRATCH_PREFIX}1-0.png"));
        fs::write(&scratch, b"s")?;
        let shot = media.join("shot-1.png");
        fs::write(&shot, b"p")?;
        sweep_drafts(&root.0);
        assert!(!path.exists());
        assert!(!tess.exists(), "tesseract scratch swept");
        assert!(keep.exists());
        assert!(scratch.exists(), "the media folder is swept separately");
        sweep_ocr_scratch(&media);
        assert!(!scratch.exists(), "bridge OCR scratch swept");
        assert!(shot.exists(), "captures are never swept");
        Ok(())
    }
}
