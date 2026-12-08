//! The running overlay's command socket, `$XDG_RUNTIME_DIR/reaper/overlay.sock` (0600, in a
//! 0700 folder): a launch that finds an overlay listening hands it one line and exits, so a
//! warm overlay starts a capture without loading GTK, fonts or CSS again. A launch that
//! finds no listener (no socket, or one a dead overlay left behind) starts the overlay
//! itself; one that finds another launch still starting it waits briefly for its socket.
//!
//! The protocol: one command line in, `ok\n` back when it was taken (anything else when it
//! wasn't), within [`REPLY_BUDGET`].

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The socket's name in Reaper's runtime folder.
pub const SOCKET_NAME: &str = "overlay.sock";
/// The overlay instance lock's name beside it.
pub const LOCK_NAME: &str = "overlay.lock";
/// How long the overlay has to read a command and answer.
pub const REPLY_BUDGET: Duration = Duration::from_secs(2);
/// How long a launch waits for an overlay that another launch is still starting.
pub const STARTING_WAIT: Duration = Duration::from_millis(2500);
const RETRY_EVERY: Duration = Duration::from_millis(40);

pub fn socket_path() -> PathBuf {
    crate::bridge_client::runtime_dir().join(SOCKET_NAME)
}

pub fn lock_path() -> PathBuf {
    crate::bridge_client::runtime_dir().join(LOCK_NAME)
}

#[derive(Debug, PartialEq, Eq)]
pub enum SendError {
    /// Nothing listens: there is no socket, or the one there was left by an overlay that
    /// has gone.
    NoListener,
    /// The overlay answered without taking the command.
    Refused(String),
    /// The overlay was reached but didn't answer in time, or the line couldn't be sent.
    Io(String),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoListener => f.write_str("no overlay is running"),
            Self::Refused(answer) => write!(f, "the overlay refused the command ({answer})"),
            Self::Io(error) => write!(f, "the overlay didn't answer: {error}"),
        }
    }
}

/// Sends `line` to the overlay listening at `socket` and waits up to `budget` for its
/// answer. A socket nobody listens on is removed when `lock` shows no overlay holds it.
pub fn send_to(socket: &Path, lock: &Path, line: &str, budget: Duration) -> Result<(), SendError> {
    if line.is_empty() || line.contains(['\n', '\r', '\0']) {
        return Err(SendError::Refused("not one line".into()));
    }
    let mut stream = match UnixStream::connect(socket) {
        Ok(stream) => stream,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(SendError::NoListener),
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
            remove_if_stale(socket, lock);
            return Err(SendError::NoListener);
        }
        Err(error) => return Err(SendError::Io(error.to_string())),
    };
    let io_err = |e: io::Error| SendError::Io(e.to_string());
    stream.set_read_timeout(Some(budget)).map_err(io_err)?;
    stream.set_write_timeout(Some(budget)).map_err(io_err)?;
    stream
        .write_all(format!("{line}\n").as_bytes())
        .map_err(io_err)?;
    let mut answer = String::new();
    BufReader::new(io::Read::take(stream, 256))
        .read_line(&mut answer)
        .map_err(io_err)?;
    match answer.trim() {
        "ok" => Ok(()),
        other => Err(SendError::Refused(other.to_owned())),
    }
}

/// [`send_to`], retried while nothing listens yet, for up to `wait`: for a launch that
/// found another launch holding the instance lock while it starts the overlay.
pub fn send_when_listening(
    socket: &Path,
    lock: &Path,
    line: &str,
    wait: Duration,
) -> Result<(), SendError> {
    let deadline = Instant::now() + wait;
    loop {
        match send_to(socket, lock, line, REPLY_BUDGET) {
            Err(SendError::NoListener) if Instant::now() < deadline => {
                std::thread::sleep(RETRY_EVERY);
            }
            other => return other,
        }
    }
}

/// Removes `socket` when it is a socket no overlay listens on and no overlay holds `lock`
/// (one that holds it may be about to listen there). Returns whether it was removed.
pub fn remove_if_stale(socket: &Path, lock: &Path) -> bool {
    let is_socket = fs::symlink_metadata(socket).is_ok_and(|m| m.file_type().is_socket());
    if !is_socket {
        return false;
    }
    let Ok(guard) = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(lock)
    else {
        return false;
    };
    if guard.try_lock().is_err() {
        return false;
    }
    let refused = matches!(
        UnixStream::connect(socket),
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused
    );
    refused && fs::remove_file(socket).is_ok()
}

