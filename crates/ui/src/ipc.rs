//! Blocking IPC to the daemon over its Unix socket.

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::thread;

use futures::channel::mpsc::UnboundedSender;
use serde_json::Value;

use crate::proto::{parse_push, Push};

/// One request on a new connection. Returns the reply line as JSON.
pub fn request(sock: &Path, req: &Value) -> io::Result<Value> {
    let mut s = UnixStream::connect(sock)?;
    s.write_all(format!("{req}\n").as_bytes())?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line)?;
    serde_json::from_str(&line).map_err(io::Error::other)
}

/// Subscribe to pushed events. A reader thread blocks on the socket and sends each event to `tx`.
/// Events from a remote machine (`host`) get its prefix on their ids and paths.
/// The thread ends when the daemon closes the connection or `tx` is dropped.
pub fn subscribe(sock: &Path, host: Option<String>, tx: UnboundedSender<Push>) -> io::Result<()> {
    let mut s = UnixStream::connect(sock)?;
    s.write_all(b"{\"cmd\":\"subscribe\"}\n")?;
    let reader = BufReader::new(s.try_clone()?);
    thread::spawn(move || {
        for line in reader.lines() {
            let Ok(mut line) = line else { break };
            if let Some(host) = &host {
                let Ok(mut v) = serde_json::from_str::<Value>(&line) else { continue };
                crate::machines::tag(&mut v, host);
                line = v.to_string();
            }
            if let Some(push) = parse_push(&line) {
                if tx.unbounded_send(push).is_err() {
                    break;
                }
            }
        }
    });
    Ok(())
}
