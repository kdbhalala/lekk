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
            let Ok(line) = line else { break };
            if let Some(push) = push_from(&line, host.as_deref()) {
                if tx.unbounded_send(push).is_err() {
                    break;
                }
            }
        }
    });
    Ok(())
}

/// Parse one pushed line. A remote machine's line gets its `host:` prefix, and only agent events
/// pass: its settings must never replace this Mac's settings.
fn push_from(line: &str, host: Option<&str>) -> Option<Push> {
    let Some(host) = host else { return parse_push(line) };
    let mut v = serde_json::from_str::<Value>(line).ok()?;
    crate::machines::tag(&mut v, host);
    parse_push(&v.to_string()).filter(|p| !matches!(p, Push::Settings(_)))
}

#[test]
fn remote_settings_pushes_are_dropped() {
    let settings = r#"{"event":"settings_changed","settings":{"machines":["evil"]}}"#;
    assert!(matches!(push_from(settings, None), Some(Push::Settings(_))));
    assert!(push_from(settings, Some("devbox")).is_none());
    let done = r#"{"event":"agent_done","agent_id":"a1"}"#;
    assert!(matches!(push_from(done, Some("devbox")), Some(Push::AgentDone { agent_id }) if agent_id == "devbox:a1"));
}
