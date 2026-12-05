//! Remote machines over ssh. Each host alias gets a daemon socket forwarded to a local Unix socket.
//! Agent ids and paths from a remote daemon carry a `host:` prefix in the UI; `route` strips it again.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use futures::channel::mpsc::UnboundedSender;
use serde_json::Value;

/// Request and agent fields that hold an agent id or a path on the agent's machine.
const FIELDS: [&str; 7] = ["id", "agent_id", "parent", "repo", "worktree", "repo_path", "worktree_path"];

/// An ssh host alias: letters, digits, dot, dash and underscore. No leading dash, so ssh never reads it as an option.
// ponytail: same rule as the daemon's settings check; the UI checks again before it runs ssh.
pub fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 64
        && !host.starts_with('-')
        && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// The machine in a tagged id or path, such as `devbox` in `devbox:ui-1` or `devbox:/src/app`.
pub fn host_of(tagged: &str) -> Option<&str> {
    if tagged.starts_with('/') {
        return None;
    }
    let (host, _) = tagged.split_once(':')?;
    valid_host(host).then_some(host)
}

/// A tagged id or path without its machine prefix, as that machine knows it.
pub fn untagged(tagged: &str) -> &str {
    match host_of(tagged) {
        Some(host) => &tagged[host.len() + 1..],
        None => tagged,
    }
}

/// Prefix `host:` onto the ids and paths of one agent object from that machine.
pub fn tag_agent(agent: &mut Value, host: &str) {
    for field in FIELDS {
        if let Some(text) = agent[field].as_str().filter(|t| !t.is_empty()) {
            agent[field] = Value::String(format!("{host}:{text}"));
        }
    }
}

/// Tag a pushed event or a list reply from machine `host`.
pub fn tag(value: &mut Value, host: &str) {
    if let Some(id) = value["agent_id"].as_str() {
        value["agent_id"] = Value::String(format!("{host}:{id}"));
    }
    if value["agent"].is_object() {
        tag_agent(&mut value["agent"], host);
    }
    if let Some(agents) = value["agents"].as_array_mut() {
        agents.iter_mut().for_each(|a| tag_agent(a, host));
    }
    if let Some(trees) = value["workspaces"].as_array_mut() {
        trees.iter_mut().for_each(|w| tag_agent(w, host));
    }
    // Search hits.
    for hit in value["hits"].as_array_mut().into_iter().flatten() {
        if let Some(id) = hit["agent_id"].as_str() {
            hit["agent_id"] = Value::String(format!("{host}:{id}"));
        }
    }
}

/// The known machine a request is for, with the prefix removed from its fields. `None` means this Mac.
/// A request without an id or path, such as `kinds`, names its machine in a `machine` field.
pub fn route(req: &mut Value, known: &[String]) -> Option<String> {
    let named = req.as_object_mut().and_then(|o| o.remove("machine"));
    let host = named.as_ref().and_then(Value::as_str)
        .or_else(|| FIELDS.iter().find_map(|f| req[*f].as_str().and_then(host_of)))
        .filter(|h| known.iter().any(|k| k == h))?
        .to_owned();
    for field in FIELDS {
        if let Some(rest) = req[field].as_str().and_then(|t| t.strip_prefix(&format!("{host}:"))) {
            req[field] = Value::String(rest.to_owned());
        }
    }
    Some(host)
}

/// Seconds to wait before reconnect `attempt` (0-based): 1, 2, 4 … at most 30.
pub fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(1u64.checked_shl(attempt).unwrap_or(u64::MAX).min(30))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Connecting,
    Connected,
    /// The ssh error text.
    Failed(String),
}

/// Stops a machine's runner: no more reconnects, and its ssh process ends.
#[derive(Clone, Default)]
pub struct Stop {
    stopped: Arc<AtomicBool>,
    pid: Arc<AtomicU32>,
}

impl Stop {
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let pid = self.pid.load(Ordering::SeqCst);
        if pid != 0 {
            // The whole group: the wrapper shell and the ssh it runs.
            let _ = Command::new("/bin/kill").args(["-TERM", "--", &format!("-{pid}")]).status();
        }
    }
}

