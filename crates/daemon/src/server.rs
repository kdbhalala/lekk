//! IPC server: newline-delimited JSON over a Unix socket, plus pushed events.
//!
//! Request:  {"cmd":"spawn","id":"a1","worktree":"/path","argv":["sh","-c","..."]}
//! Response: {"ok":true,...} or {"ok":false,"error":"..."}
//! Event:    {"event":"agent_done","agent_id":"a1"} (subscribers only)

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, Permissions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use lekk_core::{git, Agent, AgentAdapter, AgentStatus, Event, StatusInput, Store, Workspace};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::claude::Claude;
use crate::pty::{self, Pane};

const DIFF_DEBOUNCE: Duration = Duration::from_millis(300);

type Conn = Arc<Mutex<UnixStream>>;

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum Request {
    Subscribe,
    /// Empty `argv` runs Claude Code (resumed when `resume` is a session id).
    /// `rows` and `cols` default to 24 and 80.
    Spawn {
        id: String,
        worktree: PathBuf,
        #[serde(default)]
        argv: Vec<String>,
        resume: Option<String>,
        rows: Option<u16>,
        cols: Option<u16>,
    },
    Resize {
        id: String,
        rows: u16,
        cols: u16,
    },
    Prompt {
        id: String,
        text: String,
    },
    /// Claude Code hook payload for agent `id`.
    Hook {
        id: String,
        payload: String,
    },
    Kill {
        id: String,
    },
    Get {
        id: String,
    },
    /// Last output of a running agent, for a client that connects late.
    Scrollback {
        id: String,
    },
    List,
    WorkspaceAdd {
        repo: PathBuf,
        path: PathBuf,
        branch: String,
    },
    WorkspaceList,
}

struct Running {
    pane: Pane,
    _watcher: Option<RecommendedWatcher>,
    /// Set by a successful kill, so the exit reads as done, not failed.
    killed: bool,
    /// Shared with the reader closure, which appends output.
    scrollback: Arc<Mutex<Scrollback>>,
}

/// Bytes kept per agent for late subscribers.
const SCROLLBACK_MAX: usize = 64 * 1024;

#[derive(Default)]
struct Scrollback(VecDeque<u8>);

impl Scrollback {
    fn push(&mut self, chunk: &[u8]) {
        self.0.extend(chunk);
        let excess = self.0.len().saturating_sub(SCROLLBACK_MAX);
        self.0.drain(..excess);
    }
}

pub struct Daemon {
    // Lock order: panes, then store. `hooked` is never held with another lock.
    panes: Mutex<HashMap<String, Running>>,
    store: Mutex<Store>,
    subs: Mutex<Vec<Conn>>,
    /// Agents that sent a hook. Their PTY text is no longer parsed.
    hooked: Mutex<HashSet<String>>,
}

fn event_json(e: &Event) -> Value {
    match e {
        Event::PaneIdle { agent_id } => json!({"event": "pane_idle", "agent_id": agent_id}),
        Event::AgentDone { agent_id } => json!({"event": "agent_done", "agent_id": agent_id}),
        Event::DiffReady { agent_id } => json!({"event": "diff_ready", "agent_id": agent_id}),
        Event::Error { agent_id, message } => {
            json!({"event": "error", "agent_id": agent_id, "message": message})
        }
    }
}

fn agent_json(a: &Agent) -> Value {
    json!({
        "id": a.id,
        "kind": a.kind,
        "status": a.status.as_str(),
        "worktree": a.worktree,
    })
}

/// PTY text parsed per output chunk for an agent with no hook yet. Only the last `PTY_TAIL` bytes count.
const PTY_TAIL: usize = 512;

#[derive(Default)]
struct PtyStatus {
    tail: Vec<u8>,
    last: Option<AgentStatus>,
}

impl PtyStatus {
    /// Returns the status only when it changed since the last chunk.
    fn feed(&mut self, chunk: &[u8]) -> Option<AgentStatus> {
        self.tail.extend_from_slice(chunk);
        let excess = self.tail.len().saturating_sub(PTY_TAIL);
        self.tail.drain(..excess);
        let text = strip_ansi(&String::from_utf8_lossy(&self.tail));
        let status = Claude.parse_status(StatusInput::Pty(&text))?;
        if self.last == Some(status) {
            return None;
        }
        self.last = Some(status);
        Some(status)
    }
}

