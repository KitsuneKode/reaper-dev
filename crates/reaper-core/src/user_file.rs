//! Files Reaper makes for the person (exported videos and GIFs, screenshots in
//! `~/Pictures/Screenshots`, replays, a copy saved to a folder they chose) end with the mode
//! any of their apps would give them, so whatever they share or attach it from can read it.
//! Reaper's own data (projects, media, locks, revisions) stays private.
//!
//! The bridge runs as a systemd service with `UMask=0077`, which is right for its own data
//! but would leave every export at 0600; the mode comes from the session's umask instead
//! (the user service manager's), and is applied only once the file is whole.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The umask when no other can be read: the usual session default.
pub const DEFAULT_UMASK: u32 = 0o022;

/// The umask a file the person makes in their session gets: the user service manager's when
/// this runs as one of its services (`$MANAGERPID`, set by systemd), else this process's own.
pub fn session_umask() -> u32 {
    std::env::var("MANAGERPID")
        .ok()
        .filter(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|pid| umask_in(&format!("/proc/{pid}/status")))
        .or_else(|| umask_in("/proc/self/status"))
        .unwrap_or(DEFAULT_UMASK)
}

fn umask_in(status: &str) -> Option<u32> {
    parse_umask(&fs::read_to_string(status).ok()?)
}

/// The `Umask:` field of a `/proc/<pid>/status` text.
pub fn parse_umask(status: &str) -> Option<u32> {
    let value = status.lines().find_map(|l| l.strip_prefix("Umask:"))?;
    u32::from_str_radix(value.trim(), 8)
        .ok()
        .filter(|m| *m <= 0o777)
}

/// The mode a new regular file gets under `umask`.
pub fn user_file_mode(umask: u32) -> u32 {
    0o666 & !umask & 0o777
}

/// Gives the finished file at `path` the mode the session would have given it. Call it on a
/// file written private (0600) once every byte is in, before it takes its final name.
pub fn share_with_user(path: &Path) -> io::Result<()> {
    share_with_user_as(path, session_umask())
}

/// [`share_with_user`] under an explicit `umask`.
pub fn share_with_user_as(path: &Path, umask: u32) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(user_file_mode(umask)))
}

/// Where screenshots are saved: `Screenshots` in the person's Pictures folder, the one
/// `XDG_PICTURES_DIR` names in the environment or in `user-dirs.dirs`, else `~/Pictures`.
pub fn screenshots_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .unwrap_or_else(|| PathBuf::from("/"));
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let user_dirs = fs::read_to_string(config.join("user-dirs.dirs")).ok();
    let env = std::env::var("XDG_PICTURES_DIR").ok();
    pictures_root(env.as_deref(), user_dirs.as_deref(), &home).join("Screenshots")
}

/// The Pictures folder from an `XDG_PICTURES_DIR` value in the environment, then from the
/// text of `user-dirs.dirs`, then `home/Pictures`. A value that is relative, empty or the
/// home folder itself (xdg-user-dirs' way to turn a folder off) is skipped.
pub fn pictures_root(env: Option<&str>, user_dirs: Option<&str>, home: &Path) -> PathBuf {
    let usable = |dir: PathBuf| {
        (dir.is_absolute() && dir.components().count() > 1 && dir != home).then_some(dir)
    };
    let expand = |raw: &str| {
        let raw = raw.trim();
        let rest = raw
            .strip_prefix("$HOME")
            .or_else(|| raw.strip_prefix("${HOME}"));
        match rest {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                Some(home.join(rest.trim_start_matches('/')))
            }
            Some(_) => None,
            None => Some(PathBuf::from(raw)),
        }
    };
    env.and_then(expand)
        .and_then(usable)
        .or_else(|| {
            user_dirs?.lines().find_map(|line| {
                let value = line.trim().strip_prefix("XDG_PICTURES_DIR=")?;
                let value = value.trim().strip_prefix('"')?.strip_suffix('"')?;
                expand(value).and_then(usable)
            })
        })
        .unwrap_or_else(|| home.join("Pictures"))
}

/// A saved screenshot's name, `Screenshot_<stamp>.png` like the desktop's own screenshots,
/// with `-<n>` from the second try on.
pub fn screenshot_name(stamp: &str, attempt: usize) -> String {
    if attempt <= 1 {
        format!("Screenshot_{stamp}.png")
    } else {
        format!("Screenshot_{stamp}-{attempt}.png")
    }
}

