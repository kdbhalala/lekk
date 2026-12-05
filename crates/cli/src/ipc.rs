//! Client side of the daemon socket: one JSON line out, one JSON line back.

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use serde_json::Value;

const START_TRIES: u32 = 50;
const START_WAIT: Duration = Duration::from_millis(20);

/// Socket path, same rule as the daemon: `$LEKK_SOCKET`, else `$LEKK_HOME/lekk.sock`, else `$XDG_RUNTIME_DIR`, else the macOS cache dir.
// ponytail: duplicates the daemon's socket rule; move to core when a second caller needs it.
pub fn socket_path() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("LEKK_SOCKET") {
        return Ok(PathBuf::from(p));
    }
    if let Some(home) = std::env::var_os("LEKK_HOME").filter(|h| !h.is_empty()) {
        return Ok(PathBuf::from(home).join("lekk.sock"));
    }
    let base = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) => PathBuf::from(d),
        None => match std::env::var_os("HOME") {
            Some(h) if !h.is_empty() => PathBuf::from(h).join("Library/Caches"),
            _ => return Err("HOME is not set".into()),
        },
    };
    Ok(base.join("lekk/lekk.sock"))
}

pub struct Ipc {
    w: UnixStream,
    r: BufReader<UnixStream>,
}

impl Ipc {
    /// Connect to the daemon. If nothing listens, start the `daemon` binary next to this one.
    /// `quiet` closes the daemon's stderr too, so a caller such as `ssh host lekk daemon --detach` can exit.
    pub fn connect_or_start(sock: &Path, quiet: bool) -> Result<Self, String> {
        if let Ok(ipc) = Self::connect(sock) {
            return Ok(ipc);
        }
        start_daemon(quiet)?;
        for _ in 0..START_TRIES {
            thread::sleep(START_WAIT); // bounded wait for the new daemon's socket, at most 1 s
            if let Ok(ipc) = Self::connect(sock) {
                return Ok(ipc);
            }
        }
        Err(format!("daemon did not start at {}", sock.display()))
    }

    fn connect(sock: &Path) -> io::Result<Self> {
        let w = UnixStream::connect(sock)?;
        let r = BufReader::new(w.try_clone()?);
        Ok(Ipc { w, r })
    }

    /// Send one request and return the reply. A reply with `ok: false` becomes an error.
    pub fn request(&mut self, req: &Value) -> Result<Value, String> {
        self.send(req)?;
        let v = self
            .next_line()
            .map_err(|e| e.to_string())?
            .ok_or("daemon closed the connection")?;
        match v["ok"].as_bool() {
            Some(true) => Ok(v),
            _ => Err(v["error"].as_str().unwrap_or("daemon error").to_string()),
        }
    }

    pub fn send(&mut self, req: &Value) -> Result<(), String> {
        self.w
            .write_all(format!("{req}\n").as_bytes())
            .map_err(|e| e.to_string())
    }

    /// Read the next pushed line. `Ok(None)` at end of stream. A read timeout is `TimedOut` or `WouldBlock`.
    pub fn next_line(&mut self) -> io::Result<Option<Value>> {
        let mut line = String::new();
        if self.r.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        serde_json::from_str(&line)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    pub fn set_idle_timeout(&self, d: Duration) -> io::Result<()> {
        self.r.get_ref().set_read_timeout(Some(d))
    }
}

fn start_daemon(quiet: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // Detached: stdin and stdout are closed and the child is not waited on, so it outlives this
    // process. Stderr is inherited so a startup error (for example, a socket path that is too long) shows.
    Command::new(exe.with_file_name("daemon"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(if quiet { Stdio::null() } else { Stdio::inherit() })
        .spawn()
        .map(drop)
        .map_err(|e| format!("start daemon: {e}"))
}
