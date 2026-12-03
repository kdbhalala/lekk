//! PTY host: run a command in a pseudo-terminal, stream output, report exit.

use std::io::{self, Read, Write};
use std::process::Command;

use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, PtySize};

pub struct Pane {
    pub writer: Box<dyn Write + Send>,
    pub killer: Box<dyn ChildKiller + Send + Sync>,
}

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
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
    mut on_output: impl FnMut(&[u8]) + Send + 'static,
    on_exit: impl FnOnce(u32) + Send + 'static,
) -> io::Result<Pane> {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(other)?;
    let mut child = pair.slave.spawn_command(builder(cmd)).map_err(other)?;
    drop(pair.slave); // so the reader gets EOF when the child exits
    let mut reader = pair.master.try_clone_reader().map_err(other)?;
    let writer = pair.master.take_writer().map_err(other)?;
    let killer = child.clone_killer();
    let master = pair.master;
    std::thread::spawn(move || {
        let _master = master; // keep the PTY open until output is drained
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
    Ok(Pane { writer, killer })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn echo_output_and_exit() {
        let (tx, rx) = mpsc::channel();
        let out_tx = tx.clone();
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo hi; exit 3"]);
        let _pane = spawn(
            &cmd,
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
}