/// Makes `dir` private (0700) when it is this user's and others could reach into it, so the
/// socket inside is only ever reachable by its owner. Errors when it belongs to someone
/// else.
pub fn harden_dir(dir: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(dir)?;
    let me = fs::metadata("/proc/self")?.uid();
    if !meta.is_dir() || meta.uid() != me {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Reaper's runtime folder isn't the user's own",
        ));
    }
    if meta.mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    struct Dir(PathBuf);

    impl Dir {
        fn new(tag: &str) -> io::Result<Self> {
            let dir = std::env::temp_dir().join(format!(
                "reaper-sock-{tag}-{}-{}",
                std::process::id(),
                gtk4::glib::monotonic_time()
            ));
            fs::create_dir_all(&dir)?;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
            Ok(Self(dir))
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A listener that answers the lines it reads with `answer`, then returns them.
    fn serve(
        listener: UnixListener,
        answer: &'static str,
        count: usize,
    ) -> std::thread::JoinHandle<Vec<String>> {
        std::thread::spawn(move || {
            let mut lines = Vec::new();
            for stream in listener.incoming().take(count) {
                let Ok(stream) = stream else { break };
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                lines.push(line.trim_end().to_owned());
                let _ = (&stream).write_all(answer.as_bytes());
            }
            lines
        })
    }

    #[test]
    fn a_listening_overlay_takes_the_line_and_answers_ok() -> io::Result<()> {
        let dir = Dir::new("ok")?;
        let socket = dir.0.join(SOCKET_NAME);
        let lock = dir.0.join(LOCK_NAME);
        let server = serve(UnixListener::bind(&socket)?, "ok\n", 2);
        assert_eq!(
            send_to(&socket, &lock, "ocr-shot lang=deu", REPLY_BUDGET),
            Ok(())
        );
        assert_eq!(send_to(&socket, &lock, "freeze-shot", REPLY_BUDGET), Ok(()));
        let lines = server.join().unwrap_or_default();
        assert_eq!(lines, ["ocr-shot lang=deu", "freeze-shot"]);
        Ok(())
    }

    #[test]
    fn an_unknown_command_is_refused_not_retried() -> io::Result<()> {
        let dir = Dir::new("refused")?;
        let socket = dir.0.join(SOCKET_NAME);
        let lock = dir.0.join(LOCK_NAME);
        let server = serve(UnixListener::bind(&socket)?, "unknown command\n", 1);
        assert_eq!(
            send_to(&socket, &lock, "nonsense", REPLY_BUDGET),
            Err(SendError::Refused("unknown command".into()))
        );
        let _ = server.join();
        for bad in ["", "two\nlines", "nul\0"] {
            assert!(matches!(
                send_to(&socket, &lock, bad, REPLY_BUDGET),
                Err(SendError::Refused(_))
            ));
        }
        Ok(())
    }

    #[test]
    fn a_missing_socket_means_start_the_overlay() -> io::Result<()> {
        let dir = Dir::new("missing")?;
        let socket = dir.0.join(SOCKET_NAME);
        let lock = dir.0.join(LOCK_NAME);
        assert_eq!(
            send_to(&socket, &lock, "freeze-shot", REPLY_BUDGET),
            Err(SendError::NoListener)
        );
        Ok(())
    }

    #[test]
    fn a_dead_overlays_socket_is_cleared_unless_one_is_starting() -> io::Result<()> {
        let dir = Dir::new("stale")?;
        let socket = dir.0.join(SOCKET_NAME);
        let lock = dir.0.join(LOCK_NAME);
        drop(UnixListener::bind(&socket)?);
        assert!(socket.exists(), "a dead listener leaves its socket behind");

        let starting = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock)?;
        starting.lock()?;
        assert_eq!(
            send_to(&socket, &lock, "freeze-shot", REPLY_BUDGET),
            Err(SendError::NoListener)
        );
        assert!(
            socket.exists(),
            "an overlay holding the lock may be about to listen"
        );
        drop(starting);

        assert_eq!(
            send_to(&socket, &lock, "freeze-shot", REPLY_BUDGET),
            Err(SendError::NoListener)
        );
        assert!(!socket.exists(), "the stale socket is gone");

        fs::write(&socket, b"not a socket")?;
        assert!(!remove_if_stale(&socket, &lock), "only sockets are removed");
        assert!(socket.exists());
        Ok(())
    }

    #[test]
    fn a_silent_overlay_times_out_instead_of_hanging_the_launch() -> io::Result<()> {
        let dir = Dir::new("silent")?;
        let socket = dir.0.join(SOCKET_NAME);
        let lock = dir.0.join(LOCK_NAME);
        let listener = UnixListener::bind(&socket)?;
        let started = Instant::now();
        let result = send_to(&socket, &lock, "freeze-shot", Duration::from_millis(150));
        assert!(matches!(result, Err(SendError::Io(_))), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(listener);
        Ok(())
    }

    #[test]
    fn a_launch_waits_for_an_overlay_that_is_still_starting() -> io::Result<()> {
        let dir = Dir::new("starting")?;
        let socket = dir.0.join(SOCKET_NAME);
        let lock = dir.0.join(LOCK_NAME);
        let bind_at = socket.clone();
        let late = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            UnixListener::bind(&bind_at).map(|l| serve(l, "ok\n", 1))
        });
        let result = send_when_listening(&socket, &lock, "freeze-shot", STARTING_WAIT);
        assert_eq!(result, Ok(()));
        if let Ok(Ok(server)) = late.join() {
            assert_eq!(server.join().unwrap_or_default(), ["freeze-shot"]);
        }
        let empty = Dir::new("never")?;
        let started = Instant::now();
        assert_eq!(
            send_when_listening(
                &empty.0.join(SOCKET_NAME),
                &empty.0.join(LOCK_NAME),
                "freeze-shot",
                Duration::from_millis(120)
            ),
            Err(SendError::NoListener)
        );
        assert!(started.elapsed() >= Duration::from_millis(120));
        Ok(())
    }

    #[test]
    fn the_runtime_folder_is_made_private() -> io::Result<()> {
        let dir = Dir::new("harden")?;
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o755))?;
        harden_dir(&dir.0)?;
        assert_eq!(fs::metadata(&dir.0)?.mode() & 0o777, 0o700);
        assert!(harden_dir(&dir.0.join("absent")).is_err());
        Ok(())
    }
}
