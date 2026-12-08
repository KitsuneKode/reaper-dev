//! Answers to expensive, static probes (which encoders `ffmpeg` has, which languages
//! `tesseract` reads, whether the user's service manager runs) kept for the rest of the boot,
//! so a hotkey that starts a fresh process doesn't pay for the same subprocesses every time.
//!
//! An entry holds only for the boot, the Reaper binary and the probed tool it was made with:
//! a reboot (`/proc/sys/kernel/random/boot_id`), a rebuilt or updated Reaper, or an upgraded
//! tool each make it a miss. `REAPER_NO_PROBE_CACHE=1` turns the cache off. Entries live in
//! `$XDG_RUNTIME_DIR/reaper/probes` (a private tmpfs that is gone after a reboot anyway), or
//! `$XDG_CACHE_HOME/reaper/probes` without one, in a 0700 folder as 0600 files. A file that
//! isn't a regular file of this user's, or that others can read, is never trusted.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// The entry format; a different one is a miss.
pub const FORMAT: u32 = 1;
/// The environment variable that turns the cache off.
pub const DISABLE_ENV: &str = "REAPER_NO_PROBE_CACHE";
/// The largest entry read back; anything bigger is not one of ours.
const MAX_ENTRY_BYTES: u64 = 256 * 1024;

/// What an entry has to match to count: the boot and the binary that wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheKey {
    pub boot_id: String,
    pub binary: String,
}

impl CacheKey {
    /// This boot and this executable (its path, size, modification time and version).
    pub fn current() -> Option<Self> {
        let boot_id = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        let boot_id = boot_id.trim();
        if boot_id.is_empty() {
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        Some(Self {
            boot_id: boot_id.to_owned(),
            binary: format!(
                "{}@{}",
                env!("CARGO_PKG_VERSION"),
                file_fingerprint(&exe).unwrap_or_else(|| exe.to_string_lossy().into_owned())
            ),
        })
    }
}

/// `path`'s size and modification time, with the path: changes whenever the file is
/// replaced or rewritten.
pub fn file_fingerprint(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!("{}:{}:{mtime}", path.display(), meta.len()))
}

/// Where `program` runs from: itself when it names a path, else the first executable
/// file of that name on `$PATH`.
pub fn find_program(program: &str) -> Option<PathBuf> {
    if program.is_empty() {
        return None;
    }
    let executable = |p: &Path| {
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        let path = PathBuf::from(program);
        return executable(&path).then_some(path);
    }
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(program))
        .find(|candidate| executable(candidate))
}

#[derive(Serialize, Deserialize)]
struct Entry<T> {
    format: u32,
    key: CacheKey,
    /// The fingerprint of the probed tool, when the answer depends on one.
    #[serde(default)]
    tool: Option<String>,
    value: T,
}

/// The cache: a folder and the key entries must match. `None` inside when it is off.
#[derive(Debug, Clone)]
pub struct ProbeCache {
    inner: Option<(PathBuf, CacheKey)>,
}

impl ProbeCache {
    /// The cache for this process, off when `REAPER_NO_PROBE_CACHE` is set to anything but
    /// `0` or empty, or when there is no boot id to key it by.
    pub fn open() -> Self {
        if disabled_by(std::env::var(DISABLE_ENV).ok().as_deref()) {
            return Self::disabled();
        }
        match (default_dir(), CacheKey::current()) {
            (Some(dir), Some(key)) => Self::at(dir, key),
            _ => Self::disabled(),
        }
    }

    /// A cache in `dir` keyed by `key`.
    pub fn at(dir: PathBuf, key: CacheKey) -> Self {
        Self {
            inner: Some((dir, key)),
        }
    }

    /// A cache that never keeps anything: every lookup probes.
    pub fn disabled() -> Self {
        Self { inner: None }
    }

    pub fn enabled(&self) -> bool {
        self.inner.is_some()
    }

    /// The kept answer for `name`, else `probe()`'s, kept when it is `Some`. A `None` (the
    /// tool is missing, or not ready yet) is asked again next time.
    pub fn get_or_probe<T, F>(&self, name: &str, probe: F) -> Option<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Option<T>,
    {
        self.lookup(name, None, probe)
    }

    /// [`get_or_probe`](Self::get_or_probe) for an answer that comes from running
    /// `program`: it also misses when that program is replaced (an upgrade), and is `None`
    /// without probing when the program isn't installed.
    pub fn get_or_probe_tool<T, F>(&self, name: &str, program: &str, probe: F) -> Option<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Option<T>,
    {
        let tool = find_program(program).and_then(|p| file_fingerprint(&p))?;
        self.lookup(name, Some(tool), probe)
    }

