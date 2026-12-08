//! Narrated-capture notes: chapter and note markers said or typed while recording (a Shuush
//! voice note, a chapter key), kept as one JSON object per line in `notes.jsonl` beside the
//! recording, so the Studio and an indexer read them without parsing the project.
//!
//! A line: `{"ts_ms": 12500, "kind": "chapter", "text": "Setup", "source": "voice"}`, where
//! `ts_ms` is milliseconds into the recording. Each note is appended with a single `write`
//! to a file opened `O_APPEND`, so writers in different processes never interleave inside a
//! line; a rewrite goes through a temporary file renamed into place. The file is private
//! (0600) and never followed through a symlink. A reader skips lines it can't read.

use crate::project::ChapterMarker;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The file name inside a recording's folder.
pub const NOTES_FILE: &str = "notes.jsonl";
/// The suffix of a project's notes kept beside `<id>.reaper.json`.
pub const PROJECT_NOTES_SUFFIX: &str = ".notes.jsonl";
/// The longest note text kept; longer text is cut at a character boundary.
pub const MAX_TEXT_CHARS: usize = 2000;
/// The longest `source` name.
const MAX_SOURCE_LEN: usize = 32;
/// The largest notes file read back.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// What a marker is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoteKind {
    /// Starts a chapter; it becomes a chapter marker in the project.
    Chapter,
    /// A remark at a moment, kept for search.
    Note,
    /// A bare point in time to come back to.
    Marker,
    /// Something to do after the take, at the moment it came up.
    Todo,
}

/// One timestamped note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub ts_ms: u64,
    pub kind: NoteKind,
    pub text: String,
    pub source: String,
}

#[derive(Debug, thiserror::Error)]
pub enum NoteError {
    #[error("note source “{0}” must be a short lowercase name")]
    BadSource(String),
    #[error("{0}")]
    Io(#[from] io::Error),
}

impl Note {
    /// A note with its text tidied (control characters but tab dropped, trimmed, at most
    /// [`MAX_TEXT_CHARS`]) and `source` checked to be a short lowercase name such as
    /// `voice`, `keyboard` or `shuush`.
    pub fn new(ts_ms: u64, kind: NoteKind, text: &str, source: &str) -> Result<Self, NoteError> {
        let source = source.trim();
        let valid = !source.is_empty()
            && source.len() <= MAX_SOURCE_LEN
            && source
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
        if !valid {
            return Err(NoteError::BadSource(
                source.chars().take(MAX_SOURCE_LEN).collect(),
            ));
        }
        Ok(Self {
            ts_ms,
            kind,
            text: tidy_text(text),
            source: source.to_owned(),
        })
    }

    fn line(&self) -> io::Result<Vec<u8>> {
        let mut line = serde_json::to_vec(self).map_err(io::Error::other)?;
        line.push(b'\n');
        Ok(line)
    }
}

fn tidy_text(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .filter(|c| !c.is_control() || *c == '\t')
        .collect();
    cleaned.trim().chars().take(MAX_TEXT_CHARS).collect()
}

/// `notes.jsonl` inside a recording's folder.
pub fn notes_path_in(dir: &Path) -> PathBuf {
    dir.join(NOTES_FILE)
}

/// `<id>.notes.jsonl` beside the project `<id>.reaper.json` in `projects`.
pub fn project_notes_path(projects: &Path, id: &str) -> Result<PathBuf, String> {
    let safe = crate::project::validate_project_id(id)?;
    Ok(projects.join(format!("{safe}{PROJECT_NOTES_SUFFIX}")))
}

fn open_flags() -> i32 {
    rustix::fs::OFlags::NOFOLLOW.bits() as i32
}

/// Adds `note` to the end of the notes file at `path`, creating it private (0600).
pub fn append_note(path: &Path, note: &Note) -> Result<(), NoteError> {
    let line = note.line()?;
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(open_flags())
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "notes path isn't a file").into());
    }
    file.write_all(&line)?;
    file.sync_data()?;
    Ok(())
}

