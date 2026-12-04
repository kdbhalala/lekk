//! IPC server: newline-delimited JSON over a Unix socket, plus pushed events.
//!
//! Request:  {"cmd":"spawn","id":"a1","worktree":"/path","argv":["sh","-c","..."]}
//! Response: {"ok":true,...} or {"ok":false,"error":"..."}
//! Event:    {"event":"agent_done","agent_id":"a1"} (subscribers only)

use crate::chat_source::{self, Source};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, Permissions};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use lekk_core::{
    git, Agent, AgentAdapter, AgentStatus, Event, Launch, StatusInput, Store, Workspace,
};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::agy::{self, Agy};
use crate::claude::{self, Claude};
use crate::codex::{self, Codex};
use crate::generic;
use crate::kinds;
use crate::pty::{self, Pane};

const DIFF_DEBOUNCE: Duration = Duration::from_millis(300);
/// A saved pane layout larger than this is refused.
const MAX_LAYOUT: usize = 64 * 1024;

type Conn = Arc<Mutex<UnixStream>>;

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum Request {
    Subscribe,
    SettingsGet,
    RepoCheck { path: PathBuf },
    SettingsSet { patch: Value },
    FilesList { id: String, #[serde(default)] path: String },
    FileRead { id: String, path: String },
    FileWrite { id: String, path: String, text: String },
    Commit { id: String, message: String },
    Push { id: String },
    PrCreate { id: String },
    PrStatus { id: String },
    Diff {
        id: String,
    },
    Stage {
        id: String,
        path: String,
    },
    Unstage {
        id: String,
        path: String,
    },
    Revert {
        id: String,
        path: String,
    },
    SpawnWorktree {
        id: String,
        repo: PathBuf,
        branch: String,
        task: Option<String>,
        kind: Option<String>,
        /// Program and arguments for a custom command. Empty for a kind.
        #[serde(default)]
        argv: Vec<String>,
        rows: Option<u16>,
        cols: Option<u16>,
    },
    /// Agent kinds with `installed` set when the program is on PATH.
    Kinds,
    Chat {
        id: String,
        limit: Option<u32>,
    },
    /// Empty `argv` runs Claude Code (resumed when `resume` is a session id).
    /// `rows` and `cols` default to 24 and 80.
    /// `kind` picks the adapter when `argv` is empty. It defaults to `claude`.
    Spawn(Spawn),
    Resize {
        id: String,
        rows: u16,
        cols: u16,
    },
    Prompt {
        id: String,
        text: String,
    },
    /// Raw bytes to the agent's PTY, with no paste markers and no CR added.
    Input {
        id: String,
        data: String,
    },
    /// Claude Code hook payload for agent `id`.
    Hook {
        id: String,
        payload: String,
    },
    Kill {
        id: String,
    },
    /// Kill a resumable agent but keep its worktree, row and session id.
    Hibernate {
        id: String,
    },
    /// Start a hibernated agent again with `--resume`, in the same worktree.
    Resume {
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
    WorktreeRemove {
        id: String,
        #[serde(default)]
        force: bool,
        #[serde(default)]
        delete_branch: bool,
    },
    CleanupPreview,
    CleanupRun,
    Search { query: String, limit: Option<u32> },
    Wait { id: String, status: Vec<String>, timeout_ms: Option<u64> },
    Ports { id: String },
    Rename { id: String, title: String },
    /// Stop an agent and its shells and forget them. A managed worktree stays on disk.
    Close { id: String },
    LayoutGet { id: String },
    LayoutSet { id: String, layout: String },
    WorkspaceAdd {
        repo: PathBuf,
        path: PathBuf,
        branch: String,
    },
    WorkspaceList,
}

#[derive(Deserialize)]
struct Spawn {
    id: String,
    worktree: Option<PathBuf>,
    parent: Option<String>,
    task: Option<String>,
    #[serde(default)]
    argv: Vec<String>,
    resume: Option<String>,
    kind: Option<String>,
    rows: Option<u16>,
    cols: Option<u16>,
}

struct StatusWaiter {
    id: String,
    statuses: Vec<AgentStatus>,
    result: mpsc::Sender<Option<AgentStatus>>,
}

struct Running {
    pane: Pane,
    agy_log: Option<tempfile::TempDir>,
    _droid_settings: Option<tempfile::NamedTempFile>,
    chat: Option<(PathBuf, RecommendedWatcher)>,
    _watcher: Option<RecommendedWatcher>,
    /// Set by a successful kill, so the exit reads as done, not failed.
    killed: bool,
    /// Set by a successful hibernate, so the exit reads as hibernated.
    hibernating: bool,
    /// Shared with the reader closure, which appends output.
    scrollback: Arc<Mutex<Scrollback>>,
}

/// Bytes kept per agent for late subscribers.
const SCROLLBACK_MAX: usize = 64 * 1024;

/// Recent output bytes, plus the seq of the last chunk pushed. Seq starts at 1 and rises by 1 per chunk.
#[derive(Default)]
struct Scrollback {
    bytes: VecDeque<u8>,
    seq: u64,
    parser: vte::Parser,
    paste: BracketedPaste,
}

#[derive(Default)]
struct BracketedPaste(bool);

/// The pause between a pasted prompt and the Enter that submits it.
const ENTER_AFTER_PASTE: Duration = Duration::from_millis(50);

/// A prompt's bytes as (paste, Enter): the trailing CR goes in a write of its own.
fn split_enter(bytes: &[u8]) -> (&[u8], &[u8]) {
    bytes.split_at(bytes.len() - usize::from(bytes.ends_with(b"\r")))
}

/// PTY bytes for a prompt. Control characters other than newline and tab are dropped first,
/// so a prompt cannot end a paste early or send keys. An agent kind always gets its
/// bracketed-paste send. A plain command or shell (`agent` is `None`) follows the observed
/// paste mode; sent raw, the prompt becomes one line, so it submits once.
fn prompt_bytes(text: &str, agent: Option<&dyn AgentAdapter>, paste_on: bool) -> Vec<u8> {
    let clean: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    match agent {
        Some(agent) => agent.send_prompt(&clean),
        None if paste_on => format!("\x1b[200~{clean}\x1b[201~\r").into_bytes(),
        None => format!("{}\r", clean.replace('\n', " ")).into_bytes(),
    }
}

impl vte::Perform for BracketedPaste {
    fn csi_dispatch(&mut self, params: &vte::Params, intermediates: &[u8], ignore: bool, action: char) {
        if !ignore && intermediates == b"?" && matches!(action, 'h' | 'l')
            && params.iter().any(|param| param == [2004])
        {
            self.0 = action == 'h';
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if !ignore && intermediates.is_empty() && byte == b'c' {
            self.0 = false;
        }
    }
}

impl Scrollback {
    /// Append `chunk` and return its seq.
    fn push(&mut self, chunk: &[u8]) -> u64 {
        self.parser.advance(&mut self.paste, chunk);
        self.bytes.extend(chunk);
        let excess = self.bytes.len().saturating_sub(SCROLLBACK_MAX);
        self.bytes.drain(..excess);
        self.seq += 1;
        self.seq
    }
}

pub struct Daemon {
    // Lock order: panes, then store. `hooked` and `deadlines` are never held with another lock.
    panes: Mutex<HashMap<String, Running>>,
    store: Mutex<Store>,
    config: Mutex<Option<PathBuf>>,
    subs: Mutex<Vec<Conn>>,
    /// Agents that sent a hook. Their PTY text is no longer parsed.
    hooked: Mutex<HashSet<String>>,
    /// Idle agents must stay idle this long before hibernation.
    hibernate_after: Duration,
    /// Hibernation deadline per idle agent. `idle_cv` wakes the timer thread when one is added.
    deadlines: Mutex<HashMap<String, Instant>>,
    idle_cv: Condvar,
    waiters: Mutex<Vec<Arc<StatusWaiter>>>,
    ports: Mutex<HashMap<String, Vec<u16>>>,
    /// Unix seconds of each agent's last output or status change. Lost on daemon restart.
    activity: Mutex<HashMap<String, u64>>,
}

/// The adapter for an agent kind. `None` means the kind cannot be hosted or resumed.
fn adapter(kind: &str) -> Option<&'static dyn AgentAdapter> {
    match kind {
        "claude" => Some(&Claude),
        "codex" => Some(&Codex),
        "agy" => Some(&Agy),
        #[cfg(test)]
        "fake" => Some(&tests::FAKE),
        _ => generic::find(kind).map(|spec| spec as &'static dyn AgentAdapter),
    }
}

fn login_shell() -> Command {
    let shell = std::env::var_os("SHELL").filter(|s| !s.is_empty());
    let mut cmd = Command::new(shell.unwrap_or_else(|| "/bin/zsh".into()));
    cmd.arg("-l");
    cmd
}

/// The `lekk` binary next to this daemon, which Claude hooks call. `None` when it is missing.
fn lekk_binary() -> Option<PathBuf> {
    let path = std::env::current_exe().ok()?.with_file_name("lekk");
    if path.is_file() {
        return Some(path);
    }
    eprintln!("lekk: no hooks, lekk binary not found at {}", path.display());
    None
}

/// The session id to resume `agent` with. Refused when its kind cannot resume or it has no session yet.
fn resume_id(agent: &Agent) -> Result<String, String> {
    adapter(&agent.kind)
        .filter(|a| a.capabilities().resume)
        .ok_or_else(|| format!("agent {} cannot hibernate: kind {} has no resume", agent.id, agent.kind))?;
    agent
        .session_id
        .clone()
        .ok_or_else(|| format!("agent {} has no session id yet", agent.id))
}

fn event_json(e: &Event) -> Value {
    match e {
        Event::PaneIdle { agent_id } => json!({"event": "pane_idle", "agent_id": agent_id}),
        Event::AgentDone { agent_id } => json!({"event": "agent_done", "agent_id": agent_id}),
        Event::DiffReady { agent_id } => json!({"event": "diff_ready", "agent_id": agent_id}),
        Event::Error { agent_id, message } => {
            json!({"event": "error", "agent_id": agent_id, "message": message})
        }
        Event::AgentHibernated { agent_id } => {
            json!({"event": "agent_hibernated", "agent_id": agent_id})
        }
        Event::AgentResumed { agent_id } => json!({"event": "agent_resumed", "agent_id": agent_id}),
    }
}

/// Wire form of an agent. `ws` is the workspace whose worktree the agent runs in.
fn agent_json(a: &Agent, ws: Option<&Workspace>, ports: &[u16], active_at: Option<u64>) -> Value {
    json!({
        "active_at": active_at,
        "id": a.id,
        "kind": a.kind,
        "kind_label": crate::kinds::label(&a.kind),
        "status": a.status.as_str(),
        "worktree": a.worktree,
        "session_id": a.session_id,
        "title": a.title,
        "parent": a.parent.as_deref().unwrap_or(""),
        "ports": ports,
        "branch": ws.map_or("", |w| w.branch.as_str()),
        "repo": ws.map_or_else(String::new, |w| w.repo_path.to_string_lossy().into_owned()),
    })
}

/// PTY text parsed per output chunk: the chunk plus the last `PTY_TAIL` bytes before it.
const PTY_TAIL: usize = 512;

struct PtyStatus {
    adapter: &'static dyn AgentAdapter,
    tail: Vec<u8>,
    last: Option<AgentStatus>,
}

impl PtyStatus {
    fn new(adapter: &'static dyn AgentAdapter) -> Self {
        PtyStatus { adapter, tail: Vec::new(), last: None }
    }

    /// Returns the status only when it changed since the last chunk.
    /// The whole chunk is parsed, after the kept tail, so a marker early in a large redraw still counts.
    fn feed(&mut self, chunk: &[u8]) -> Option<AgentStatus> {
        self.tail.extend_from_slice(chunk);
        let text = strip_ansi(&String::from_utf8_lossy(&self.tail));
        let excess = self.tail.len().saturating_sub(PTY_TAIL);
        self.tail.drain(..excess);
        let status = self.adapter.parse_status(StatusInput::Pty(&text))?;
        if self.last == Some(status) {
            return None;
        }
        self.last = Some(status);
        Some(status)
    }
}

/// Remove ANSI escapes: `ESC [ ... final byte` (CSI) and two-byte `ESC x` forms.
// ponytail: OSC sequences (ESC ] ... BEL) are not removed; the prompt rule does not need them.
/// The open pull request for the worktree's branch, or null when `gh` is missing or finds none.
fn pr_status(worktree: &Path) -> Value {
    if !crate::path_env::on_path("gh", &std::env::var("PATH").unwrap_or_default()) {
        return Value::Null;
    }
    let out = Command::new("gh").args(["pr", "view", "--json", "number,state,url,statusCheckRollup"])
        .env("GH_PROMPT_DISABLED", "1").current_dir(worktree).stdin(std::process::Stdio::null()).output();
    let Some(pr) = out.ok().filter(|o| o.status.success())
        .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok()) else {
        return Value::Null;
    };
    json!({"number": pr["number"], "state": pr["state"], "url": pr["url"], "checks": checks(&pr["statusCheckRollup"])})
}

/// One word for a check rollup: fail beats pending beats pass; "" when there are no checks.
fn checks(rollup: &Value) -> &'static str {
    let mut result = "";
    for c in rollup.as_array().into_iter().flatten() {
        // Check runs report status and conclusion; commit statuses report state.
        let word = c["conclusion"].as_str().filter(|s| !s.is_empty()).or(c["state"].as_str()).unwrap_or("");
        match word {
            "FAILURE" | "ERROR" | "CANCELLED" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE" => return "fail",
            "SUCCESS" | "NEUTRAL" | "SKIPPED" if result.is_empty() => result = "pass",
            "SUCCESS" | "NEUTRAL" | "SKIPPED" => {}
            _ => result = "pending",
        }
    }
    result
}

/// This daemon's resident memory in bytes, read once per `list` reply.
#[cfg(target_os = "macos")]
fn resident_bytes() -> Option<u64> {
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    // SAFETY: the buffer is a zeroed proc_taskinfo of exactly `size` bytes.
    let n = unsafe {
        libc::proc_pidinfo(std::process::id() as libc::c_int, libc::PROC_PIDTASKINFO, 0,
            (&mut info as *mut libc::proc_taskinfo).cast(), size)
    };
    (n == size).then_some(info.pti_resident_size)
}

#[cfg(not(target_os = "macos"))]
fn resident_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * 4096)
}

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
    pub fn new(store: Store, hibernate_after: Duration) -> Arc<Self> {
        Self::with_config(store, hibernate_after, None)
    }

    pub fn with_config(store: Store, hibernate_after: Duration, config: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Daemon {
            panes: Mutex::new(HashMap::new()),
            store: Mutex::new(store),
            config: Mutex::new(config),
            subs: Mutex::new(Vec::new()),
            hooked: Mutex::new(HashSet::new()),
            hibernate_after,
            deadlines: Mutex::new(HashMap::new()),
            idle_cv: Condvar::new(),
            waiters: Mutex::new(Vec::new()),
            ports: Mutex::new(HashMap::new()),
            activity: Mutex::new(HashMap::new()),
        })
    }

    /// Accept loop. One thread per connection; it blocks on reads. One timer thread hibernates idle agents.
    pub fn serve(self: &Arc<Self>, listener: UnixListener) {
        if let Err(e) = self.settle_orphans() {
            eprintln!("lekk: could not settle agents from the last run: {e}");
        }
        let timer = self.clone();
        thread::spawn(move || timer.idle_timer());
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
            Request::Spawn(spawn) => self.spawn(spawn),
            Request::WorktreeRemove { id, force, delete_branch } => {
                let mut panes = self.panes.lock().unwrap();
                self.remove_worktree_agent(&mut panes, &id, force, delete_branch)?;
                Ok(json!({}))
            }
            Request::CleanupPreview | Request::CleanupRun => {
                let mut panes = self.panes.lock().unwrap();
                let candidates = self.cleanup_candidates(&panes)?;
                if matches!(req, Request::CleanupPreview) {
                    return Ok(json!({"agents": candidates.iter().map(|(agent, workspace)| {
                        json!({"id": agent.id, "branch": workspace.branch, "reason": "merged and clean"})
                    }).collect::<Vec<_>>()}));
                }
                let mut removed = Vec::new();
                let mut paths = HashSet::new();
                for (agent, _) in candidates {
                    if paths.insert(agent.worktree.clone()) {
                        self.remove_worktree_agent(&mut panes, &agent.id, false, true)?;
                    } else {
                        self.forget_workspace_agent(&mut panes, &agent)?;
                    }
                    removed.push(agent.id);
                }
                Ok(json!({"removed": removed}))
            }
            Request::Search { query, limit } => {
                let transcripts = self.store.lock().unwrap().transcripts_newest_first()
                    .map_err(|e| e.to_string())?;
                let hits = crate::chat::search(&transcripts, &query, limit.unwrap_or(50))
                    .map_err(|e| e.to_string())?;
                Ok(json!({"hits": hits}))
            }
            Request::Wait { id, status, timeout_ms } => {
                self.wait_status(id, status, Duration::from_millis(timeout_ms.unwrap_or(600_000)))
            }
            Request::Rename { id, title } => {
                let title = lekk_core::model::title_from_prompt(&title).ok_or("title is empty")?;
                if !self.store.lock().unwrap().rename(&id, &title).map_err(|e| e.to_string())? {
                    return Err("unknown agent".into());
                }
                self.push_agent(&id)?;
                Ok(json!({}))
            }
            Request::Close { id } => {
                self.close(&id)?;
                Ok(json!({}))
            }
            Request::LayoutGet { id } => {
                let layout = self.store.lock().unwrap().layout(&id).map_err(|e| e.to_string())?;
                Ok(json!({"layout": layout}))
            }
            Request::LayoutSet { id, layout } => {
                if layout.len() > MAX_LAYOUT {
                    return Err("layout too large".into());
                }
                self.load_agent(&id)?;
                self.store.lock().unwrap().save_layout(&id, &layout).map_err(|e| e.to_string())?;
                Ok(json!({}))
            }
            Request::Ports { id } => {
                self.load_agent(&id)?;
                let ports = self.ports.lock().unwrap().get(&id).cloned().unwrap_or_default();
                let ports: Vec<_> = ports.into_iter().map(|port| {
                    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
                    let listening = TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_ok();
                    json!({"port": port, "listening": listening})
                }).collect();
                Ok(json!({"ports": ports}))
            }
            Request::RepoCheck { path } => {
                let path = git::repository_root(&path).map_err(|e| e.to_string())?;
                Ok(json!({"path":path}))
            }
            Request::SettingsGet => {
                let path = self.config.lock().unwrap();
                Ok(json!({"settings":crate::config::settings(path.as_deref())?}))
            }
            Request::SettingsSet { patch } => {
                let path = self.config.lock().unwrap();
                let settings = crate::config::update(path.as_deref().ok_or("no settings file")?, patch)?;
                self.broadcast(&json!({"event":"settings_changed","settings":settings}));
                Ok(json!({"settings":settings}))
            }
            Request::FilesList { id, path } => {
                let files = git::files(&self.worktree(&id)?, &path).map_err(|e| e.to_string())?;
                let entries: Vec<_> = files.into_iter().map(|(path, directory)|
                    json!({"path":path,"directory":directory})).collect();
                Ok(json!({"entries":entries}))
            }
            Request::FileRead { id, path } => {
                let text = git::read_file(&self.worktree(&id)?, &path).map_err(|e| e.to_string())?;
                Ok(json!({"text":text}))
            }
            Request::FileWrite { id, path, text } => {
                git::write_file(&self.worktree(&id)?, &path, &text).map_err(|e| e.to_string())?;
                self.broadcast(&event_json(&Event::DiffReady { agent_id: id }));
                Ok(json!({}))
            }
            Request::Commit { id, message } => {
                let output = git::commit(&self.worktree(&id)?, &message).map_err(|e| e.to_string())?;
                self.broadcast(&event_json(&Event::DiffReady { agent_id: id }));
                Ok(json!({"output": output.trim()}))
            }
            Request::Push { id } => {
                let output = git::push(&self.worktree(&id)?).map_err(|e| e.to_string())?;
                Ok(json!({"output": if output.trim().is_empty() { "Push complete" } else { output.trim() }}))
            }
            Request::PrCreate { id } => {
                let repo = self.worktree(&id)?;
                if !crate::path_env::on_path("gh", &std::env::var("PATH").unwrap_or_default()) {
                    return Err("Install GitHub CLI (gh) to create a pull request".into());
                }
                let output = Command::new("gh").args(["pr", "create", "--fill"])
                    .env("GH_PROMPT_DISABLED", "1")
                    .current_dir(repo).stdin(std::process::Stdio::null()).output()
                    .map_err(|e| e.to_string())?;
                if !output.status.success() {
                    return Err(String::from_utf8_lossy(&output.stderr).trim().into());
                }
                Ok(json!({"output": String::from_utf8_lossy(&output.stdout).trim()}))
            }
            Request::PrStatus { id } => Ok(json!({"pr": pr_status(&self.worktree(&id)?)})),
            Request::Diff { id } => {
                let worktree = self.worktree(&id)?;
                let files = git::diff(&worktree).map_err(|e| e.to_string())?;
                let files: Vec<_> = files.into_iter().map(|f| json!({
                    "path": f.path,
                    "status": f.status,
                    "staged": f.staged,
                    "additions": f.additions,
                    "deletions": f.deletions,
                    "patch": f.patch,
                })).collect();
                Ok(json!({"files": files, "remote": git::has_remote(&worktree)}))
            }
            Request::Stage { id, path } => self.review_change(&id, &path, "stage"),
            Request::Unstage { id, path } => self.review_change(&id, &path, "unstage"),
            Request::Revert { id, path } => self.review_change(&id, &path, "revert"),
            Request::Kinds => Ok(kinds::reply(&std::env::var("PATH").unwrap_or_default())),
            Request::SpawnWorktree {
                id,
                repo,
                branch,
                task,
                kind,
                argv,
                rows,
                cols,
            } => {
                if self.panes.lock().unwrap().contains_key(&id) {
                    return Err("agent already running".into());
                }
                let kind = kind.unwrap_or_else(|| "claude".into());
                let launch = Launch { worktree: &repo, agent_id: &id, lekk: None };
                let program = match argv.first() {
                    Some(prog) => Command::new(prog),
                    None if kind == "shell" => login_shell(),
                    None => adapter(&kind).ok_or_else(|| format!("unknown agent kind {kind}"))?.spawn(&launch),
                };
                crate::path_env::require(&program.get_program().to_string_lossy())?;
                let ws = git::review_worktree(&repo, &branch).map_err(|e| e.to_string())?;
                self.store
                    .lock()
                    .unwrap()
                    .save_workspace(&ws)
                    .map_err(|e| e.to_string())?;
                self.spawn(Spawn {
                    id,
                    worktree: Some(ws.worktree_path.clone()),
                    argv,
                    resume: None,
                    parent: None,
                    task,
                    kind: Some(kind),
                    rows,
                    cols,
                })
                .map_err(|e| format!("worktree created at {}: {e}", ws.worktree_path.display()))?;
                Ok(json!({"worktree":ws.worktree_path}))
            }
            Request::Resize { id, rows, cols } => {
                let mut panes = self.panes.lock().unwrap();
                let r = panes.get_mut(&id).ok_or("agent not running")?;
                r.pane.resize(rows, cols).map_err(|e| e.to_string())?;
                Ok(json!({}))
            }
            Request::Prompt { id, text } => {
                self.clear_idle_deadline(&id);
                let kind = self.kind_of(&id)?;
                let enter = {
                    let mut panes = self.panes.lock().unwrap();
                    let r = panes.get_mut(&id).ok_or("agent not running")?;
                    let paste_on = r.scrollback.lock().unwrap().paste.0;
                    let bytes = prompt_bytes(&text, adapter(&kind), paste_on);
                    let (body, enter) = split_enter(&bytes);
                    r.pane.writer.write_all(body).map_err(|e| e.to_string())?;
                    enter.to_vec()
                };
                if !enter.is_empty() {
                    // Some TUIs (Copilot) read an Enter that lands in the same read as the paste as a
                    // new line in the box. A short pause puts it in a read of its own.
                    thread::sleep(ENTER_AFTER_PASTE);
                    let mut panes = self.panes.lock().unwrap();
                    let r = panes.get_mut(&id).ok_or("agent not running")?;
                    r.pane.writer.write_all(&enter).map_err(|e| e.to_string())?;
                }
                self.set_status(&id, AgentStatus::Running)?;
                Ok(json!({}))
            }
            Request::Input { id, data } => {
                self.clear_idle_deadline(&id);
                {
                    let mut panes = self.panes.lock().unwrap();
                    let r = panes.get_mut(&id).ok_or("agent not running")?;
                    r.pane
                        .writer
                        .write_all(data.as_bytes())
                        .map_err(|e| e.to_string())?;
                }
                // Typing answers a permission or input request, so the agent runs again.
                self.set_status(&id, AgentStatus::Running)?;
                Ok(json!({}))
            }
            Request::Chat { id, limit } => {
                let agent = self.load_agent(&id)?;
                let source = self.chat_source(&agent)?;
                crate::chat::tail(source.as_ref(), limit.unwrap_or(200))
                    .map_err(|e| e.to_string())
            }
            Request::Hook { id, payload } => {
                let kind = self.kind_of(&id)?;
                let agent_adapter = adapter(&kind).unwrap_or(&Claude);
                self.hooked.lock().unwrap().insert(id.clone());
                let sid = match kind.as_str() {
                    "codex" => codex::session_id(&payload),
                    _ => claude::session_id(&payload),
                };
                if let Some(sid) = &sid {
                    self.store
                        .lock()
                        .unwrap()
                        .set_session_id(&id, sid)
                        .map_err(|e| e.to_string())?;
                }
                if let Ok(hook) = serde_json::from_str::<Value>(&payload) {
                    let transcript = match kind.as_str() {
                        // Codex names no transcript: find it by thread id once.
                        "codex" if self.store.lock().unwrap().transcript_path(&id).ok().flatten().is_none() => sid
                            .as_deref()
                            .and_then(|s| codex::transcript(&codex::home()?, s))
                            .map(|p| p.to_string_lossy().into_owned()),
                        "codex" => None,
                        _ => hook["transcript_path"].as_str().map(str::to_owned).or_else(|| {
                            let Source::Jsonl(path) = chat_source::resolve(&kind, sid.as_deref()?)? else {
                                return None;
                            };
                            Some(path.to_string_lossy().into_owned())
                        }),
                    };
                    if let Some(path) = transcript.as_deref() {
                        let mut panes = self.panes.lock().unwrap();
                        self.store
                            .lock()
                            .unwrap()
                            .set_transcript_path(&id, Some(path))
                            .map_err(|e| e.to_string())?;
                        if let Some(r) = panes.get_mut(&id) {
                            if r.chat.as_ref().is_none_or(|(p, _)| p != Path::new(path)) {
                                r.chat = self.watch_chat(&id, Source::Jsonl(PathBuf::from(path)), false);
                            }
                        }
                    }
                }
                let status = agent_adapter.parse_status(StatusInput::Structured(&payload));
                if let Some(status) = status {
                    self.set_status(&id, status)?;
                }
                match status {
                    Some(AgentStatus::Idle) => self.pane_idle(id),
                    Some(_) => self.clear_idle_deadline(&id),
                    None => {}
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
            Request::Hibernate { id } => {
                self.hibernate(&id)?;
                Ok(json!({}))
            }
            Request::Resume { id } => {
                self.resume(&id)?;
                Ok(json!({}))
            }
            Request::Get { id } => {
                let agent = self
                    .store
                    .lock()
                    .unwrap()
                    .load_agent(&id)
                    .map_err(|e| e.to_string())?;
                let agent = match agent {
                    Some(a) => Some(self.agent_value(&a)?),
                    None => None,
                };
                Ok(json!({"agent": agent}))
            }
            Request::Scrollback { id } => {
                let panes = self.panes.lock().unwrap();
                let r = panes.get(&id).ok_or("agent not running")?;
                let sb = r.scrollback.lock().unwrap();
                let bytes: Vec<u8> = sb.bytes.iter().copied().collect();
                Ok(json!({"data": String::from_utf8_lossy(&bytes), "seq": sb.seq}))
            }
            Request::List => {
                let agents = self
                    .store
                    .lock()
                    .unwrap()
                    .list_agents()
                    .map_err(|e| e.to_string())?;
                let agents = agents
                    .iter()
                    .map(|a| self.agent_value(a))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(json!({"agents": agents, "rss": resident_bytes()}))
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

    /// Kind of stored agent `id`.
    fn kind_of(&self, id: &str) -> Result<String, String> {
        self.store
            .lock()
            .unwrap()
            .load_agent(id)
            .map_err(|e| e.to_string())?
            .map(|a| a.kind)
            .ok_or_else(|| "unknown agent".into())
    }

    fn load_agent(&self, id: &str) -> Result<Agent, String> {
        self.store.lock().unwrap().load_agent(id).map_err(|e| e.to_string())?
            .ok_or_else(|| "unknown agent".into())
    }

    fn worktree(&self, id: &str) -> Result<PathBuf, String> {
        self.store
            .lock()
            .unwrap()
            .load_agent(id)
            .map_err(|e| e.to_string())?
            .map(|a| a.worktree)
            .ok_or_else(|| "unknown agent".into())
    }

    fn wait_status(&self, id: String, statuses: Vec<String>, timeout: Duration) -> Result<Value, String> {
        let statuses = statuses.iter().map(|s| {
            AgentStatus::parse(s).ok_or_else(|| format!("unknown status {s}"))
        }).collect::<Result<Vec<_>, _>>()?;
        if statuses.is_empty() {
            return Err("status must contain at least one value".into());
        }
        let (tx, rx) = mpsc::channel();
        let waiter = {
            // Register under the same lock that protects each status transition.
            let store = self.store.lock().unwrap();
            let current = store.load_agent(&id).map_err(|e| e.to_string())?
                .ok_or("unknown agent")?.status;
            if statuses.contains(&current) {
                return Ok(json!({"status": current.as_str()}));
            }
            let waiter = Arc::new(StatusWaiter { id, statuses, result: tx });
            self.waiters.lock().unwrap().push(waiter.clone());
            waiter
        };
        let result = rx.recv_timeout(timeout);
        self.waiters.lock().unwrap().retain(|w| !Arc::ptr_eq(w, &waiter));
        let status = result.map_err(|_| "timeout")?.ok_or("unknown agent")?;
        Ok(json!({"status": status.as_str()}))
    }

    /// Notify under the store lock, before a later transition can replace this status.
    fn notify_waiters(&self, id: &str, status: Option<AgentStatus>) {
        self.waiters.lock().unwrap().retain(|w| {
            if w.id == id && status.is_none_or(|s| w.statuses.contains(&s)) {
                let _ = w.result.send(status);
                false
            } else {
                true
            }
        });
    }

    fn record_ports(&self, id: &str, discovered: Vec<u16>) {
        let panes = self.panes.lock().unwrap();
        if !panes.contains_key(id) || self.load_agent(id).is_err() {
            return;
        }
        let changed = {
            let mut agents = self.ports.lock().unwrap();
            let ports = agents.entry(id.to_owned()).or_default();
            let before = ports.clone();
            for port in discovered {
                ports.retain(|p| *p != port);
                ports.insert(0, port);
                ports.truncate(5);
            }
            *ports != before
        };
        if changed {
            let _ = self.push_agent(id);
        }
    }

    fn ensure_worktree_stopped(&self, agent: &Agent, panes: &HashMap<String, Running>) -> Result<(), String> {
        let store = self.store.lock().unwrap();
        for id in panes.keys() {
            let Some(other) = store.load_agent(id).map_err(|e| e.to_string())? else { continue };
            if other.worktree == agent.worktree && other.parent.as_deref() != Some(&agent.id) {
                return Err("stop or hibernate the agent first".into());
            }
        }
        Ok(())
    }

    fn managed_workspace(&self, agent: &Agent) -> Result<Workspace, String> {
        if agent.parent.is_some() {
            return Err("a shell does not own its worktree".into());
        }
        let workspace = self.store.lock().unwrap().workspace_for(&agent.worktree)
            .map_err(|e| e.to_string())?.ok_or("agent has no managed worktree")?;
        git::managed_worktree(&workspace.repo_path, &workspace.worktree_path).map_err(|e| e.to_string())
    }

    fn remove_worktree_agent(
        &self, panes: &mut HashMap<String, Running>, id: &str, force: bool, delete_branch: bool,
    ) -> Result<(), String> {
        let agent = self.load_agent(id)?;
        self.ensure_worktree_stopped(&agent, panes)?;
        let workspace = self.managed_workspace(&agent)?;
        if !force && !git::worktree_clean(&workspace.worktree_path).map_err(|e| e.to_string())? {
            return Err("worktree has uncommitted changes".into());
        }
        let check_merge = || {
            if delete_branch && !workspace.branch.is_empty() && !force &&
                !git::branch_merged(&workspace.repo_path, &workspace.branch).map_err(|e| e.to_string())?
            {
                return Err("branch is not fully merged into HEAD".to_owned());
            }
            Ok(())
        };
        check_merge()?;
        git::remove_managed_worktree(&workspace, force).map_err(|e| e.to_string())?;
        self.forget_workspace_agent(panes, &agent)?;
        if delete_branch && !workspace.branch.is_empty() {
            check_merge()?;
            git::delete_branch(&workspace.repo_path, &workspace.branch).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn forget_workspace_agent(&self, panes: &mut HashMap<String, Running>, agent: &Agent) -> Result<(), String> {
        let mut store = self.store.lock().unwrap();
        let mut ids = vec![agent.id.clone()];
        for child in store.list_agents().map_err(|e| e.to_string())? {
            if child.parent.as_deref() == Some(&agent.id) {
                if let Some(running) = panes.get_mut(&child.id) {
                    if let Err(e) = running.pane.killer.kill() {
                        eprintln!("lekk: stop shell {}: {e}", child.id);
                    }
                }
                ids.push(child.id);
            }
        }
        store.remove_workspace_agent(&agent.id, &agent.worktree).map_err(|e| e.to_string())?;
        for id in &ids {
            self.notify_waiters(id, None);
        }
        drop(store);
        for id in ids {
            self.ports.lock().unwrap().remove(&id);
            self.hooked.lock().unwrap().remove(&id);
            self.clear_idle_deadline(&id);
            self.broadcast(&json!({"event": "agent_removed", "agent_id": id}));
        }
        Ok(())
    }

    fn cleanup_candidates(&self, panes: &HashMap<String, Running>) -> Result<Vec<(Agent, Workspace)>, String> {
        let agents = self.store.lock().unwrap().list_agents().map_err(|e| e.to_string())?;
        let mut candidates = Vec::new();
        for agent in agents {
            if !matches!(agent.status, AgentStatus::Done | AgentStatus::Failed | AgentStatus::Hibernated)
                || self.ensure_worktree_stopped(&agent, panes).is_err()
            {
                continue;
            }
            let Ok(workspace) = self.managed_workspace(&agent) else { continue };
            if git::branch_merged(&workspace.repo_path, &workspace.branch).unwrap_or(false)
                && git::worktree_clean(&workspace.worktree_path).unwrap_or(false)
            {
                candidates.push((agent, workspace));
            }
        }
        Ok(candidates)
    }

    fn review_change(&self, id: &str, path: &str, action: &str) -> Result<Value, String> {
        // Keep spawn and resume excluded until the destructive operation completes.
        let guard = (action == "revert").then(|| self.panes.lock().unwrap());
        let worktree = self.worktree(id)?;
        if let Some(panes) = &guard {
            // Legacy agents can share the same worktree.
            for active in panes.keys() {
                if self.worktree(active)? == worktree {
                    return Err("stop or hibernate the agent first".into());
                }
            }
        }
        git::change_file(&worktree, path, action).map_err(|e| e.to_string())?;
        drop(guard);
        self.broadcast(&event_json(&Event::DiffReady {
            agent_id: id.into(),
        }));
        Ok(json!({}))
    }

    fn broadcast(&self, v: &Value) {
        // Drop subscribers that are gone or too slow to read.
        self.subs
            .lock()
            .unwrap()
            .retain(|c| send_line(c, v).is_ok());
    }

    /// Agent `id` is idle: push `pane_idle` and start its hibernation timer.
    fn pane_idle(&self, id: String) {
        self.deadlines
            .lock()
            .unwrap()
            .insert(id.clone(), Instant::now() + self.hibernate_after);
        self.idle_cv.notify_one();
        self.broadcast(&event_json(&Event::PaneIdle { agent_id: id }));
    }

    /// Apply a status read from PTY text. Running stops the idle timer; plain output does not.
    fn pty_status_changed(self: &Arc<Self>, id: &str, status: AgentStatus) {
        if status == AgentStatus::Running {
            self.clear_idle_deadline(id);
        }
        let result = (|| {
            if status == AgentStatus::Idle {
                let mut panes = self.panes.lock().unwrap();
                if let Some(r) = panes.get_mut(id) {
                    self.record_agy_session(id, r)?;
                    if r.chat.is_none() {
                        r.chat = self.chat_source(&self.load_agent(id)?)?
                            .and_then(|source| self.watch_chat(id, source, false));
                    }
                }
            }
            self.set_status(id, status)
        })();
        if let Err(message) = result {
            self.broadcast(&event_json(&Event::Error {
                agent_id: id.into(),
                message,
            }));
        }
        if status == AgentStatus::Idle {
            self.pane_idle(id.into());
        }
    }

    /// Called with the panes lock so a session is recorded only for its own launch.
    fn record_agy_session(&self, id: &str, running: &mut Running) -> Result<(), String> {
        let Some(sid) = running
            .agy_log
            .as_ref()
            .and_then(|dir| agy::session_id(&dir.path().join("agy.log")))
        else {
            return Ok(());
        };
        self.store
            .lock()
            .unwrap()
            .set_session_id(id, &sid)
            .map_err(|e| e.to_string())?;
        running.agy_log = None;
        self.push_agent(id)
    }

    /// Agent `id` is active again: stop its hibernation timer.
    fn clear_idle_deadline(&self, id: &str) {
        self.deadlines.lock().unwrap().remove(id);
    }

    /// Hibernate agents whose deadline passed. Sleeps until the earliest deadline or a new one.
    fn idle_timer(self: &Arc<Self>) {
        let mut deadlines = self.deadlines.lock().unwrap();
        loop {
            let now = Instant::now();
            let due: Vec<String> = deadlines
                .iter()
                .filter(|(_, t)| **t <= now)
                .map(|(id, _)| id.clone())
                .collect();
            if due.is_empty() {
                deadlines = match deadlines.values().min().copied() {
                    Some(t) => self.idle_cv.wait_timeout(deadlines, t - now).unwrap().0,
                    None => self.idle_cv.wait(deadlines).unwrap(),
                };
                continue;
            }
            for id in &due {
                deadlines.remove(id);
            }
            drop(deadlines);
            for id in due {
                // Refused agents (no resume, no session id) stay as they are.
                let _ = self.hibernate(&id);
            }
            deadlines = self.deadlines.lock().unwrap();
        }
    }

    /// Kill agent `id` and keep its row. The exit path stores `hibernated` and pushes the event.
    fn hibernate(&self, id: &str) -> Result<(), String> {
        let mut panes = self.panes.lock().unwrap();
        if let Some(r) = panes.get_mut(id) {
            self.record_agy_session(id, r)?;
        }
        let agent = self
            .store
            .lock()
            .unwrap()
            .load_agent(id)
            .map_err(|e| e.to_string())?
            .ok_or("unknown agent")?;
        resume_id(&agent)?;
        let r = panes.get_mut(id).ok_or("agent not running")?;
        // Set under the panes lock: the exit path cannot remove the pane before this.
        let killed = r.pane.killer.kill();
        r.hibernating = killed.is_ok();
        killed.map_err(|e| e.to_string())
    }

    /// Start hibernated agent `id` again with `--resume` in its worktree.
    /// A new daemon has no processes, so stored live agents are orphans from the last run.
    /// Each becomes hibernated when its session can resume, else done.
    fn settle_orphans(&self) -> Result<(), String> {
        let store = self.store.lock().unwrap();
        for agent in store.list_agents().map_err(|e| e.to_string())? {
            if matches!(agent.status, AgentStatus::Running | AgentStatus::Idle | AgentStatus::Waiting) {
                let status = if resume_id(&agent).is_ok() { AgentStatus::Hibernated } else { AgentStatus::Done };
                store.save_agent(&Agent { status, ..agent }).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    fn resume(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let agent = self
            .store
            .lock()
            .unwrap()
            .load_agent(id)
            .map_err(|e| e.to_string())?
            .ok_or("unknown agent")?;
        if !matches!(agent.status, AgentStatus::Hibernated | AgentStatus::Done) {
            return Err(format!("agent {id} is still running"));
        }
        let session = resume_id(&agent)?;
        self.spawn(Spawn {
            id: id.into(),
            worktree: Some(agent.worktree),
            argv: Vec::new(),
            resume: Some(session),
            parent: None,
            task: None,
            kind: Some(agent.kind),
            rows: None,
            cols: None,
        })?;
        self.broadcast(&event_json(&Event::AgentResumed { agent_id: id.into() }));
        Ok(())
    }

    /// Save `status` for agent `id` and push `agent_status` when it changed. Does nothing when the store has no such agent.
    fn set_status(&self, id: &str, status: AgentStatus) -> Result<(), String> {
        let changed = {
            let store = self.store.lock().unwrap();
            match store.load_agent(id).map_err(|e| e.to_string())? {
                Some(agent) if agent.status != status => {
                    store
                        .save_agent(&Agent { status, ..agent })
                        .map_err(|e| e.to_string())?;
                    self.notify_waiters(id, Some(status));
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.touch(id);
            self.push_agent(id)?;
        }
        Ok(())
    }

    /// Record activity on agent `id` now.
    fn touch(&self, id: &str) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.activity.lock().unwrap().insert(id.to_owned(), now);
    }

    /// Stop agent `id` and its shells, then forget them. The worktree and workspace stay.
    fn close(&self, id: &str) -> Result<(), String> {
        let mut panes = self.panes.lock().unwrap();
        let mut store = self.store.lock().unwrap();
        let agent = store.load_agent(id).map_err(|e| e.to_string())?.ok_or("unknown agent")?;
        let mut ids = vec![agent.id.clone()];
        ids.extend(store.list_agents().map_err(|e| e.to_string())?.into_iter()
            .filter(|c| c.parent.as_deref() == Some(id)).map(|c| c.id));
        for id in &ids {
            if let Some(r) = panes.get_mut(id) {
                r.killed = r.pane.killer.kill().is_ok();
            }
        }
        store.remove_agent(id).map_err(|e| e.to_string())?;
        drop(store);
        drop(panes);
        for id in ids {
            self.notify_waiters(&id, None);
            self.ports.lock().unwrap().remove(&id);
            self.activity.lock().unwrap().remove(&id);
            self.hooked.lock().unwrap().remove(&id);
            self.clear_idle_deadline(&id);
            self.broadcast(&json!({"event": "agent_removed", "agent_id": id}));
        }
        Ok(())
    }

    /// Wire form of `a`, with its workspace's branch and repo.
    fn agent_value(&self, a: &Agent) -> Result<Value, String> {
        let ws = self
            .store
            .lock()
            .unwrap()
            .workspace_for(&a.worktree)
            .map_err(|e| e.to_string())?;
        let active_at = self.activity.lock().unwrap().get(&a.id).copied();
        let ports = self.ports.lock().unwrap();
        Ok(agent_json(a, ws.as_ref(), ports.get(&a.id).map_or(&[], Vec::as_slice), active_at))
    }

    /// Push `agent_status` with the stored agent `id`. Does nothing when the store has no such agent.
    fn chat_source(&self, agent: &Agent) -> Result<Option<Source>, String> {
        let source = agent.session_id.as_deref()
            .and_then(|session| chat_source::resolve(&agent.kind, session));
        if source.is_some() {
            return Ok(source);
        }
        let path = self.store.lock().unwrap().transcript_path(&agent.id)
            .map_err(|e| e.to_string())?;
        Ok(path.map(|p| Source::Jsonl(p.into())))
    }

    fn push_agent(&self, id: &str) -> Result<(), String> {
        let agent = self
            .store
            .lock()
            .unwrap()
            .load_agent(id)
            .map_err(|e| e.to_string())?;
        if let Some(agent) = agent {
            let value = self.agent_value(&agent)?;
            self.broadcast(&json!({"event": "agent_status", "agent_id": id, "agent": value}));
        }
        Ok(())
    }

    fn spawn(self: &Arc<Self>, request: Spawn) -> Result<Value, String> {
        let Spawn { id, worktree, parent, task, argv, resume, kind, rows, cols } = request;
        let kind = kind.as_deref().unwrap_or("claude");
        let shell = kind == "shell";
        if (parent.is_some() && !shell) || (shell && (!argv.is_empty() || resume.is_some())) {
            return Err("parent is only for a shell, and a shell only runs the login shell".into());
        }
        let mut panes = self.panes.lock().unwrap();
        if panes.contains_key(&id) {
            return Err("agent already running".into());
        }
        let worktree = if let Some(parent) = &parent {
            let agent = self.load_agent(parent)?;
            if agent.kind == "shell" || parent == &id {
                return Err("invalid shell parent".into());
            }
            agent.worktree
        } else {
            worktree.ok_or("missing worktree")?
        };
        let worktree = worktree.canonicalize().map_err(|e| format!("worktree: {e}"))?;
        let (kind, mut cmd) = match argv.split_first() {
            Some((prog, args)) => {
                let mut cmd = Command::new(prog);
                cmd.args(args).current_dir(&worktree);
                ("cmd", cmd)
            }
            None if shell => {
                let mut cmd = login_shell();
                cmd.current_dir(&worktree);
                ("shell", cmd)
            }
            None => {
                let adapter = adapter(kind).ok_or_else(|| format!("unknown agent kind {kind}"))?;
                let lekk = lekk_binary();
                let launch = Launch { worktree: &worktree, agent_id: &id, lekk: lekk.as_deref() };
                let cmd = match &resume {
                    Some(s) => adapter.resume(&launch, s).ok_or("resume unsupported")?,
                    None => adapter.spawn(&launch),
                };
                (kind, cmd)
            }
        };
        crate::path_env::require(&cmd.get_program().to_string_lossy())?;
        let session = if resume.is_some() {
            resume.clone()
        } else {
            chat_source::seed(kind, &mut cmd).map_err(|e| format!("chat session: {e}"))?
        };
        let rows = rows.unwrap_or(pty::DEFAULT_ROWS);
        let cols = cols.unwrap_or(pty::DEFAULT_COLS);
        let agy_log = if kind == "agy" && resume.is_none() {
            let dir = tempfile::Builder::new()
                .prefix("lekk-agy-")
                .tempdir()
                .map_err(|e| format!("create Antigravity log directory: {e}"))?;
            cmd.arg("--log-file").arg(dir.path().join("agy.log"));
            Some(dir)
        } else {
            None
        };
        if kind == "kimi" {
            cmd.env("LEKK_AGENT_ID", &id);
            if let Some(lekk) = lekk_binary() {
                cmd.env("LEKK_BIN", lekk);
            }
        }
        let droid_settings = if kind == "droid" {
            lekk_binary().map(|lekk| {
                let mut file = tempfile::Builder::new().suffix(".json").tempfile()?;
                let command = format!("{} hook \"$LEKK_AGENT_ID\"", claude::shell_quote(&lekk.to_string_lossy()));
                serde_json::to_writer(file.as_file_mut(), &json!({
                    "hooks":{"SessionStart":[{"hooks":[{"type":"command","command":command}]}]},
                }))?;
                cmd.arg("--settings").arg(file.path()).env("LEKK_AGENT_ID", &id);
                Ok::<_, io::Error>(file)
            }).transpose().map_err(|e| format!("Droid hook settings: {e}"))?
        } else {
            None
        };
        let d = self.clone();
        let out_id = id.clone();
        let status_adapter = adapter(kind).unwrap_or(&Claude);
        let hooks_cover_status = status_adapter.capabilities().hooks_cover_status;
        let mut pty_status = PtyStatus::new(status_adapter);
        let mut port_scanner = crate::ports::Scanner::default();
        let scrollback = Arc::new(Mutex::new(Scrollback::default()));
        let out_scrollback = scrollback.clone();
        let mut pending = Vec::new();
        let on_output = move |b: &[u8]| {
            let seq = out_scrollback.lock().unwrap().push(b);
            d.touch(&out_id);
            // A character split across two reads waits for its last bytes instead of showing U+FFFD.
            // ponytail: a client that attaches between those two reads sees one U+FFFD.
            pending.extend_from_slice(b);
            let keep = crate::pty::utf8_tail(&pending);
            let tail = pending.split_off(pending.len() - keep);
            let data = String::from_utf8_lossy(&pending).into_owned();
            pending = tail;
            d.broadcast(&json!({"event": "output", "agent_id": out_id, "data": data, "seq": seq}));
            let ports = port_scanner.feed(b);
            if !ports.is_empty() {
                d.record_ports(&out_id, ports);
            }
            if shell || (hooks_cover_status && d.hooked.lock().unwrap().contains(&out_id)) {
                return;
            }
            if let Some(status) = pty_status.feed(b) {
                d.pty_status_changed(&out_id, status);
            }
        };
        let d = self.clone();
        let exit_id = id.clone();
        let exit_scrollback = scrollback.clone();
        let on_exit = move |code: u32| {
            let tail = {
                let sb = exit_scrollback.lock().unwrap();
                let start = sb.bytes.len().saturating_sub(crate::ports::TAIL);
                sb.bytes.range(start..).copied().collect::<Vec<_>>()
            };
            let ports = crate::ports::Scanner::finish(&tail);
            if !ports.is_empty() {
                d.record_ports(&exit_id, ports);
            }
            d.exited(exit_id, code);
        };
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
            parent,
            session_id: session,
            // Kept from the stored row when the agent resumes; a fresh agent starts untitled.
            title: String::new(),
        };
        {
            let store = self.store.lock().unwrap();
            store.save_agent(&agent).map_err(|e| e.to_string())?;
            if resume.is_none() {
                if let Some(title) = task.as_deref().and_then(lekk_core::model::title_from_prompt) {
                    store.set_title(&id, &title).map_err(|e| e.to_string())?;
                }
            }
            self.notify_waiters(&id, Some(AgentStatus::Running));
        }
        self.ports.lock().unwrap().remove(&id);
        self.push_agent(&id)?;
        if resume.is_none() {
            self.store
                .lock()
                .unwrap()
                .set_transcript_path(&id, None)
                .map_err(|e| e.to_string())?;
        }
        let chat = self.chat_source(&agent)?
            .and_then(|source| self.watch_chat(&id, source, resume.is_some()));
        panes.insert(
            id,
            Running {
                pane,
                agy_log,
                _droid_settings: droid_settings,
                chat,
                _watcher: watcher.ok(),
                killed: false,
                hibernating: false,
                scrollback,
            },
        );
        Ok(json!({}))
    }

    /// Runs on the pane's reader thread. Blocks on `panes` until `spawn` has inserted it.
    fn exited(&self, id: String, code: u32) {
        let mut panes = self.panes.lock().unwrap();
        let (killed, hibernating) = panes.remove(&id)
            .map_or((false, false), |r| (r.killed, r.hibernating));
        let status = if hibernating {
            AgentStatus::Hibernated
        } else if code == 0 || killed {
            AgentStatus::Done
        } else {
            AgentStatus::Failed
        };
        let saved = {
            let store = self.store.lock().unwrap();
            match store.load_agent(&id) {
                Ok(Some(a)) => store.save_agent(&Agent { status, ..a }).map(|()| {
                    self.notify_waiters(&id, Some(status));
                }),
                Ok(None) => return,
                Err(e) => Err(e),
            }
        };
        match saved {
            Err(e) => self.broadcast(&event_json(&Event::Error {
                agent_id: id.clone(),
                message: e.to_string(),
            })),
            Ok(()) => {
                if let Err(message) = self.push_agent(&id) {
                    self.broadcast(&event_json(&Event::Error {
                        agent_id: id.clone(),
                        message,
                    }));
                }
            }
        }
        self.clear_idle_deadline(&id);
        let event = if hibernating {
            Event::AgentHibernated { agent_id: id }
        } else {
            Event::AgentDone { agent_id: id }
        };
        self.broadcast(&event_json(&event));
    }

    fn watch_chat(
        self: &Arc<Self>,
        id: &str,
        source: Source,
        resume: bool,
    ) -> Option<(PathBuf, RecommendedWatcher)> {
        let d = Arc::downgrade(self);
        let id = id.to_owned();
        let path = source.path().to_owned();
        #[cfg(target_os = "macos")]
        let is_sqlite = matches!(source, Source::OpenCode(..));
        let mut cursor = crate::chat::Cursor::default();
        if let Source::Jsonl(file) = &source {
            if resume {
                if let Err(e) = cursor.read(file, |_| {}) {
                    eprintln!("lekk: read {}: {e}", file.display());
                }
            }
        }
        let snapshot = Mutex::new(Value::Null);
        let cursor = Mutex::new(cursor);
        let read = Arc::new(move || {
            let Some(d) = d.upgrade() else { return };
            let Source::Jsonl(file) = &source else {
                let mut previous = snapshot.lock().unwrap();
                if let Ok(reply) = crate::chat::tail(Some(&source), 200) {
                    if *previous != reply {
                        d.broadcast(&json!({
                            "event":"chat", "agent_id":id, "messages":reply["messages"],
                            "snapshot":true, "seq":reply["seq"],
                        }));
                        *previous = reply;
                    }
                }
                return;
            };
            let mut cursor = cursor.lock().unwrap();
            let mut messages = Vec::new();
            let result = cursor.read(file, |m| {
                messages.push(m);
                if messages.len() == 64 {
                    d.broadcast(&json!({"event":"chat","agent_id":id,"messages":messages}));
                    messages.clear();
                }
            });
            if !messages.is_empty() {
                d.broadcast(&json!({"event":"chat","agent_id":id,"messages":messages}));
            }
            if let Err(e) = result {
                d.broadcast(&json!({"event":"error","agent_id":id,"message":e.to_string()}));
            }
        });
        let changed = read.clone();
        let watched = path.clone();
        #[cfg(target_os = "macos")]
        let mut wal_watch = if is_sqlite {
            let read = changed.clone();
            crate::chat_wal::watch(&watched, move || read()).ok()
        } else {
            None
        };
        let result = (|| {
            let mut watcher =
                notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                    if event.is_ok_and(|e| !e.kind.is_access() && e.paths.iter().any(|p| {
                        p == &watched || p.starts_with(&watched) || watched.starts_with(p)
                            || (watched.extension().is_some_and(|ext| ext == "db")
                                && p.parent() == watched.parent()
                                && p.file_name().is_some_and(|name| name == "opencode.db-wal"))
                    })) {
                        #[cfg(target_os = "macos")]
                        if is_sqlite && wal_watch.is_none() {
                            let read = changed.clone();
                            wal_watch = crate::chat_wal::watch(&watched, move || read()).ok();
                        }
                        changed();
                    }
                })?;
            // SessionStart can precede creation of the project directory.
            let parent = path.parent().unwrap_or(&path);
            let dir = parent.ancestors().find(|dir| dir.is_dir()).unwrap_or(parent);
            let mode = if dir == parent && path.extension().is_some() {
                RecursiveMode::NonRecursive
            } else {
                RecursiveMode::Recursive
            };
            watcher.watch(dir, mode)?;
            Ok::<_, notify::Error>(watcher)
        })();
        match result {
            Ok(w) => {
                read();
                Some((path, w))
            }
            Err(e) => {
                eprintln!("lekk: watch {}: {e}", path.display());
                None
            }
        }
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
    use lekk_core::Capabilities;
    use std::os::unix::fs::MetadataExt;

    const IDLE: Duration = Duration::from_secs(1800);

    fn start(name: &str) -> PathBuf {
        start_with(name, IDLE)
    }

    fn start_with(name: &str, hibernate_after: Duration) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lekk-d-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sock = dir.join("s.sock");
        let listener = bind(&sock).unwrap();
        let d = Daemon::new(Store::open_in_memory().unwrap(), hibernate_after);
        thread::spawn(move || d.serve(listener));
        sock
    }

    /// Stands in for an adapter that can resume. Its agent prints the resume argv, then waits.
    pub(super) struct Fake;
    pub(super) static FAKE: Fake = Fake;

    impl AgentAdapter for Fake {
        fn capabilities(&self) -> Capabilities {
            Capabilities { resume: true, hooks_cover_status: true }
        }
        fn spawn(&self, launch: &Launch<'_>) -> Command {
            let mut c = Command::new("sh");
            // Prints on a loop, like a Claude redraw while idle.
            c.args(["-c", "while :; do echo tick; sleep 0.05; done"]).current_dir(launch.worktree);
            c
        }
        fn resume(&self, launch: &Launch<'_>, session_id: &str) -> Option<Command> {
            let mut c = Command::new("sh");
            c.args(["-c", "echo \"resume $(pwd) --resume $1\"; sleep 30", "sh", session_id])
                .current_dir(launch.worktree);
            Some(c)
        }
        fn send_prompt(&self, prompt: &str) -> Vec<u8> {
            prompt.as_bytes().to_vec()
        }
        /// Reads Claude hook payloads, so tests can drive status with them.
        fn parse_status(&self, input: StatusInput<'_>) -> Option<AgentStatus> {
            Claude.parse_status(input)
        }
    }

    /// Read messages until one satisfies `done`. Returns every message read, that one included.
    fn drain_until(c: &mut Client, done: impl Fn(&Value) -> bool) -> Vec<Value> {
        let mut seen = Vec::new();
        // Output can keep arriving, so the per-read timeout alone never fires.
        let end = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            assert!(std::time::Instant::now() < end, "no matching message: {seen:?}");
            let v = c.recv();
            let stop = done(&v);
            seen.push(v);
            if stop {
                return seen;
            }
        }
    }

    fn output_of(msgs: &[Value]) -> String {
        msgs.iter()
            .filter(|v| v["event"] == "output")
            .map(|v| v["data"].as_str().unwrap())
            .collect()
    }

    fn all_replies_ok(msgs: &[Value]) -> bool {
        msgs.iter().all(|v| v.get("ok").is_none_or(|ok| *ok == true))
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
    fn opencode_wal_write_pushes_a_chat_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("opencode.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE session_message(id TEXT, session_id TEXT, type TEXT, seq INT, data TEXT);",
        ).unwrap();
        let daemon = Daemon::new(Store::open_in_memory().unwrap(), Duration::from_secs(3600));
        let (writer, reader) = UnixStream::pair().unwrap();
        daemon.subs.lock().unwrap().push(Arc::new(Mutex::new(writer)));
        reader.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut reader = BufReader::new(reader);
        let _watcher = daemon.watch_chat("a", Source::OpenCode(path, "session".into()), false).unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        db.execute("INSERT INTO session_message VALUES ('m', 'session', 'user', 1, ?1)", [r#"{"text":"hello"}"#])
            .unwrap();
        line.clear();
        reader.read_line(&mut line).unwrap();
        let event: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(event["event"], "chat");
        assert_eq!(event["messages"][0]["text"], "hello");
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
                Some("agent_status") => {}
                _ => assert_eq!(v["ok"], true, "{v}"),
            }
        }
        assert!(output.contains("hi"), "{output:?}");
        assert!(diff, "no diff_ready");
        c.send(json!({"cmd": "get", "id": "a1"}));
        assert_eq!(c.recv()["agent"]["status"], "done");
    }

    #[test]
    fn hibernate_then_resume_keeps_worktree_and_session() {
        let sock = start("hibernate");
        let wt = sock.parent().unwrap().join("wt");
        fs::create_dir_all(&wt).unwrap();
        let wt = wt.canonicalize().unwrap();
        let mut c = Client::connect(&sock);
        c.send(json!({"cmd": "subscribe"}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({"cmd": "spawn", "id": "a1", "worktree": wt, "kind": "fake"}));
        let payload = r#"{"hook_event_name":"PreToolUse","session_id":"sess-1"}"#;
        c.send(json!({"cmd": "hook", "id": "a1", "payload": payload}));
        c.send(json!({"cmd": "hibernate", "id": "a1"}));
        let msgs = drain_until(&mut c, |v| v["event"] == "agent_hibernated");
        assert!(all_replies_ok(&msgs), "{msgs:?}");

        c.send(json!({"cmd": "get", "id": "a1"}));
        let msgs = drain_until(&mut c, |v| v.get("agent").is_some());
        let agent = &msgs.last().unwrap()["agent"];
        assert_eq!(agent["status"], "hibernated");
        assert_eq!(agent["session_id"], "sess-1");
        assert_eq!(agent["worktree"], json!(wt));

        c.send(json!({"cmd": "resume", "id": "a1"}));
        let mut seen = Vec::new();
        while !(seen.iter().any(|v: &Value| v["event"] == "agent_resumed")
            && seen.iter().any(|v: &Value| v.get("ok").is_some())
            && output_of(&seen).contains("--resume"))
        {
            seen.push(c.recv());
        }
        assert!(all_replies_ok(&seen), "{seen:?}");
        let expected = format!("resume {} --resume sess-1", wt.display());
        assert!(output_of(&seen).contains(&expected), "{seen:?}");

        c.send(json!({"cmd": "get", "id": "a1"}));
        let msgs = drain_until(&mut c, |v| v.get("agent").is_some());
        let agent = &msgs.last().unwrap()["agent"];
        assert_eq!(agent["status"], "running");
        assert_eq!(agent["session_id"], "sess-1");
        assert_eq!(agent["worktree"], json!(wt));

        c.send(json!({"cmd": "kill", "id": "a1"}));
        drain_until(&mut c, |v| v["event"] == "agent_done");
    }

    #[test]
    fn input_writes_raw_bytes_and_counts_as_activity() {
        let sock = start("input");
        let wt = sock.parent().unwrap().join("wt");
        fs::create_dir_all(&wt).unwrap();
        let mut c = Client::connect(&sock);
        c.send(json!({"cmd": "subscribe"}));
        assert_eq!(c.recv()["ok"], true);
        // Raw mode first, then "ready", so input sent after "ready" reaches dd unchanged.
        // od prints the four bytes as hex once dd has read them.
        c.send(json!({
            "cmd": "spawn", "id": "a1", "worktree": wt,
            "argv": ["sh", "-c", "stty raw -echo; echo ready; dd bs=1 count=4 2>/dev/null | od -An -tx1; sleep 30"],
        }));
        drain_until(&mut c, |v| v["event"] == "output" && v["data"].as_str().unwrap().contains("ready"));
        c.send(json!({"cmd": "input", "id": "a1", "data": "\x1b[B\r"}));
        // od pads its columns, so compare the bytes with runs of spaces collapsed.
        let hex = |msgs: &[Value]| output_of(msgs).split_whitespace().collect::<Vec<_>>().join(" ");
        let msgs = drain_until(&mut c, |v| v["event"] == "output" && hex(std::slice::from_ref(v)).contains("42 0d"));
        assert!(hex(&msgs).contains("1b 5b 42 0d"), "{msgs:?}");
        c.send(json!({"cmd": "kill", "id": "a1"}));
    }

    #[test]
    fn input_to_missing_agent_is_refused_and_clears_deadline() {
        let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);
        d.pane_idle("a1".into());
        let err = call(&d, json!({"cmd": "input", "id": "a1", "data": "x"})).unwrap_err();
        assert_eq!(err, "agent not running");
        assert!(!d.deadlines.lock().unwrap().contains_key("a1"));
    }

    #[test]
    fn busy_pty_status_clears_idle_deadline() {
        let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);
        d.pane_idle("a1".into());
        assert!(d.deadlines.lock().unwrap().contains_key("a1"));
        d.pty_status_changed("a1", AgentStatus::Running);
        assert!(!d.deadlines.lock().unwrap().contains_key("a1"));
    }

    #[test]
    fn idle_agent_that_keeps_printing_still_hibernates() {
        let sock = start_with("idle-timer", Duration::from_millis(200));
        let wt = sock.parent().unwrap().join("wt");
        fs::create_dir_all(&wt).unwrap();
        let mut c = Client::connect(&sock);
        c.send(json!({"cmd": "subscribe"}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({"cmd": "spawn", "id": "a1", "worktree": wt, "kind": "fake"}));
        let running = r#"{"hook_event_name":"PreToolUse","session_id":"sess-2"}"#;
        c.send(json!({"cmd": "hook", "id": "a1", "payload": running}));
        let stop = r#"{"hook_event_name":"Stop","session_id":"sess-2"}"#;
        c.send(json!({"cmd": "hook", "id": "a1", "payload": stop}));
        let msgs = drain_until(&mut c, |v| v["event"] == "agent_hibernated");
        assert_eq!(msgs.iter().filter(|v| v["event"] == "agent_hibernated").count(), 1);

        // Replies come after any further events, so this shows whether the timer fired again.
        c.send(json!({"cmd": "get", "id": "a1"}));
        let msgs = drain_until(&mut c, |v| v.get("ok").is_some());
        assert!(!msgs.iter().any(|v| v["event"] == "agent_hibernated"), "{msgs:?}");
        assert_eq!(msgs.last().unwrap()["agent"]["status"], "hibernated");
    }

    #[test]
    fn marker_early_in_a_large_chunk_counts() {
        let mut st = PtyStatus::new(&Agy);
        assert_eq!(st.feed("⣾  Signing in...".as_bytes()), Some(AgentStatus::Running));
        let redraw = format!("Antigravity CLI 1.5.24\r\n{}", "👤 kd │ 🌿 main\r\n".repeat(80));
        assert!(redraw.len() > PTY_TAIL * 2);
        assert_eq!(st.feed(redraw.as_bytes()), Some(AgentStatus::Idle));
        assert_eq!(st.feed(b"status line"), None);
        assert!(st.tail.len() <= PTY_TAIL);
    }

    #[test]
    fn codex_osc_state_survives_ansi_stripping() {
        let mut st = PtyStatus::new(&Codex);
        let blocked = "\x1b[14;1H\x1b[7m› 1. Trust and continue\x1b]7501;state=blocked:app=codex:kind=permission:id=startup/trust\x1b\\";
        assert_eq!(st.feed(blocked.as_bytes()), Some(AgentStatus::Waiting));
        let idle = "\x1b]7501;state=clear:id=startup/trust\x1b\\\x1b[2J\x1b]7501;state=idle:app=codex\x1b\\";
        assert_eq!(st.feed(idle.as_bytes()), Some(AgentStatus::Idle));
    }

    #[test]
    fn agent_without_resume_or_session_is_refused() {
        let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);
        let save = |id: &str, kind: &str, status, session_id: Option<&str>| {
            let agent = Agent {
                id: id.into(),
                kind: kind.into(),
                status,
                worktree: "/wt".into(),
                parent: None,
                session_id: session_id.map(Into::into),
                title: String::new(),
            };
            d.store.lock().unwrap().save_agent(&agent).unwrap();
        };
        save("cmd", "cmd", AgentStatus::Running, Some("s"));
        save("nosession", "claude", AgentStatus::Running, None);
        let hib = |id: &str| call(&d, json!({"cmd": "hibernate", "id": id})).unwrap_err();
        assert_eq!(hib("cmd"), "agent cmd cannot hibernate: kind cmd has no resume");
        assert_eq!(hib("nosession"), "agent nosession has no session id yet");
        save("agy", "agy", AgentStatus::Running, None);
        assert_eq!(hib("agy"), "agent agy has no session id yet");
        let titled = Agent { title: "t".into(), ..d.store.lock().unwrap().load_agent("agy").unwrap().unwrap() };
        assert_eq!(resume_id(&titled).unwrap_err(), "agent agy has no session id yet");
        let res = |id: &str| call(&d, json!({"cmd": "resume", "id": id})).unwrap_err();
        assert_eq!(res("cmd"), "agent cmd is still running");
    }

    #[test]
    fn chat_push_when_hook_precedes_project_directory() {
        let sock = start("chat-watch");
        let dir = sock.parent().unwrap();
        let file = dir.join("project/session.jsonl");
        let mut c = Client::connect(&sock);
        c.send(json!({"cmd":"subscribe"}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({"cmd":"spawn","id":"a","worktree":dir,"argv":["sleep","30"]}));
        drain_until(&mut c, |v| v["ok"] == true);
        let hook = json!({"transcript_path":file}).to_string();
        c.send(json!({"cmd":"hook","id":"a","payload":hook}));
        drain_until(&mut c, |v| v["ok"] == true);
        fs::create_dir(file.parent().unwrap()).unwrap();
        fs::write(file, "{\"type\":\"user\",\"message\":{\"content\":\"hello\"}}\n").unwrap();
        let events = drain_until(&mut c, |v| v["event"] == "chat");
        assert_eq!(events.last().unwrap()["messages"][0]["text"], "hello");
        c.send(json!({"cmd":"kill","id":"a"}));
        drain_until(&mut c, |v| v["event"] == "agent_done");
    }

    #[test]
    fn chat_request_reads_exited_agent_tail() {
        let path = std::env::temp_dir().join(format!("lekk-chat-request-{}", std::process::id()));
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"user","message":{"content":"one"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":"two"}}"#,
                "\n"
            ),
        )
        .unwrap();
        let store = Store::open_in_memory().unwrap();
        store
            .save_agent(&Agent {
                id: "chat".into(),
                kind: "claude".into(),
                status: AgentStatus::Done,
                worktree: "/tmp".into(),
                parent: None,
                session_id: None,
                title: String::new(),
            })
            .unwrap();
        store.set_transcript_path("chat", path.to_str()).unwrap();
        let d = Daemon::new(store, Duration::from_secs(60));
        assert_eq!(
            call(&d, json!({"cmd":"chat","id":"chat","limit":1})).unwrap(),
            json!({"messages":[{"role":"assistant","kind":"text","text":"two","seq":2}],"seq":2})
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn layout_is_saved_per_known_agent() {
        let store = Store::open_in_memory().unwrap();
        store
            .save_agent(&Agent {
                id: "a".into(),
                kind: "claude".into(),
                status: AgentStatus::Done,
                worktree: "/tmp".into(),
                parent: None,
                session_id: None,
                title: String::new(),
            })
            .unwrap();
        let d = Daemon::new(store, Duration::from_secs(60));
        let get = |d: &Arc<Daemon>| call(d, json!({"cmd": "layout_get", "id": "a"})).unwrap();
        assert_eq!(get(&d), json!({"layout": null}));
        call(&d, json!({"cmd": "layout_set", "id": "a", "layout": "{\"zoom\":true}"})).unwrap();
        assert_eq!(get(&d), json!({"layout": "{\"zoom\":true}"}));
        assert!(call(&d, json!({"cmd": "layout_set", "id": "b", "layout": "{}"})).is_err());
        let big = "x".repeat(MAX_LAYOUT + 1);
        assert!(call(&d, json!({"cmd": "layout_set", "id": "a", "layout": big})).is_err());
    }

    #[test]
    fn rename_and_close_forget_the_agent_and_its_shells() {
        let store = Store::open_in_memory().unwrap();
        for (id, kind, parent) in [("a", "claude", None), ("s", "shell", Some("a")), ("b", "claude", None)] {
            store.save_agent(&Agent {
                id: id.into(), kind: kind.into(), status: AgentStatus::Done, worktree: "/tmp".into(),
                parent: parent.map(Into::into), session_id: None, title: String::new(),
            }).unwrap();
        }
        let d = Daemon::new(store, Duration::from_secs(60));
        assert!(call(&d, json!({"cmd": "rename", "id": "a", "title": "  "})).is_err());
        call(&d, json!({"cmd": "rename", "id": "a", "title": "Fix login\nmore"})).unwrap();
        assert_eq!(call(&d, json!({"cmd": "get", "id": "a"})).unwrap()["agent"]["title"], "Fix login");
        assert!(call(&d, json!({"cmd": "rename", "id": "zz", "title": "x"})).is_err());
        call(&d, json!({"cmd": "close", "id": "a"})).unwrap();
        let ids: Vec<_> = d.store.lock().unwrap().list_agents().unwrap().into_iter().map(|a| a.id).collect();
        assert_eq!(ids, ["b"]);
        assert!(call(&d, json!({"cmd": "close", "id": "a"})).is_err());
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
    fn scrollback_seq_matches_last_live_chunk() {
        let sock = start("seq");
        let wt = sock.parent().unwrap().join("wt");
        fs::create_dir_all(&wt).unwrap();
        let mut c = Client::connect(&sock);
        c.send(json!({"cmd": "subscribe"}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({
            "cmd": "spawn", "id": "a1", "worktree": wt,
            "argv": ["sh", "-c", "printf one; sleep 0.3; printf two; sleep 30"],
        }));
        // Collect live chunks until the spawn reply and the chunk with "two" have both arrived.
        let (mut chunks, mut spawned) = (Vec::new(), false);
        while !spawned || !output_of(&chunks).contains("two") {
            let v = c.recv();
            if v.get("ok").is_some() {
                spawned = true;
            } else if v["event"] == "output" {
                chunks.push(v);
            }
        }
        let seqs: Vec<u64> = chunks.iter().map(|v| v["seq"].as_u64().unwrap()).collect();
        assert_eq!(seqs, (1..=seqs.len() as u64).collect::<Vec<_>>(), "{seqs:?}");

        c.send(json!({"cmd": "scrollback", "id": "a1"}));
        let reply = drain_until(&mut c, |v| v.get("ok").is_some()).pop().unwrap();
        assert_eq!(reply["seq"], *seqs.last().unwrap(), "{reply}");
        assert!(reply["data"].as_str().unwrap().contains("two"), "{reply}");
        c.send(json!({"cmd": "kill", "id": "a1"}));
    }

    #[test]
    fn resize_of_missing_agent_is_refused() {
        let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);
        let err = call(
            &d,
            json!({"cmd": "resize", "id": "nope", "rows": 40, "cols": 120}),
        );
        assert_eq!(err.unwrap_err(), "agent not running");
    }

    #[test]
    fn checks_fail_beats_pending_beats_pass() {
        let pass = json!({"status": "COMPLETED", "conclusion": "SUCCESS"});
        let running = json!({"status": "IN_PROGRESS", "conclusion": ""});
        let failed = json!({"state": "FAILURE"});
        assert_eq!(checks(&Value::Null), "");
        assert_eq!(checks(&json!([pass, {"state": "SUCCESS"}])), "pass");
        assert_eq!(checks(&json!([pass, running])), "pending");
        assert_eq!(checks(&json!([running, pass])), "pending");
        assert_eq!(checks(&json!([pass, running, failed])), "fail");
    }

    #[test]
    fn list_reports_daemon_memory() {
        let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);
        let rss = call(&d, json!({"cmd": "list"})).unwrap()["rss"].as_u64().unwrap();
        assert!(rss > 1 << 20, "{rss}");
    }

    #[test]
    fn a_new_daemon_settles_agents_left_live_by_the_last_run() {
        let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);
        let agent = |id: &str, status, session: Option<&str>| Agent {
            id: id.into(), kind: "claude".into(), status, worktree: "/wt".into(),
            parent: None, session_id: session.map(Into::into), title: String::new(),
        };
        let store = d.store.lock().unwrap();
        store.save_agent(&agent("live", AgentStatus::Idle, Some("s1"))).unwrap();
        store.save_agent(&agent("fresh", AgentStatus::Running, None)).unwrap();
        store.save_agent(&agent("asleep", AgentStatus::Hibernated, Some("s2"))).unwrap();
        drop(store);
        d.settle_orphans().unwrap();
        let store = d.store.lock().unwrap();
        let status = |id: &str| store.load_agent(id).unwrap().unwrap().status;
        assert_eq!(status("live"), AgentStatus::Hibernated);
        assert_eq!(status("fresh"), AgentStatus::Done);
        assert_eq!(status("asleep"), AgentStatus::Hibernated);
    }

    #[test]
    fn list_reports_stored_agents() {
        let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);
        let agent = Agent {
            id: "a1".into(),
            kind: "claude".into(),
            status: AgentStatus::Idle,
            worktree: "/wt/a1".into(),
            parent: None,
            session_id: None,
            title: String::new(),
        };
        d.store.lock().unwrap().save_agent(&agent).unwrap();
        assert_eq!(
            call(&d, json!({"cmd": "list"})).unwrap()["agents"],
            json!([{"id": "a1", "kind": "claude", "kind_label": "Claude", "status": "idle", "worktree": "/wt/a1", "session_id": null, "title": "", "parent": "", "ports": [], "branch": "", "repo": "", "active_at": null}])
        );
    }

    #[test]
    fn revert_requires_stopped_agent() {
        let sock = start("revert");
        let repo = sock.parent().unwrap().join("repo");
        fs::create_dir(&repo).unwrap();
        run_git(&repo, &["init", "-q"]);
        fs::write(repo.join("new"), "content").unwrap();
        let mut c = Client::connect(&sock);
        c.send(json!({"cmd":"subscribe"}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({"cmd":"spawn","id":"review","worktree":repo,"argv":["sleep","30"]}));
        drain_until(&mut c, |v| v["ok"] == true);
        let revert = json!({"cmd":"revert","id":"review","path":"new"});
        c.send(revert.clone());
        let events = drain_until(&mut c, |v| v["ok"] == false);
        assert_eq!(
            events.last().unwrap()["error"],
            "stop or hibernate the agent first"
        );
        assert!(repo.join("new").exists());
        c.send(json!({"cmd":"kill","id":"review"}));
        drain_until(&mut c, |v| v["event"] == "agent_done");
        c.send(revert);
        drain_until(&mut c, |v| v["ok"] == true);
        assert!(!repo.join("new").exists());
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
        let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);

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
    fn removes_only_managed_worktrees_and_cleans_only_clean_merged_agents() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap().join("repo");
        fs::create_dir(&repo).unwrap();
        run_git(&repo, &["init", "-q", "-b", "main"]);
        let commit = |path: &Path| {
            run_git(path, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "test"]);
        };
        commit(&repo);
        let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);
        let save = |id: &str, workspace: &Workspace| {
            let store = d.store.lock().unwrap();
            store.save_workspace(workspace).unwrap();
            store.save_agent(&Agent {
                id: id.into(), kind: "cmd".into(), status: AgentStatus::Done,
                worktree: workspace.worktree_path.clone(), session_id: None,
                parent: None, title: String::new(),
            }).unwrap();
        };

        let dirty = git::review_worktree(&repo, "dirty").unwrap();
        fs::write(dirty.worktree_path.join("untracked"), "data").unwrap();
        save("dirty", &dirty);
        let clean = git::review_worktree(&repo, "clean/nested").unwrap();
        save("clean", &clean);
        let unmerged = git::review_worktree(&repo, "unmerged").unwrap();
        commit(&unmerged.worktree_path);
        save("unmerged", &unmerged);

        let outside = repo.with_file_name("other");
        git::create_worktree(&repo, &outside, "outside").unwrap();
        save("outside", &Workspace { repo_path: repo.clone(), worktree_path: outside.clone(), branch: "outside".into() });
        save("primary", &Workspace { repo_path: repo.clone(), worktree_path: repo.clone(), branch: "main".into() });
        let alias = dirty.worktree_path.with_file_name("alias");
        std::os::unix::fs::symlink(&clean.worktree_path, &alias).unwrap();
        save("alias", &Workspace { repo_path: repo.clone(), worktree_path: alias, branch: "clean/nested".into() });

        let remove = |id, force| call(&d, json!({
            "cmd": "worktree_remove", "id": id, "force": force, "delete_branch": true,
        }));
        assert_eq!(remove("dirty", false).unwrap_err(), "worktree has uncommitted changes");
        assert_eq!(remove("unmerged", false).unwrap_err(), "branch is not fully merged into HEAD");
        for invalid in ["outside", "primary", "alias"] {
            assert!(remove(invalid, true).is_err());
        }
        assert!(repo.join(".git").is_dir());
        assert!(outside.join(".git").is_file());
        assert!(unmerged.worktree_path.is_dir());

        let preview = call(&d, json!({"cmd": "cleanup_preview"})).unwrap();
        assert_eq!(preview["agents"], json!([{"id": "clean", "branch": "clean/nested", "reason": "merged and clean"}]));
        assert_eq!(call(&d, json!({"cmd": "cleanup_run"})).unwrap()["removed"], json!(["clean"]));
        assert!(!clean.worktree_path.exists());
        assert!(!git::branch_merged(&repo, "clean/nested").is_ok_and(|merged| merged));
        remove("dirty", true).unwrap();
        assert!(!dirty.worktree_path.exists());
        assert_eq!(call(&d, json!({"cmd": "cleanup_run"})).unwrap()["removed"], json!([]));
    }

    #[test]
    fn wait_returns_for_a_status_event_and_clears_timed_out_waiters() {
        let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);
        d.store.lock().unwrap().save_agent(&Agent {
            id: "a".into(), kind: "cmd".into(), status: AgentStatus::Running,
            worktree: "/tmp".into(), parent: None, session_id: None, title: String::new(),
        }).unwrap();

        let (tx, rx) = mpsc::channel();
        d.waiters.lock().unwrap().push(Arc::new(StatusWaiter {
            id: "a".into(), statuses: vec![AgentStatus::Idle], result: tx,
        }));
        d.set_status("a", AgentStatus::Waiting).unwrap();
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        d.set_status("a", AgentStatus::Idle).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), Some(AgentStatus::Idle));
        let wait = |status, timeout_ms| call(&d, json!({
            "cmd": "wait", "id": "a", "status": [status], "timeout_ms": timeout_ms,
        }));
        assert_eq!(wait("idle", 0).unwrap()["status"], "idle");
        assert_eq!(wait("done", 5).unwrap_err(), "timeout");
        assert!(d.waiters.lock().unwrap().is_empty());
    }

    #[test]
    fn workspace_list_reports_saved_workspaces() {
        let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);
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

    /// Real Claude Code 2.1.336 payloads. Idle notice logged after 60 s idle.
    const IDLE_NOTICE: &str = r#"{"session_id":"s1","cwd":"/w","hook_event_name":"Notification","message":"Claude is waiting for your input","notification_type":"idle_prompt"}"#;
    /// Permission request in the documented shape.
    const PERMISSION: &str = r#"{"session_id":"s1","cwd":"/w","hook_event_name":"Notification","message":"Claude needs your permission to use Bash","notification_type":"permission_prompt"}"#;

    /// Real Claude Code 2.1.336 Stop payload, logged when a turn ended.
    const STOP: &str = r#"{"session_id":"s1","cwd":"/w","permission_mode":"bypassPermissions","hook_event_name":"Stop","stop_hook_active":false,"last_assistant_message":"hi"}"#;

    #[test]
    fn stop_hook_sets_idle() {
        let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);
        let agent = Agent {
            id: "a1".into(),
            kind: "claude".into(),
            status: AgentStatus::Running,
            worktree: "/wt".into(),
            parent: None,
            session_id: None,
            title: String::new(),
        };
        d.store.lock().unwrap().save_agent(&agent).unwrap();
        call(&d, json!({"cmd": "hook", "id": "a1", "payload": STOP})).unwrap();
        let stored = d.store.lock().unwrap().load_agent("a1").unwrap().unwrap();
        assert_eq!(stored.status, AgentStatus::Idle);
    }

    #[test]
    fn waiting_follows_hooks_and_input() {
        let sock = start("waiting");
        let wt = sock.parent().unwrap().join("wt");
        fs::create_dir_all(&wt).unwrap();
        let mut c = Client::connect(&sock);
        c.send(json!({"cmd": "subscribe"}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({"cmd": "spawn", "id": "a1", "worktree": wt, "argv": ["cat"]}));
        drain_until(&mut c, |v| v.get("ok").is_some());
        let status = |v: &Value, s: &str| v["event"] == "agent_status" && v["agent"]["status"] == s;
        let hook = |c: &mut Client, payload: &str| {
            c.send(json!({"cmd": "hook", "id": "a1", "payload": payload}));
        };

        // Notification waits. A tool use or a typed answer runs again.
        hook(&mut c, PERMISSION);
        drain_until(&mut c, |v| status(v, "waiting"));
        hook(&mut c, r#"{"hook_event_name":"PreToolUse"}"#);
        drain_until(&mut c, |v| status(v, "running"));
        hook(&mut c, PERMISSION);
        drain_until(&mut c, |v| status(v, "waiting"));
        c.send(json!({"cmd": "input", "id": "a1", "data": "y"}));
        drain_until(&mut c, |v| status(v, "running"));

        // The idle notice after 60 s keeps the agent idle, not waiting.
        hook(&mut c, IDLE_NOTICE);
        drain_until(&mut c, |v| status(v, "idle"));

    }

    #[test]
    fn only_the_spawn_task_sets_the_title() {
        let sock = start("spawn-title");
        let wt = sock.parent().unwrap().join("wt");
        fs::create_dir_all(&wt).unwrap();
        let mut c = Client::connect(&sock);
        for (id, task, title) in [("untitled", None, ""), ("titled", Some("first task\nmore"), "first task")] {
            c.send(json!({"cmd":"spawn","id":id,"worktree":wt,"argv":["cat"],"task":task}));
            assert_eq!(c.recv()["ok"], true);
            c.send(json!({"cmd":"prompt","id":id,"text":"Please address these review comments:"}));
            assert_eq!(c.recv()["ok"], true);
            c.send(json!({"cmd":"hook","id":id,"payload":r#"{"hook_event_name":"UserPromptSubmit","prompt":"Please address these review comments:"}"#}));
            assert_eq!(c.recv()["ok"], true);
            c.send(json!({"cmd":"get","id":id}));
            assert_eq!(c.recv()["agent"]["title"], title);
            c.send(json!({"cmd":"kill","id":id}));
            assert_eq!(c.recv()["ok"], true);
        }
    }

    #[test]
    fn paste_mode_tracks_split_sequences_and_resets() {
        let mut scroll = Scrollback::default();
        let plain = b"test\r";
        let wrapped = b"\x1b[200~test\x1b[201~\r";
        let prompt = |s: &Scrollback| prompt_bytes("test", None, s.paste.0);
        assert_eq!(prompt(&scroll), plain);
        scroll.push(b"\x1b[?25;20");
        assert_eq!(prompt(&scroll), plain);
        scroll.push(b"04h");
        assert_eq!(prompt(&scroll), wrapped);
        scroll.push(b"\x1b[?2004l");
        assert_eq!(prompt(&scroll), plain);
        scroll.push(b"\x1b[2004h");
        assert_eq!(prompt(&scroll), plain);
        scroll.push(b"\x1b[?2004h");
        assert_eq!(prompt(&scroll), wrapped);
        scroll.push(b"\x1bc");
        assert_eq!(prompt(&scroll), plain);
    }

    #[test]
    fn prompts_drop_control_characters_for_every_kind() {
        let hostile = "a\x1b[201~b\rc\x03d\u{9b}e\tf\ng";
        assert_eq!(prompt_bytes(hostile, Some(&Claude), false), b"\x1b[200~a[201~bcde\tf\ng\x1b[201~\r");
        assert_eq!(prompt_bytes(hostile, None, true), b"\x1b[200~a[201~bcde\tf\ng\x1b[201~\r");
        assert_eq!(prompt_bytes(hostile, None, false), b"a[201~bcde\tf g\r");
    }

    #[test]
    fn agent_kinds_always_paste_whatever_mode_was_seen() {
        let wrapped = b"\x1b[200~x\ny\x1b[201~\r";
        for kind in ["claude", "codex", "agy", "opencode"] {
            let agent = adapter(kind).unwrap();
            assert_eq!(prompt_bytes("x\ny", Some(agent), false), wrapped, "{kind}");
            assert_eq!(prompt_bytes("x\ny", Some(agent), true), wrapped, "{kind}");
        }
    }

    #[test]
    fn raw_command_prompts_submit_one_line() {
        assert!(adapter("cmd").is_none() && adapter("shell").is_none());
        assert_eq!(prompt_bytes("ls\nrm -rf x\r\n", None, false), b"ls rm -rf x \r");
        assert_eq!(prompt_bytes("ls\nrm", None, true), b"\x1b[200~ls\nrm\x1b[201~\r");
        assert_eq!(split_enter(b"\x1b[200~ls\x1b[201~\r"), (&b"\x1b[200~ls\x1b[201~"[..], &b"\r"[..]));
        assert_eq!(split_enter(b"ls"), (&b"ls"[..], &b""[..]));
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