/// Keep machine `host` connected on a thread of its own: forward its daemon socket to `local`,
/// report each state change, and reconnect when ssh exits.
pub fn run(host: String, local: PathBuf, tx: UnboundedSender<(String, State)>) -> Stop {
    let stop = Stop::default();
    let handle = stop.clone();
    thread::spawn(move || {
        let mut attempt = 0;
        while !stop.stopped.load(Ordering::SeqCst) {
            if tx.unbounded_send((host.clone(), State::Connecting)).is_err() {
                return;
            }
            let failure = match forward(&host, &local, &stop) {
                Ok(mut child) => {
                    attempt = 0;
                    let _ = tx.unbounded_send((host.clone(), State::Connected));
                    // `wait` closes stdin, which would end the tunnel: keep it open while waiting.
                    let _tie = child.stdin.take();
                    // Blocks until the tunnel drops: the push for this is the process exit.
                    let _ = child.wait();
                    stop.pid.store(0, Ordering::SeqCst);
                    error_text(child.stderr.take(), "ssh exited")
                }
                Err(e) => e,
            };
            if stop.stopped.load(Ordering::SeqCst) {
                return;
            }
            let _ = tx.unbounded_send((host.clone(), State::Failed(failure)));
            thread::sleep(backoff(attempt));
            attempt += 1;
        }
    });
    handle
}