    fn lookup<T, F>(&self, name: &str, tool: Option<String>, probe: F) -> Option<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Option<T>,
    {
        let Some((dir, key)) = &self.inner else {
            return probe();
        };
        let Some(path) = entry_path(dir, name) else {
            return probe();
        };
        if let Some(entry) = read_entry::<T>(&path) {
            if entry.format == FORMAT && &entry.key == key && entry.tool == tool {
                return Some(entry.value);
            }
        }
        let value = probe()?;
        let entry = Entry {
            format: FORMAT,
            key: key.clone(),
            tool,
            value,
        };
        if let Err(error) = write_entry(dir, &path, &entry) {
            eprintln!("reaper: couldn't keep the {name} probe: {error}");
        }
        Some(entry.value)
    }

    /// Forgets `name`, so the next lookup probes again.
    pub fn invalidate(&self, name: &str) {
        if let Some(path) = self
            .inner
            .as_ref()
            .and_then(|(dir, _)| entry_path(dir, name))
        {
            let _ = fs::remove_file(path);
        }
    }
}

/// Whether `REAPER_NO_PROBE_CACHE` holding `value` turns the cache off.
pub fn disabled_by(value: Option<&str>) -> bool {
    value.is_some_and(|v| !matches!(v.trim(), "" | "0" | "false" | "no" | "off"))
}

fn default_dir() -> Option<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    if let Some(runtime) = runtime {
        return Some(runtime.join("reaper").join("probes"));
    }
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| dirs::home_dir().map(|h| h.join(".cache")))?;
    Some(cache.join("reaper").join("probes"))
}

/// A probe's file: names are short lowercase words, so nothing escapes the folder.
fn entry_path(dir: &Path, name: &str) -> Option<PathBuf> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    valid.then(|| dir.join(format!("{name}.json")))
}

/// Whether `meta` is a file only this user can read or write.
fn private_to_us(meta: &fs::Metadata) -> bool {
    meta.uid() == rustix::process::getuid().as_raw() && meta.mode() & 0o077 == 0
}

fn read_entry<T: DeserializeOwned>(path: &Path) -> Option<Entry<T>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || !private_to_us(&meta) || meta.len() > MAX_ENTRY_BYTES {
        return None;
    }
    let mut body = Vec::new();
    file.take(MAX_ENTRY_BYTES).read_to_end(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.uid() != rustix::process::getuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "probe cache folder isn't ours",
        ));
    }
    if meta.mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Writes `entry` whole to a private temporary file and renames it over `path`, so a reader