/// A screenshot Reaper saves in the screenshots folder: `Screenshot_*.png`, or `Reaper_*.png`
/// from before Reaper used the desktop's naming.
pub fn is_screenshot_name(name: &str) -> bool {
    (name.starts_with("Screenshot_") || name.starts_with("Reaper_")) && name.ends_with(".png")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::OpenOptionsExt;

    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(tag: &str) -> io::Result<Scratch> {
        let dir = std::env::temp_dir().join(format!(
            "reaper-user-file-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Scratch(dir))
    }

    fn mode(path: &Path) -> io::Result<u32> {
        Ok(fs::metadata(path)?.permissions().mode() & 0o777)
    }

    #[test]
    fn the_mode_follows_the_session_umask_not_the_service_one() {
        assert_eq!(user_file_mode(0o022), 0o644);
        assert_eq!(user_file_mode(0o002), 0o664);
        assert_eq!(user_file_mode(0o027), 0o640);
        assert_eq!(user_file_mode(0o077), 0o600);
        assert_eq!(user_file_mode(0), 0o666);
        assert_eq!(user_file_mode(0o7777), 0);
    }

    #[test]
    fn the_umask_is_read_from_proc_status() {
        let status = "Name:\tsystemd\nUmask:\t0022\nState:\tS (sleeping)\n";
        assert_eq!(parse_umask(status), Some(0o022));
        assert_eq!(parse_umask("Umask:\t0077\n"), Some(0o077));
        assert_eq!(parse_umask("Name:\tx\n"), None);
        assert_eq!(parse_umask("Umask:\tzz\n"), None);
        assert_eq!(parse_umask("Umask:\t17777\n"), None);
        assert!(
            parse_umask(&fs::read_to_string("/proc/self/status").unwrap_or_default()).is_some()
        );
        assert!(session_umask() <= 0o777);
    }

    #[test]
    fn a_file_written_private_is_shared_only_once_whole() -> io::Result<()> {
        let dir = scratch("whole")?;
        let path = dir.0.join("Reaper_20270101_000000.png");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        io::Write::write_all(&mut file, b"\x89PNG\r\n\x1a\nhalf")?;
        assert_eq!(mode(&path)?, 0o600, "private while it is being written");
        io::Write::write_all(&mut file, b" and the rest")?;
        drop(file);
        share_with_user_as(&path, 0o022)?;
        assert_eq!(mode(&path)?, 0o644);
        share_with_user_as(&path, 0o027)?;
        assert_eq!(mode(&path)?, 0o640);
        Ok(())
    }

    #[test]
    fn pictures_follow_xdg_pictures_dir_then_user_dirs_then_home() {
        let home = Path::new("/home/me");
        assert_eq!(
            pictures_root(None, None, home),
            PathBuf::from("/home/me/Pictures")
        );
        assert_eq!(
            pictures_root(Some("/data/pics"), None, home),
            PathBuf::from("/data/pics")
        );
        assert_eq!(
            pictures_root(Some("$HOME/Bilder"), None, home),
            PathBuf::from("/home/me/Bilder")
        );
        let dirs = "# written by xdg-user-dirs-update\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_PICTURES_DIR=\"$HOME/Images\"\n";
        assert_eq!(
            pictures_root(None, Some(dirs), home),
            PathBuf::from("/home/me/Images")
        );
        assert_eq!(
            pictures_root(Some("/env/wins"), Some(dirs), home),
            PathBuf::from("/env/wins"),
            "the environment comes before the file"
        );
        assert_eq!(
            pictures_root(Some("relative/pics"), Some(dirs), home),
            PathBuf::from("/home/me/Images"),
            "a relative value is ignored"
        );
        assert_eq!(
            pictures_root(None, Some("XDG_PICTURES_DIR=\"$HOME/\"\n"), home),
            PathBuf::from("/home/me/Pictures"),
            "a folder turned off falls back to ~/Pictures"
        );
        assert_eq!(
            pictures_root(None, Some("XDG_PICTURES_DIR=\"/mnt/photos\"\n"), home),
            PathBuf::from("/mnt/photos")
        );
        assert_eq!(
            pictures_root(Some("$HOMEWORK/x"), None, home),
            PathBuf::from("/home/me/Pictures")
        );
        assert_eq!(pictures_root(Some(""), None, home), home.join("Pictures"));
    }

    #[test]
    fn screenshots_are_named_like_the_desktops() {
        assert_eq!(
            screenshot_name("20261205_141500", 1),
            "Screenshot_20261205_141500.png"
        );
        assert_eq!(
            screenshot_name("20261205_141500", 3),
            "Screenshot_20261205_141500-3.png"
        );
        assert!(is_screenshot_name("Screenshot_20261205_141500.png"));
        assert!(is_screenshot_name("Reaper_20261205_141500.png"));
        assert!(!is_screenshot_name("Screenshot_20261205_141500.jpg"));
        assert!(!is_screenshot_name("shot-1.png"));
    }
}
