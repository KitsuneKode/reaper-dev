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
use std::path::Path;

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
}
