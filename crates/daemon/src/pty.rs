//! PTY host: run a command in a pseudo-terminal, stream output, report exit.

use std::io::{self, Read, Write};
use std::process::Command;

use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};

pub const DEFAULT_ROWS: u16 = 24;
pub const DEFAULT_COLS: u16 = 80;

pub struct Pane {
    pub writer: Box<dyn Write + Send>,
    pub killer: Box<dyn ChildKiller + Send + Sync>,
    /// The child's pid. It leads its own session and process group.
    pub pid: Option<u32>,
    master: Box<dyn MasterPty + Send>,
}

impl Pane {
    /// Resize the PTY. The child receives SIGWINCH.
    pub fn resize(&self, rows: u16, cols: u16) -> io::Result<()> {
        self.master.resize(size(rows, cols)?).map_err(other)
    }
}

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

fn size(rows: u16, cols: u16) -> io::Result<PtySize> {
    if rows == 0 || cols == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "rows and cols must be greater than 0",
        ));
    }
    Ok(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    })
}

fn builder(cmd: &Command) -> CommandBuilder {
    let mut b = CommandBuilder::new(cmd.get_program());
    b.args(cmd.get_args());
    if let Some(dir) = cmd.get_current_dir() {
        b.cwd(dir);
    }
    for (k, v) in cmd.get_envs() {
        match v {
            Some(v) => b.env(k, v),
            None => b.env_remove(k),
        }
    }
    b
}

/// Spawn `cmd` in a new PTY. One reader thread per pane blocks on output
/// (no polling), then calls `on_exit` with the exit code (u32::MAX if unknown).
pub fn spawn(
    cmd: &Command,
    rows: u16,
    cols: u16,
    mut on_output: impl FnMut(&[u8]) + Send + 'static,
    on_exit: impl FnOnce(u32) + Send + 'static,
) -> io::Result<Pane> {
    // Darwin's child-side fork hook reads libnotify globals before fork returns.
    // Initialize them in the parent so a child cannot inherit an unfinished os_once.
    #[cfg(target_os = "macos")]
    {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            unsafe extern "C" {
                fn notify_is_valid_token(token: libc::c_int) -> bool;
            }
            // The public token lookup initializes libnotify without a registration.
            unsafe { notify_is_valid_token(-1) };
        });
    }
    let pair = {
        // Concurrent Darwin openpty calls can fail before any child is created.
        #[cfg(target_os = "macos")]
        let _allocation = {
            static OPEN: std::sync::Mutex<()> = std::sync::Mutex::new(());
            OPEN.lock().unwrap()
        };
        native_pty_system()
            .openpty(size(rows, cols)?)
            .map_err(other)?
    };
    let mut child = pair.slave.spawn_command(builder(cmd)).map_err(other)?;
    drop(pair.slave); // so the reader gets EOF when the child exits
    let mut reader = pair.master.try_clone_reader().map_err(other)?;
    let writer = pair.master.take_writer().map_err(other)?;
    let killer = child.clone_killer();
    let pid = child.process_id();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => on_output(&buf[..n]),
            }
        }
        let code = child.wait().map(|s| s.exit_code()).unwrap_or(u32::MAX);
        on_exit(code);
    });
    // The master stays in the pane (needed for resize); the pane drops on exit.
    Ok(Pane {
        writer,
        killer,
        pid,
        master: pair.master,
    })
}

/// Bytes at the end of `b` that start a UTF-8 character the next read will finish.
pub(crate) fn utf8_tail(b: &[u8]) -> usize {
    for back in 1..=b.len().min(3) {
        let byte = b[b.len() - back];
        if byte & 0xC0 != 0x80 {
            let need = match byte {
                0xC0..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF7 => 4,
                _ => 1,
            };
            return if need > back { back } else { 0 };
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;
    #[test]
    fn a_split_character_waits_for_its_last_bytes() {
        let eye = "a👀".as_bytes();
        assert_eq!(utf8_tail(&eye[..3]), 2);
        assert_eq!(utf8_tail(eye), 0);
        assert_eq!(utf8_tail(b"plain"), 0);
        assert_eq!(utf8_tail(&"é".as_bytes()[..1]), 1);
    }


    #[test]
    fn concurrent_children_run_and_exit() {
        const CHILDREN: usize = 16;
        let start = std::sync::Barrier::new(CHILDREN);
        std::thread::scope(|scope| {
            for id in 0..CHILDREN {
                let start = &start;
                scope.spawn(move || {
                    let (tx, rx) = mpsc::channel();
                    let mut cmd = Command::new("/bin/sh");
                    cmd.args(["-c", r#"read -r line && [ "$line" = "$1" ]"#, "sh"])
                        .arg(id.to_string());
                    start.wait();
                    let mut pane = spawn(
                        &cmd,
                        DEFAULT_ROWS,
                        DEFAULT_COLS,
                        |_| {},
                        move |code| tx.send(code).unwrap(),
                    )
                    .unwrap();
                    writeln!(pane.writer, "{id}").unwrap();
                    let code = rx.recv_timeout(Duration::from_secs(10)).unwrap();
                    assert_eq!(code, 0, "child {id}");
                });
            }
        });
    }

    #[test]
    fn echo_output_and_exit() {
        let (tx, rx) = mpsc::channel();
        let out_tx = tx.clone();
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo hi; exit 3"]);
        let _pane = spawn(
            &cmd,
            DEFAULT_ROWS,
            DEFAULT_COLS,
            move |b| out_tx.send(Err(b.to_vec())).unwrap(),
            move |code| tx.send(Ok(code)).unwrap(),
        )
        .unwrap();
        let mut output = Vec::new();
        let code = loop {
            match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                Err(bytes) => output.extend(bytes),
                Ok(code) => break code,
            }
        };
        assert!(String::from_utf8_lossy(&output).contains("hi"));
        assert_eq!(code, 3);
    }

    #[test]
    fn resize_reaches_child() {
        let (tx, rx) = mpsc::channel();
        let out_tx = tx.clone();
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 0.3; stty size"]);
        let pane = spawn(
            &cmd,
            DEFAULT_ROWS,
            DEFAULT_COLS,
            move |b| out_tx.send(Err(b.to_vec())).unwrap(),
            move |code| tx.send(Ok(code)).unwrap(),
        )
        .unwrap();
        pane.resize(40, 120).unwrap();
        assert!(pane.resize(0, 80).is_err());
        let mut output = Vec::new();
        while let Ok(Err(bytes)) = rx.recv_timeout(Duration::from_secs(10)) {
            output.extend(bytes);
        }
        assert!(String::from_utf8_lossy(&output).contains("40 120"));
    }
}