/// Every note in the file at `path`, in time order (notes at the same moment keep the order
/// they were written in). A missing file has none; a line that isn't a note is skipped.
pub fn read_notes(path: &Path) -> io::Result<Vec<Note>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(open_flags())
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "notes path isn't a file",
        ));
    }
    let mut body = String::new();
    file.take(MAX_FILE_BYTES).read_to_string(&mut body)?;
    let mut notes: Vec<Note> = body
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    notes.sort_by_key(|n| n.ts_ms);
    Ok(notes)
}

/// Replaces the notes file at `path` with `notes` (sorted by time): written whole to a
/// private temporary file in the same folder, then renamed into place.
pub fn write_notes(path: &Path, notes: &[Note]) -> Result<(), NoteError> {
    let mut sorted = notes.to_vec();
    sorted.sort_by_key(|n| n.ts_ms);
    let mut body = Vec::new();
    for note in &sorted {
        body.extend(note.line()?);
    }
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "notes path has no folder"))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(NOTES_FILE);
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

/// The chapter notes as the project's chapter markers, a chapter with no text titled by
/// its place in the list.
pub fn chapters(notes: &[Note]) -> Vec<ChapterMarker> {
    notes
        .iter()
        .filter(|n| n.kind == NoteKind::Chapter)
        .enumerate()
        .map(|(i, n)| ChapterMarker {
            t_ms: n.ts_ms,
            title: if n.text.is_empty() {
                format!("Chapter {}", i + 1)
            } else {
                n.text.clone()
            },
        })
        .collect()
}

