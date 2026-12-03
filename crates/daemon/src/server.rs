//! IPC server: newline-delimited JSON over a Unix socket, plus pushed events.
//!
//! Request:  {"cmd":"spawn","id":"a1","worktree":"/path","argv":["sh","-c","..."]}
//! Response: {"ok":true,...} or {"ok":false,"error":"..."}
//! Event:    {"event":"agent_done","agent_id":"a1"} (subscribers only)

use std::collections::HashMap;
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

use lekk_core::{Agent, AgentAdapter, AgentStatus, Event, StatusInput, Store};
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
    Spawn {
        id: String,
        worktree: PathBuf,
        #[serde(default)]
        argv: Vec<String>,
        resume: Option<String>,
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
}

struct Running {
    pane: Pane,
    _watcher: Option<RecommendedWatcher>,
}

pub struct Daemon {
    // Lock order: panes, then store.
    panes: Mutex<HashMap<String, Running>>,
    store: Mutex<Store>,
    subs: Mutex<Vec<Conn>>,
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

fn send_line(conn: &Conn, v: &Value) -> io::Result<()> {
    let mut s = conn.lock().unwrap();
    s.write_all(format!("{v}\n").as_bytes())
}

/// Bind the socket with mode 0600 inside a 0700 directory (no window where others can connect).
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, Permissions::from_mode(0o700))?;
    }
    if UnixStream::connect(path).is_ok() {
        return Err(io::Error::new(io::ErrorKind::AddrInUse, "daemon already running"));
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
            } => self.spawn(id, worktree, argv, resume),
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
                let status = Claude.parse_status(StatusInput::Structured(&payload));
                if let Some(status) = status {
                    let store = self.store.lock().unwrap();
                    if let Some(agent) = store.load_agent(&id).map_err(|e| e.to_string())? {
                        store
                            .save_agent(&Agent { status, ..agent })
                            .map_err(|e| e.to_string())?;
                    }
                }
                if status == Some(AgentStatus::Idle) {
                    self.broadcast(&event_json(&Event::PaneIdle { agent_id: id }));
                }
                Ok(json!({"status": status.map(AgentStatus::as_str)}))
            }
            Request::Kill { id } => {
                let mut panes = self.panes.lock().unwrap();
                let r = panes.get_mut(&id).ok_or("agent not running")?;
                r.pane.killer.kill().map_err(|e| e.to_string())?;
                Ok(json!({}))
            }
            Request::Get { id } => {
                let agent = self
                    .store
                    .lock()
                    .unwrap()
                    .load_agent(&id)
                    .map_err(|e| e.to_string())?;
                Ok(json!({"agent": agent.map(|a| json!({
                    "id": a.id,
                    "kind": a.kind,
                    "status": a.status.as_str(),
                    "worktree": a.worktree,
                }))}))
            }
        }
    }

    fn broadcast(&self, v: &Value) {
        // Drop subscribers that are gone or too slow to read.
        self.subs.lock().unwrap().retain(|c| send_line(c, v).is_ok());
    }

    fn spawn(
        self: &Arc<Self>,
        id: String,
        worktree: PathBuf,
        argv: Vec<String>,
        resume: Option<String>,
    ) -> Result<Value, String> {
        let worktree = worktree.canonicalize().map_err(|e| format!("worktree: {e}"))?;
        let (kind, cmd) = match argv.split_first() {
            Some((prog, args)) => {
                let mut c = Command::new(prog);
                c.args(args).current_dir(&worktree);
                ("cmd", c)
            }
            None => match &resume {
                Some(s) => ("claude", Claude.resume(&worktree, s).ok_or("resume unsupported")?),
                None => ("claude", Claude.spawn(&worktree)),
            },
        };

        let mut panes = self.panes.lock().unwrap();
        if panes.contains_key(&id) {
            return Err("agent already running".into());
        }
        let d = self.clone();
        let out_id = id.clone();
        let on_output = move |b: &[u8]| {
            // ponytail: lossy per chunk, so a UTF-8 char split across reads shows as U+FFFD.
            let data = String::from_utf8_lossy(b);
            d.broadcast(&json!({"event": "output", "agent_id": out_id, "data": data}));
        };
        let d = self.clone();
        let exit_id = id.clone();
        let on_exit = move |code: u32| d.exited(exit_id, code);
        let pane = pty::spawn(&cmd, on_output, on_exit).map_err(|e| format!("spawn: {e}"))?;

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
            },
        );
        Ok(json!({}))
    }

    /// Runs on the pane's reader thread. Blocks on `panes` until `spawn` has inserted it.
    fn exited(&self, id: String, code: u32) {
        self.panes.lock().unwrap().remove(&id);
        let status = if code == 0 {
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
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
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
        assert_eq!(fs::metadata(sock.parent().unwrap()).unwrap().mode() & 0o777, 0o700);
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
}