/// Start the remote daemon if needed and forward its socket. Returns the running `ssh -N` once the
/// local socket listens: ssh runs `LocalCommand` only after it set up the forward.
fn forward(host: &str, local: &Path, stop: &Stop) -> Result<std::process::Child, String> {
    if !valid_host(host) {
        return Err(format!("{host} is not a valid ssh host alias"));
    }
    let batch = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"];
    let out = Command::new("ssh").args(batch).arg("--").arg(host)
        .args(["lekk", "daemon", "--detach"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("ssh: {e}"))?;
    if !out.status.success() {
        return Err(last_line(&out.stderr, "lekk daemon did not start on the machine"));
    }
    let remote = String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("").trim().to_owned();
    if !valid_socket_path(&remote) {
        return Err(format!("unexpected socket path from {host}: {remote}"));
    }
    let _ = std::fs::remove_file(local);
    let mut child = tied("ssh").args(batch)
        .args(["-N", "-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=15"])
        .args(["-o", "PermitLocalCommand=yes", "-o", "LocalCommand=echo ready"])
        .arg("-L").arg(format!("{}:{remote}", local.display()))
        .arg("--").arg(host)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ssh: {e}"))?;
    stop.pid.store(child.id(), Ordering::SeqCst);
    let ready = child.stdout.take().is_some_and(|out| {
        BufReader::new(out).lines().map_while(Result::ok).any(|line| line.trim() == "ready")
    });
    if ready {
        return Ok(child);
    }
    let _ = child.wait();
    stop.pid.store(0, Ordering::SeqCst);
    Err(error_text(child.stderr.take(), "ssh exited before the forward was ready"))
}

/// An absolute path of letters, digits, `/`, `.`, `-` and `_`. A `:` would change how `ssh -L`
/// reads the forward spec.
fn valid_socket_path(path: &str) -> bool {
    path.starts_with('/') && path.len() <= 512
        && path.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_'))
}

/// Runs `program` with the arguments added after this, and ends it once its stdin closes. Only this
/// process holds the other end of that pipe, so a killed or crashed UI takes its tunnels with it.
const TIED: &str = r#"exec 3<&0
"$@" </dev/null & p=$!
(cat <&3 >/dev/null 2>&1; kill $p 2>/dev/null) >/dev/null 2>&1 &
exec 3<&-
wait $p"#;

fn tied(program: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", TIED, "sh", program]).stdin(Stdio::piped()).process_group(0);
    command
}

fn error_text(stderr: Option<std::process::ChildStderr>, fallback: &str) -> String {
    let mut text = Vec::new();
    if let Some(mut e) = stderr {
        let _ = e.read_to_end(&mut text);
    }
    last_line(&text, fallback)
}

/// The last non-empty line of ssh's stderr, which names the failure.
fn last_line(bytes: &[u8], fallback: &str) -> String {
    String::from_utf8_lossy(bytes).lines().map(str::trim).rfind(|l| !l.is_empty())
        .unwrap_or(fallback).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hosts_are_plain_aliases() {
        assert!(valid_host("dev-box.local_2"));
        for bad in ["", "-oProxyCommand=x", "a b", "user@host", "a;b", "a/b", "a:b"] {
            assert!(!valid_host(bad), "{bad}");
        }
        assert_eq!(host_of("devbox:ui-1"), Some("devbox"));
        assert_eq!(host_of("/Users/a:b"), None);
        assert_eq!(host_of("ui-1"), None);
    }

    #[test]
    fn remote_socket_paths_are_plain() {
        assert!(valid_socket_path("/home/dev/.local/share/lekk/lekk.sock"));
        for bad in ["", "lekk.sock", "/tmp/a:22", "localhost:22", "/tmp/a b", "/tmp/a\nb", "/tmp/ü", "/tmp/$x"] {
            assert!(!valid_socket_path(bad), "{bad}");
        }
    }

    #[test]
    fn tags_and_routes_round_trip() {
        let mut list = json!({"agents":[{"id":"a1","repo":"/src/app","worktree":"/src/app","parent":""}]});
        tag(&mut list, "devbox");
        assert_eq!(list["agents"][0], json!({"id":"devbox:a1","repo":"devbox:/src/app","worktree":"devbox:/src/app","parent":""}));
        let mut push = json!({"event":"output","agent_id":"a1"});
        tag(&mut push, "devbox");
        assert_eq!(push["agent_id"], "devbox:a1");

        let known = vec!["devbox".to_owned()];
        let mut req = json!({"cmd":"spawn","id":"devbox:ui-9","repo":"devbox:/src/app"});
        assert_eq!(route(&mut req, &known).as_deref(), Some("devbox"));
        assert_eq!(req, json!({"cmd":"spawn","id":"ui-9","repo":"/src/app"}));
        // Local requests and unknown prefixes stay on this Mac, unchanged.
        let mut local = json!({"cmd":"get","id":"other:x"});
        assert_eq!(route(&mut local, &known), None);
        assert_eq!(local["id"], "other:x");
        let mut kinds = json!({"cmd":"kinds","machine":"devbox"});
        assert_eq!(route(&mut kinds, &known).as_deref(), Some("devbox"));
        assert_eq!(kinds, json!({"cmd":"kinds"}));

        let mut hits = json!({"hits":[{"agent_id":"a1","seq":3}]});
        tag(&mut hits, "devbox");
        assert_eq!(hits["hits"][0]["agent_id"], "devbox:a1");
        assert_eq!(untagged("devbox:/src/app"), "/src/app");
        assert_eq!(untagged("/src/app"), "/src/app");
    }

    #[test]
    fn remote_worktree_rows_keep_their_machine_on_selection_and_removal() {
        let mut reply = json!({"workspaces":[{"repo_path":"/repo","worktree_path":"/other","branch":"test"}]});
        tag(&mut reply, "devbox");
        let trees = crate::agents::parse_worktrees(&reply);
        assert_eq!(trees[0].repo, "devbox:/repo");
        let known = ["devbox".to_owned()];
        let mut diff = json!({"cmd":"diff","id":trees[0].id()});
        assert_eq!(route(&mut diff, &known).as_deref(), Some("devbox"));
        assert_eq!(diff["id"], "worktree/other");
        let mut remove = json!({"cmd":"workspace_remove","worktree":trees[0].path});
        assert_eq!(route(&mut remove, &known).as_deref(), Some("devbox"));
        assert_eq!(remove["worktree"], "/other");
    }

    #[test]
    fn tied_process_ends_when_stdin_closes() {
        let mut child = tied("sleep").arg("60").spawn().unwrap();
        let group = child.id().to_string();
        drop(child.stdin.take());
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || tx.send(child.wait()));
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok(), "sleep outlived its closed stdin");
        let left = Command::new("pgrep").args(["-g", &group]).output().unwrap();
        assert!(left.stdout.is_empty(), "group {group} still runs");
    }

    #[test]
    fn backoff_doubles_to_thirty_seconds() {
        let secs: Vec<u64> = (0..7).map(|a| backoff(a).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 30, 30]);
        assert_eq!(backoff(80).as_secs(), 30);
    }
}