/// Remove ANSI escapes: `ESC [ ... final byte` (CSI) and two-byte `ESC x` forms.
// ponytail: OSC sequences (ESC ] ... BEL) are not removed; the prompt rule does not need them.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        if chars.next() == Some('[') {
            // Skip parameter bytes until the final byte (0x40..=0x7e).
            for f in chars.by_ref() {
                if ('\x40'..='\x7e').contains(&f) {
                    break;
                }
            }
        }
    }
    out
}

fn send_line(conn: &Conn, v: &Value) -> io::Result<()> {
    let mut s = conn.lock().unwrap();
    s.write_all(format!("{v}\n").as_bytes())
}

/// macOS `sun_path` is 104 bytes including the NUL terminator.
const SOCKET_PATH_MAX: usize = 104;

/// Bind the socket with mode 0600 inside a 0700 directory (no window where others can connect).
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    let len = path.as_os_str().as_encoded_bytes().len();
    if len >= SOCKET_PATH_MAX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "socket path {} is {len} bytes; must be under {SOCKET_PATH_MAX} (macOS sun_path limit)",
                path.display()
            ),
        ));
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, Permissions::from_mode(0o700))?;
    }
    if UnixStream::connect(path).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "daemon already running",
        ));
    }
    let _ = fs::remove_file(path); // stale socket from a crashed daemon
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, Permissions::from_mode(0o600))?;
    Ok(listener)
}

fn peer_uid(s: &UnixStream) -> Option<u32> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: valid fd and out-pointers for the duration of the call.
    let rc = unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) };
    (rc == 0).then_some(uid)
}

impl Daemon {
    pub fn new(store: Store) -> Arc<Self> {
        Arc::new(Daemon {
            panes: Mutex::new(HashMap::new()),
            store: Mutex::new(store),
            subs: Mutex::new(Vec::new()),
            hooked: Mutex::new(HashSet::new()),
        })
    }