/// The chapters noted for project `id` in `projects`, each kept inside `[0, duration_ms]`;
/// none when the id isn't a project id or nothing was noted.
pub fn chapters_for_project(projects: &Path, id: &str, duration_ms: u64) -> Vec<ChapterMarker> {
    let Ok(path) = project_notes_path(projects, id) else {
        return Vec::new();
    };
    let notes = read_notes(&path).unwrap_or_default();
    let mut marks = chapters(&notes);
    for mark in &mut marks {
        mark.t_ms = mark.t_ms.min(duration_ms);
    }
    marks
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "reaper-notes-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn notes_append_privately_and_read_back_in_time_order() -> Result<(), NoteError> {
        let dir = temp_dir("append");
        let path = notes_path_in(&dir);
        let late = Note::new(9_000, NoteKind::Note, "check the cache", "keyboard")?;
        let early = Note::new(1_500, NoteKind::Chapter, "Setup", "voice")?;
        let tie = Note::new(9_000, NoteKind::Marker, "", "shuush")?;
        for note in [&late, &early, &tie] {
            append_note(&path, note)?;
        }
        assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o600);
        let body = fs::read_to_string(&path)?;
        assert_eq!(body.lines().count(), 3, "one line per note");
        assert!(body.starts_with(
            r#"{"ts_ms":9000,"kind":"note","text":"check the cache","source":"keyboard"}"#
        ));
        assert_eq!(read_notes(&path)?, vec![early, late, tie]);
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn unreadable_lines_are_skipped_and_a_missing_file_has_none() -> Result<(), NoteError> {
        let dir = temp_dir("skip");
        let path = notes_path_in(&dir);
        assert!(read_notes(&path)?.is_empty());
        fs::write(
            &path,
            "{\"ts_ms\":5,\"kind\":\"chapter\",\"text\":\"A\",\"source\":\"voice\"}\n\
             not json\n\
             {\"ts_ms\":6,\"kind\":\"shout\",\"text\":\"B\",\"source\":\"voice\"}\n\
             \n\
             {\"ts_ms\":2,\"kind\":\"marker\",\"text\":\"\",\"source\":\"api\"}",
        )?;
        let notes = read_notes(&path)?;
        assert_eq!(notes.iter().map(|n| n.ts_ms).collect::<Vec<_>>(), [2, 5]);
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn text_is_tidied_and_sources_are_checked() -> Result<(), NoteError> {
        let note = Note::new(0, NoteKind::Note, "  two\nlines\u{7}\tand tab ", "voice")?;
        assert_eq!(note.text, "two lines\tand tab");
        let long = Note::new(0, NoteKind::Note, &"é".repeat(MAX_TEXT_CHARS + 10), "voice")?;
        assert_eq!(long.text.chars().count(), MAX_TEXT_CHARS);
        for bad in ["", "Voice", "a b", "../x", "x\ny", &"s".repeat(33)] {
            assert!(
                matches!(
                    Note::new(0, NoteKind::Note, "t", bad),
                    Err(NoteError::BadSource(_))
                ),
                "{bad:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_rewrite_is_whole_sorted_and_private() -> Result<(), NoteError> {
        let dir = temp_dir("rewrite");
        let path = notes_path_in(&dir);
        append_note(&path, &Note::new(1, NoteKind::Note, "old", "voice")?)?;
        let notes = vec![
            Note::new(30, NoteKind::Chapter, "", "keyboard")?,
            Note::new(10, NoteKind::Chapter, "Intro", "voice")?,
        ];
        write_notes(&path, &notes)?;
        let read = read_notes(&path)?;
        assert_eq!(read.iter().map(|n| n.ts_ms).collect::<Vec<_>>(), [10, 30]);
        assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(&dir)?.count(), 1, "no temporary file stays");
        assert_eq!(
            chapters(&read),
            vec![
                ChapterMarker {
                    t_ms: 10,
                    title: "Intro".into()
                },
                ChapterMarker {
                    t_ms: 30,
                    title: "Chapter 2".into()
                },
            ]
        );
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn a_symlinked_notes_file_is_never_followed() -> Result<(), NoteError> {
        let dir = temp_dir("symlink");
        let target = dir.join("elsewhere");
        fs::write(&target, "")?;
        let path = notes_path_in(&dir);
        std::os::unix::fs::symlink(&target, &path)?;
        let note = Note::new(1, NoteKind::Note, "x", "voice")?;
        assert!(append_note(&path, &note).is_err());
        assert!(read_notes(&path).is_err());
        assert_eq!(fs::read_to_string(&target)?, "", "the target is untouched");
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn a_take_gets_its_noted_chapters_inside_its_length() -> Result<(), NoteError> {
        let dir = temp_dir("take");
        let path = project_notes_path(&dir, "rec-7").map_err(io::Error::other)?;
        append_note(
            &path,
            &Note::new(4_000, NoteKind::Chapter, "Deploy", "shuush")?,
        )?;
        append_note(
            &path,
            &Note::new(9_000, NoteKind::Todo, "fix copy", "keyboard")?,
        )?;
        append_note(&path, &Note::new(99_000, NoteKind::Chapter, "", "voice")?)?;
        assert!(fs::read_to_string(&path)?.contains(r#""kind":"todo""#));
        assert_eq!(
            chapters_for_project(&dir, "rec-7", 60_000),
            vec![
                ChapterMarker {
                    t_ms: 4_000,
                    title: "Deploy".into()
                },
                ChapterMarker {
                    t_ms: 60_000,
                    title: "Chapter 2".into()
                },
            ]
        );
        assert!(chapters_for_project(&dir, "../rec-7", 60_000).is_empty());
        assert!(chapters_for_project(&dir, "rec-8", 60_000).is_empty());
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn project_notes_sit_beside_the_project() {
        let dir = Path::new("/p");
        assert_eq!(
            project_notes_path(dir, "rec-123").ok(),
            Some(PathBuf::from("/p/rec-123.notes.jsonl"))
        );
        assert!(project_notes_path(dir, "../evil").is_err());
    }
}