/// sees the old entry or the new one, never half of either.
fn write_entry<T: Serialize>(dir: &Path, path: &Path, entry: &Entry<T>) -> io::Result<()> {
    ensure_private_dir(dir)?;
    let body = serde_json::to_vec(entry).map_err(io::Error::other)?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("probe"),
        uuid::Uuid::new_v4().simple()
    ));
    let result = (|| {
        let mut file: File = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&body)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "reaper-probes-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn key(boot: &str, binary: &str) -> CacheKey {
        CacheKey {
            boot_id: boot.into(),
            binary: binary.into(),
        }
    }

    #[test]
    fn a_second_lookup_is_served_without_probing() {
        let dir = temp_dir("hit");
        let cache = ProbeCache::at(dir.clone(), key("boot-a", "bin-1"));
        let probes = Cell::new(0);
        let probe = || {
            probes.set(probes.get() + 1);
            Some(vec!["h264_nvenc".to_owned()])
        };
        assert_eq!(
            cache.get_or_probe("hw-encoders", probe),
            Some(vec!["h264_nvenc".to_owned()])
        );
        let again = cache.get_or_probe("hw-encoders", || -> Option<Vec<String>> {
            probes.set(probes.get() + 1);
            None
        });
        assert_eq!(again, Some(vec!["h264_nvenc".to_owned()]));
        assert_eq!(probes.get(), 1, "the second lookup never ran the probe");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_reboot_or_a_new_binary_misses() {
        let dir = temp_dir("invalidate");
        let first = ProbeCache::at(dir.clone(), key("boot-a", "bin-1"));
        assert_eq!(first.get_or_probe("langs", || Some(1u32)), Some(1));
        let rebooted = ProbeCache::at(dir.clone(), key("boot-b", "bin-1"));
        assert_eq!(rebooted.get_or_probe("langs", || Some(2u32)), Some(2));
        let rebuilt = ProbeCache::at(dir.clone(), key("boot-b", "bin-2"));
        assert_eq!(rebuilt.get_or_probe("langs", || Some(3u32)), Some(3));
        assert_eq!(rebuilt.get_or_probe("langs", || Some(4u32)), Some(3));
        rebuilt.invalidate("langs");
        assert_eq!(rebuilt.get_or_probe("langs", || Some(5u32)), Some(5));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_probe_is_asked_again() {
        let dir = temp_dir("none");
        let cache = ProbeCache::at(dir.clone(), key("boot", "bin"));
        assert_eq!(cache.get_or_probe::<bool, _>("systemd-user", || None), None);
        assert_eq!(
            cache.get_or_probe("systemd-user", || Some(true)),
            Some(true)
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn entries_and_their_folder_are_private() {
        let dir = temp_dir("perms");
        let cache = ProbeCache::at(dir.clone(), key("boot", "bin"));
        assert_eq!(cache.get_or_probe("probe", || Some(7u8)), Some(7));
        let dir_mode = fs::metadata(&dir).map(|m| m.mode() & 0o777).ok();
        assert_eq!(dir_mode, Some(0o700));
        let file_mode = fs::metadata(dir.join("probe.json"))
            .map(|m| m.mode() & 0o777)
            .ok();
        assert_eq!(file_mode, Some(0o600));
        let leftovers = fs::read_dir(&dir)
            .map(|d| d.filter_map(Result::ok).count())
            .unwrap_or(0);
        assert_eq!(leftovers, 1, "no temporary file stays behind");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_entry_others_could_have_written_is_ignored() {
        let dir = temp_dir("trust");
        let cache = ProbeCache::at(dir.clone(), key("boot", "bin"));
        assert_eq!(cache.get_or_probe("probe", || Some(1u8)), Some(1));
        let path = dir.join("probe.json");
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o666));
        assert_eq!(cache.get_or_probe("probe", || Some(2u8)), Some(2));
        let mode = fs::metadata(&path).map(|m| m.mode() & 0o777).ok();
        assert_eq!(mode, Some(0o600), "the rewrite is private again");

        let _ = fs::remove_file(&path);
        let decoy = dir.join("decoy.json");
        let _ = fs::write(
            &decoy,
            br#"{"format":1,"key":{"boot_id":"boot","binary":"bin"},"value":9}"#,
        );
        let _ = fs::set_permissions(&decoy, fs::Permissions::from_mode(0o600));
        let _ = std::os::unix::fs::symlink(&decoy, &path);
        assert_eq!(
            cache.get_or_probe("probe", || Some(3u8)),
            Some(3),
            "a symlinked entry is never followed"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_entries_and_odd_names_fall_back_to_probing() {
        let dir = temp_dir("corrupt");
        let cache = ProbeCache::at(dir.clone(), key("boot", "bin"));
        assert_eq!(cache.get_or_probe("probe", || Some(1u8)), Some(1));
        let _ = fs::write(dir.join("probe.json"), b"{not json");
        assert_eq!(cache.get_or_probe("probe", || Some(2u8)), Some(2));
        for name in ["", "../escape", "UPPER", "a/b", &"x".repeat(65)] {
            assert_eq!(cache.get_or_probe(name, || Some(4u8)), Some(4), "{name}");
            assert_eq!(cache.get_or_probe(name, || Some(5u8)), Some(5), "{name}");
        }
        assert!(!dir.parent().is_some_and(|p| p.join("escape.json").exists()));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_tool_upgrade_misses_and_a_missing_tool_never_probes() {
        let dir = temp_dir("tool");
        let tool = dir.join("fake-tool");
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(&tool, b"#!/bin/sh\n");
        let _ = fs::set_permissions(&tool, fs::Permissions::from_mode(0o755));
        let tool_str = tool.to_string_lossy().into_owned();
        let cache = ProbeCache::at(dir.join("cache"), key("boot", "bin"));
        assert_eq!(
            cache.get_or_probe_tool("t", &tool_str, || Some(1u8)),
            Some(1)
        );
        assert_eq!(
            cache.get_or_probe_tool("t", &tool_str, || Some(2u8)),
            Some(1)
        );
        let _ = fs::write(&tool, b"#!/bin/sh\n# upgraded, and longer\n");
        assert_eq!(
            cache.get_or_probe_tool("t", &tool_str, || Some(3u8)),
            Some(3)
        );
        let missing = dir.join("absent-tool").to_string_lossy().into_owned();
        let ran = Cell::new(false);
        let got = cache.get_or_probe_tool("absent", &missing, || {
            ran.set(true);
            Some(1u8)
        });
        assert_eq!(got, None);
        assert!(!ran.get());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_cache_can_be_turned_off() {
        assert!(disabled_by(Some("1")));
        assert!(disabled_by(Some("yes")));
        for off in [None, Some(""), Some("0"), Some("false"), Some(" off ")] {
            assert!(!disabled_by(off), "{off:?}");
        }
        let cache = ProbeCache::disabled();
        assert!(!cache.enabled());
        let probes = Cell::new(0);
        for _ in 0..3 {
            cache.get_or_probe("p", || {
                probes.set(probes.get() + 1);
                Some(1u8)
            });
        }
        assert_eq!(probes.get(), 3);
    }
}