    /// Accept loop. One thread per connection; it blocks on reads.
    pub fn serve(self: &Arc<Self>, listener: UnixListener) {
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            if peer_uid(&stream) != Some(me) {
                eprintln!("lekk: rejected connection from another user");
                continue; // dropping closes it
            }
            let d = self.clone();
            thread::spawn(move || {
                if let Err(e) = d.handle(stream) {
                    eprintln!("lekk: connection error: {e}");
                }
            });
        }
    }

    fn handle(self: &Arc<Self>, stream: UnixStream) -> io::Result<()> {
        let reader = BufReader::new(stream.try_clone()?);
        let conn: Conn = Arc::new(Mutex::new(stream));
        for line in reader.lines() {
            let line = line?;
            let resp = match serde_json::from_str::<Request>(&line) {
                Ok(req) => self.dispatch(req, &conn),
                Err(e) => Err(format!("bad request: {e}")),
            };
            let resp = match resp {
                Ok(mut v) => {
                    v["ok"] = true.into();
                    v
                }
                Err(e) => json!({"ok": false, "error": e}),
            };
            send_line(&conn, &resp)?;
        }
        Ok(())
    }

    fn dispatch(self: &Arc<Self>, req: Request, conn: &Conn) -> Result<Value, String> {
        match req {
            Request::Subscribe => {
                conn.lock()
                    .unwrap()
                    .set_write_timeout(Some(Duration::from_secs(1)))
                    .map_err(|e| e.to_string())?;
                self.subs.lock().unwrap().push(conn.clone());
                Ok(json!({}))
            }
            Request::Spawn {
                id,
                worktree,
                argv,
                resume,
                rows,
                cols,
            } => {
                let size = (
                    rows.unwrap_or(pty::DEFAULT_ROWS),
                    cols.unwrap_or(pty::DEFAULT_COLS),
                );
                self.spawn(id, worktree, argv, resume, size)
            }
            Request::Resize { id, rows, cols } => {
                let mut panes = self.panes.lock().unwrap();
                let r = panes.get_mut(&id).ok_or("agent not running")?;
                r.pane.resize(rows, cols).map_err(|e| e.to_string())?;
                Ok(json!({}))
            }
            Request::Prompt { id, text } => {
                let mut panes = self.panes.lock().unwrap();
                let r = panes.get_mut(&id).ok_or("agent not running")?;
                r.pane
                    .writer
                    .write_all(&Claude.send_prompt(&text))
                    .map_err(|e| e.to_string())?;
                Ok(json!({}))
            }
            Request::Hook { id, payload } => {
                self.hooked.lock().unwrap().insert(id.clone());
                let status = Claude.parse_status(StatusInput::Structured(&payload));
                if let Some(status) = status {
                    self.set_status(&id, status)?;
                }
                if status == Some(AgentStatus::Idle) {
                    self.broadcast(&event_json(&Event::PaneIdle { agent_id: id }));
                }
                Ok(json!({"status": status.map(AgentStatus::as_str)}))
            }
            Request::Kill { id } => {
                let mut panes = self.panes.lock().unwrap();
                let r = panes.get_mut(&id).ok_or("agent not running")?;
                // Set under the panes lock: the exit path cannot remove the pane before this.
                let killed = r.pane.killer.kill();
                r.killed = killed.is_ok();
                killed.map_err(|e| e.to_string())?;
                Ok(json!({}))
            }
            Request::Get { id } => {
                let agent = self
                    .store
                    .lock()
                    .unwrap()
                    .load_agent(&id)
                    .map_err(|e| e.to_string())?;
                Ok(json!({"agent": agent.as_ref().map(agent_json)}))
            }
            Request::Scrollback { id } => {
                let panes = self.panes.lock().unwrap();
                let r = panes.get(&id).ok_or("agent not running")?;
                let bytes: Vec<u8> = r.scrollback.lock().unwrap().0.iter().copied().collect();
                Ok(json!({"data": String::from_utf8_lossy(&bytes)}))
            }
            Request::List => {
                let agents = self
                    .store
                    .lock()
                    .unwrap()
                    .list_agents()
                    .map_err(|e| e.to_string())?;
                Ok(json!({"agents": agents.iter().map(agent_json).collect::<Vec<_>>()}))
            }
            Request::WorkspaceAdd { repo, path, branch } => {
                git::create_worktree(&repo, &path, &branch).map_err(|e| e.to_string())?;
                let worktree_path = path.canonicalize().map_err(|e| format!("worktree: {e}"))?;
                let ws = Workspace {
                    repo_path: repo,
                    worktree_path,
                    branch,
                };
                self.store
                    .lock()
                    .unwrap()
                    .save_workspace(&ws)
                    .map_err(|e| e.to_string())?;
                Ok(json!({}))
            }
            Request::WorkspaceList => {
                let workspaces = self
                    .store
                    .lock()
                    .unwrap()
                    .list_workspaces()
                    .map_err(|e| e.to_string())?;
                let list: Vec<Value> = workspaces
                    .iter()
                    .map(|w| {
                        json!({
                            "repo_path": w.repo_path,
                            "worktree_path": w.worktree_path,
                            "branch": w.branch,
                        })
                    })
                    .collect();
                Ok(json!({"workspaces": list}))
            }
        }
    }

    fn broadcast(&self, v: &Value) {
        // Drop subscribers that are gone or too slow to read.
        self.subs
            .lock()
            .unwrap()
            .retain(|c| send_line(c, v).is_ok());
    }

    /// Save `status` for agent `id`. Does nothing when the store has no such agent.
    fn set_status(&self, id: &str, status: AgentStatus) -> Result<(), String> {
        let store = self.store.lock().unwrap();
        if let Some(agent) = store.load_agent(id).map_err(|e| e.to_string())? {
            store
                .save_agent(&Agent { status, ..agent })
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn spawn(
        self: &Arc<Self>,
        id: String,
        worktree: PathBuf,
        argv: Vec<String>,
        resume: Option<String>,
        (rows, cols): (u16, u16),
    ) -> Result<Value, String> {
        let worktree = worktree
            .canonicalize()
            .map_err(|e| format!("worktree: {e}"))?;
        let (kind, cmd) = match argv.split_first() {
            Some((prog, args)) => {
                let mut c = Command::new(prog);
                c.args(args).current_dir(&worktree);
                ("cmd", c)
            }
            None => match &resume {
                Some(s) => (
                    "claude",
                    Claude.resume(&worktree, s).ok_or("resume unsupported")?,
                ),
                None => ("claude", Claude.spawn(&worktree)),
            },
        };

        let mut panes = self.panes.lock().unwrap();
        if panes.contains_key(&id) {
            return Err("agent already running".into());
        }
        let d = self.clone();
        let out_id = id.clone();
        let mut pty_status = PtyStatus::default();
        let scrollback = Arc::new(Mutex::new(Scrollback::default()));
        let out_scrollback = scrollback.clone();
        let on_output = move |b: &[u8]| {
            out_scrollback.lock().unwrap().push(b);
            // ponytail: lossy per chunk, so a UTF-8 char split across reads shows as U+FFFD.
            let data = String::from_utf8_lossy(b);
            d.broadcast(&json!({"event": "output", "agent_id": out_id, "data": data}));
            if d.hooked.lock().unwrap().contains(&out_id) {
                return;
            }
            if let Some(status) = pty_status.feed(b) {
                if let Err(e) = d.set_status(&out_id, status) {
                    d.broadcast(&event_json(&Event::Error {
                        agent_id: out_id.clone(),
                        message: e,
                    }));
                }
                if status == AgentStatus::Idle {
                    d.broadcast(&event_json(&Event::PaneIdle {
                        agent_id: out_id.clone(),
                    }));
                }
            }
        };
        let d = self.clone();
        let exit_id = id.clone();
        let on_exit = move |code: u32| d.exited(exit_id, code);
        let pane =
            pty::spawn(&cmd, rows, cols, on_output, on_exit).map_err(|e| format!("spawn: {e}"))?;

        let watcher = self.watch(id.clone(), &worktree).map_err(|e| {
            let message = format!("watch: {e}");
            self.broadcast(&event_json(&Event::Error {
                agent_id: id.clone(),
                message,
            }));
        });
        let agent = Agent {
            id: id.clone(),
            kind: kind.into(),
            status: AgentStatus::Running,
            worktree,
        };
        self.store
            .lock()
            .unwrap()
            .save_agent(&agent)
            .map_err(|e| e.to_string())?;
        panes.insert(
            id,
            Running {
                pane,
                _watcher: watcher.ok(),
                killed: false,
                scrollback,
            },
        );
        Ok(json!({}))
    }

    /// Runs on the pane's reader thread. Blocks on `panes` until `spawn` has inserted it.
    fn exited(&self, id: String, code: u32) {
        let killed = self
            .panes
            .lock()
            .unwrap()
            .remove(&id)
            .is_some_and(|r| r.killed);
        let status = if code == 0 || killed {
            AgentStatus::Done
        } else {
            AgentStatus::Failed
        };
        let saved = {
            let store = self.store.lock().unwrap();
            store.load_agent(&id).and_then(|a| match a {
                Some(a) => store.save_agent(&Agent { status, ..a }),
                None => Ok(()),
            })
        };
        if let Err(e) = saved {
            self.broadcast(&event_json(&Event::Error {
                agent_id: id.clone(),
                message: e.to_string(),
            }));
        }
        self.broadcast(&event_json(&Event::AgentDone { agent_id: id }));
    }

    /// Watch `dir` (ignoring `.git`) and push one DiffReady per burst of changes.
    fn watch(self: &Arc<Self>, id: String, dir: &Path) -> notify::Result<RecommendedWatcher> {
        let (tx, rx) = mpsc::channel();
        let mut watcher =
            notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                let Ok(ev) = res else { return };
                if ev
                    .paths
                    .iter()
                    .any(|p| !p.components().any(|c| c.as_os_str() == ".git"))
                {
                    let _ = tx.send(());
                }
            })?;
        watcher.watch(dir, RecursiveMode::Recursive)?;
        let d = self.clone();
        // Thread ends when the watcher (and so `tx`) is dropped.
        thread::spawn(move || {
            while rx.recv().is_ok() {
                while rx.recv_timeout(DIFF_DEBOUNCE).is_ok() {}
                d.broadcast(&event_json(&Event::DiffReady {
                    agent_id: id.clone(),
                }));
            }
        });
        Ok(watcher)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn start(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lekk-d-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sock = dir.join("s.sock");
        let listener = bind(&sock).unwrap();
        let d = Daemon::new(Store::open_in_memory().unwrap());
        thread::spawn(move || d.serve(listener));
        sock
    }

    struct Client {
        w: UnixStream,
        r: BufReader<UnixStream>,
    }

    impl Client {
        fn connect(sock: &Path) -> Self {
            let w = UnixStream::connect(sock).unwrap();
            w.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
            let r = BufReader::new(w.try_clone().unwrap());
            Client { w, r }
        }
        fn send(&mut self, v: Value) {
            self.w.write_all(format!("{v}\n").as_bytes()).unwrap();
        }
        fn recv(&mut self) -> Value {
            let mut line = String::new();
            self.r.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        }
    }

    #[test]
    fn socket_is_0600_and_same_uid_is_served() {
        let sock = start("perm");
        assert_eq!(fs::metadata(&sock).unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(sock.parent().unwrap()).unwrap().mode() & 0o777,
            0o700
        );
        let mut c = Client::connect(&sock);
        c.send(json!({"cmd": "get", "id": "nope"}));
        assert_eq!(c.recv(), json!({"ok": true, "agent": null}));
        c.send(json!({"cmd": "bogus"}));
        assert_eq!(c.recv()["ok"], false);
        // A second daemon on the same socket is refused.
        assert_eq!(bind(&sock).unwrap_err().kind(), io::ErrorKind::AddrInUse);
    }

    #[test]
    fn subscriber_gets_output_diff_and_done() {
        let sock = start("events");
        let wt = sock.parent().unwrap().join("wt");
        fs::create_dir_all(&wt).unwrap();
        let mut c = Client::connect(&sock);
        c.send(json!({"cmd": "subscribe"}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({
            "cmd": "spawn", "id": "a1", "worktree": wt,
            "argv": ["sh", "-c", "sleep 1; echo hi; echo x > f.txt; sleep 2"],
        }));
        let (mut output, mut diff) = (String::new(), false);
        loop {
            let v = c.recv();
            match v["event"].as_str() {
                Some("output") => output.push_str(v["data"].as_str().unwrap()),
                Some("diff_ready") => diff = true,
                Some("agent_done") => break,
                _ => assert_eq!(v["ok"], true, "{v}"),
            }
        }
        assert!(output.contains("hi"), "{output:?}");
        assert!(diff, "no diff_ready");
        c.send(json!({"cmd": "get", "id": "a1"}));
        assert_eq!(c.recv()["agent"]["status"], "done");
    }

    /// Run one request through the dispatcher, as the wire JSON would arrive.
    fn call(d: &Arc<Daemon>, v: Value) -> Result<Value, String> {
        let req: Request = serde_json::from_value(v).map_err(|e| e.to_string())?;
        let (conn, _peer) = UnixStream::pair().unwrap();
        d.dispatch(req, &Arc::new(Mutex::new(conn)))
    }

    fn run_git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(ok.success(), "git {args:?}");
    }

    #[test]
    fn killed_agent_is_stored_done_and_pushes_exit() {
        let sock = start("kill");
        let wt = sock.parent().unwrap().join("wt");
        fs::create_dir_all(&wt).unwrap();
        let mut c = Client::connect(&sock);
        c.send(json!({"cmd": "subscribe"}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({
            "cmd": "spawn", "id": "a1", "worktree": wt, "argv": ["sleep", "30"],
        }));
        c.send(json!({"cmd": "kill", "id": "a1"}));
        // Events and replies can interleave, so wait for both the spawn and kill replies and agent_done.
        let (mut replies, mut exited) = (0, false);
        while replies < 2 || !exited {
            let v = c.recv();
            match v["event"].as_str() {
                Some("agent_done") => exited = true,
                Some(_) => {}
                None => {
                    assert_eq!(v["ok"], true, "{v}");
                    replies += 1;
                }
            }
        }
        c.send(json!({"cmd": "get", "id": "a1"}));
        assert_eq!(c.recv()["agent"]["status"], "done");
    }

    #[test]
    fn scrollback_keeps_last_64k() {
        let sock = start("scroll");
        let wt = sock.parent().unwrap().join("wt");
        fs::create_dir_all(&wt).unwrap();
        let mut c = Client::connect(&sock);
        c.send(json!({"cmd": "subscribe"}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({"cmd": "scrollback", "id": "a1"}));
        assert_eq!(c.recv(), json!({"ok": false, "error": "agent not running"}));
        c.send(json!({
            "cmd": "spawn", "id": "a1", "worktree": wt,
            "argv": ["sh", "-c", "head -c 100000 /dev/zero | tr '\\0' a; echo END; sleep 30"],
        }));
        // The spawn reply and output events can arrive in either order. Wait for both,
        // then read the scrollback.
        let (mut seen, mut spawned) = (String::new(), false);
        while !spawned || !seen.contains("END") {
            let v = c.recv();
            if v.get("ok").is_some() {
                assert_eq!(v["ok"], true, "{v}");
                spawned = true;
            } else if v["event"] == "output" {
                seen.push_str(v["data"].as_str().unwrap());
            }
        }
        c.send(json!({"cmd": "scrollback", "id": "a1"}));
        let reply = loop {
            let v = c.recv();
            if v.get("ok").is_some() {
                break v;
            }
        };
        assert_eq!(reply["ok"], true);
        let data = reply["data"].as_str().unwrap();
        assert!(data.len() <= 64 * 1024, "{}", data.len());
        assert!(data.len() > 60 * 1024, "{}", data.len());
        assert!(data.trim_end().ends_with("END"), "{data:?}");
        c.send(json!({"cmd": "kill", "id": "a1"}));
    }

    #[test]
    fn resize_of_missing_agent_is_refused() {
        let d = Daemon::new(Store::open_in_memory().unwrap());
        let err = call(
            &d,
            json!({"cmd": "resize", "id": "nope", "rows": 40, "cols": 120}),
        );
        assert_eq!(err.unwrap_err(), "agent not running");
    }

    #[test]
    fn list_reports_stored_agents() {
        let d = Daemon::new(Store::open_in_memory().unwrap());
        let agent = Agent {
            id: "a1".into(),
            kind: "claude".into(),
            status: AgentStatus::Idle,
            worktree: "/wt/a1".into(),
        };
        d.store.lock().unwrap().save_agent(&agent).unwrap();
        assert_eq!(
            call(&d, json!({"cmd": "list"})).unwrap(),
            json!({"agents": [{"id": "a1", "kind": "claude", "status": "idle", "worktree": "/wt/a1"}]})
        );
    }

    #[test]
    fn workspace_add_creates_worktree_and_saves_it() {
        let dir = std::env::temp_dir().join(format!("lekk-d-wsadd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-q", "-b", "main"]);
        run_git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        );
        let wt = dir.join("wt");
        let d = Daemon::new(Store::open_in_memory().unwrap());

        let req = json!({"cmd": "workspace_add", "repo": repo, "path": wt, "branch": "feat"});
        assert_eq!(call(&d, req).unwrap(), json!({}));
        assert!(wt.join(".git").exists());
        let saved = d.store.lock().unwrap().list_workspaces().unwrap();
        assert_eq!(
            saved,
            vec![Workspace {
                repo_path: repo,
                worktree_path: wt.canonicalize().unwrap(),
                branch: "feat".into(),
            }]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_list_reports_saved_workspaces() {
        let d = Daemon::new(Store::open_in_memory().unwrap());
        let ws = Workspace {
            repo_path: "/repo".into(),
            worktree_path: "/repo-wt".into(),
            branch: "feat".into(),
        };
        d.store.lock().unwrap().save_workspace(&ws).unwrap();
        assert_eq!(
            call(&d, json!({"cmd": "workspace_list"})).unwrap(),
            json!({"workspaces": [{"repo_path": "/repo", "worktree_path": "/repo-wt", "branch": "feat"}]})
        );
    }

    #[test]
    fn spawn_takes_size_and_resize_applies() {
        let sock = start("resize");
        let wt = sock.parent().unwrap().join("wt");
        fs::create_dir_all(&wt).unwrap();
        let mut c = Client::connect(&sock);
        c.send(json!({"cmd": "subscribe"}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({
            "cmd": "spawn", "id": "a1", "worktree": wt, "rows": 30, "cols": 100,
            "argv": ["sh", "-c", "sleep 0.3; stty size"],
        }));
        c.send(json!({"cmd": "resize", "id": "a1", "rows": 40, "cols": 120}));
        let mut seen = String::new();
        loop {
            let v = c.recv();
            match v["event"].as_str() {
                Some("output") => seen.push_str(v["data"].as_str().unwrap()),
                Some("agent_done") => break,
                _ => assert!(v["ok"] == true || v["ok"].is_null(), "{v}"),
            }
        }
        assert!(seen.contains("40 120"), "{seen:?}");
    }

    #[test]
    fn hookless_agent_emits_one_pane_idle() {
        let sock = start("idle");
        let wt = sock.parent().unwrap().join("wt");
        fs::create_dir_all(&wt).unwrap();
        let mut c = Client::connect(&sock);
        c.send(json!({"cmd": "subscribe"}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({
            "cmd": "spawn", "id": "a1", "worktree": wt,
            "argv": ["sh", "-c", "printf '> '; sleep 1; printf '> '; sleep 0.5"],
        }));
        let mut idle = 0;
        loop {
            let v = c.recv();
            match v["event"].as_str() {
                Some("pane_idle") => idle += 1,
                Some("agent_done") => break,
                _ => {}
            }
        }
        assert_eq!(idle, 1);
    }

    #[test]
    fn hook_stops_pty_status() {
        let sock = start("hooked");
        let wt = sock.parent().unwrap().join("wt");
        fs::create_dir_all(&wt).unwrap();
        let mut c = Client::connect(&sock);
        c.send(json!({"cmd": "subscribe"}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({
            "cmd": "spawn", "id": "a1", "worktree": wt,
            "argv": ["sh", "-c", "sleep 0.5; printf '> '; sleep 0.5"],
        }));
        c.send(json!({
            "cmd": "hook", "id": "a1",
            "payload": r#"{"hook_event_name":"PreToolUse"}"#,
        }));
        let mut idle = 0;
        loop {
            let v = c.recv();
            match v["event"].as_str() {
                Some("pane_idle") => idle += 1,
                Some("agent_done") => break,
                _ => {}
            }
        }
        assert_eq!(idle, 0);
    }

    #[test]
    fn strips_ansi_escapes() {
        assert_eq!(strip_ansi("\x1b[31m> \x1b[0mok\x1bM"), "> ok");
    }

    #[test]
    fn too_long_socket_path_is_refused_before_touching_disk() {
        let dir = format!("/lekk-no-such-dir-{}", std::process::id());
        let long = PathBuf::from(format!("{dir}/{}/s.sock", "x".repeat(90)));
        let err = bind(&long).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let msg = err.to_string();
        assert!(msg.contains(&long.display().to_string()), "{msg}");
        assert!(msg.contains("104"), "{msg}");
        assert!(!Path::new(&dir).exists());
    }

    #[test]
    fn short_socket_path_binds() {
        let dir = std::env::temp_dir().join(format!("lekk-d-short-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sock = dir.join("s.sock");
        assert!(sock.as_os_str().len() < 104);
        assert!(bind(&sock).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }
}
