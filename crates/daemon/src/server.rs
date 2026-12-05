//! IPC server: newline-delimited JSON over a Unix socket, plus pushed events.
//!
//! Request:  {"cmd":"spawn","id":"a1","worktree":"/path","argv":["sh","-c","..."]}
//! Response: {"ok":true,...} or {"ok":false,"error":"..."}
//! Event:    {"event":"agent_done","agent_id":"a1"} (subscribers only)

use crate::chat_source::{self, Source};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, Permissions};
use std::io::{self, BufReader, Write};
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
    git, Agent, AgentAdapter, AgentStatus, Event, Launch, StatusInput, Store, Task, TaskMessage, Workspace,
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
    FilesList { id: String, #[serde(default)] path: String, #[serde(default)] recursive: bool },
    FileRead { id: String, path: String },
    FileWrite { id: String, path: String, text: String },
    Commit { id: String, message: String },
    Push { id: String },
    PrCreate { id: String },
    PrStatus { id: String },
    UpdateBase { id: String, action: String },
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
    Interrupt { id: String },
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
    Restart { id: String },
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
    ProjectCleanup { repo: PathBuf, worktrees: Option<Vec<PathBuf>> },
    WorktreeArchive { worktree: PathBuf },
    Search { query: String, limit: Option<u32> },
    Wait { id: String, status: Vec<String>, timeout_ms: Option<u64> },
    Ports { id: String },
    Rename { id: String, title: String },
    Fork { id: String },
    TaskStart { id: String, worktree: PathBuf, kind: String, text: String, task_id: Option<String> },
    TaskSend {
        id: String, to: Option<String>, task_id: Option<String>, text: String,
        #[serde(default)] ask: bool,
        wait_ms: Option<u64>,
    },
    TaskReply { id: String, message_id: i64, text: String },
    /// Store a Settings secret in the Keychain; an empty value deletes it.
    SecretSet { name: String, value: String },
    /// Which Settings secrets are set. Values never leave the daemon.
    SecretStatus,
    /// Start automation `id` now: launchd calls this on its schedule.
    AutomationRun { id: String },
    /// Open issues to start a worktree from: GitHub for `repo`, and Linear and Jira when their tokens are set.
    IssueList { repo: PathBuf },
    TaskDone { id: String, task_id: String, text: String },
    TaskList { id: Option<String>, #[serde(default)] messages: bool },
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
    ProjectAdd { repo: PathBuf },
    ProjectSetup { repo: PathBuf, command: Option<String> },
    WorktreeCreate { repo: PathBuf, branch: String },
    WorkspaceRemove { worktree: PathBuf },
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
    kind: String,
    /// Detached helpers this agent started, found when Lekk stopped it.
    helpers: Vec<crate::helpers::Proc>,
    /// The `LEKK_RUN` token of this launch.
    run: String,
    /// Install roots used to identify the agent's own detached helpers.
    roots: Vec<PathBuf>,
    /// Shared with the reader closure, which appends output.
    scrollback: Arc<Mutex<Scrollback>>,
}

impl Running {
    /// Kill the agent. Children in its own process group stop with it; detached helpers are kept
    /// in `helpers` for the exit path, which stops them with the last agent of this kind.
    fn stop(&mut self) -> std::io::Result<()> {
        use crate::helpers;
        let agent = self.is_agent();
        let tree = self.pane.pid.filter(|_| agent).map(|pid| (pid, helpers::descendants(&helpers::table(), pid)));
        if let Some((pid, _)) = &tree {
            if let Some(entry) = helpers::node_entry(*pid) {
                let root = helpers::install_root(&entry);
                if !self.roots.iter().any(|r| r == root) {
                    self.roots.push(root.to_owned());
                }
            }
        }
        self.pane.killer.kill()?;
        if let Some((pid, tree)) = tree {
            let (own, detached) = helpers::split(tree, pid);
            helpers::stop(&own);
            self.helpers = self.own_helpers(detached);
        }
        Ok(())
    }

    /// Shells and custom commands are the user's own; their background jobs stay.
    fn is_agent(&self) -> bool {
        !matches!(self.kind.as_str(), "shell" | "cmd")
    }

    /// Called once the agent process has exited. Its processes still carrying this launch's token
    /// are leftovers: those in its own group stop now; detached ones are returned for `release`.
    fn leftovers(&mut self) -> Vec<crate::helpers::Proc> {
        use crate::helpers;
        let mut detached = std::mem::take(&mut self.helpers);
        let (Some(pid), true) = (self.pane.pid, self.is_agent()) else { return detached };
        let (own, more) = helpers::split(helpers::tagged(&self.run), pid);
        helpers::stop(&own);
        for p in self.own_helpers(more) {
            if !detached.iter().any(|d| d.pid == p.pid) {
                detached.push(p);
            }
        }
        detached
    }
}

impl Running {
    /// The detached processes that run files from the agent's install roots.
    fn own_helpers(&self, detached: Vec<crate::helpers::Proc>) -> Vec<crate::helpers::Proc> {
        let (own, other) = crate::helpers::by_root(detached, &self.roots);
        for p in other {
            eprintln!("lekk: left process {} of a stopped {} agent running", p.pid, self.kind);
        }
        own
    }
}

/// Bytes kept per agent for late subscribers.
const SCROLLBACK_MAX: usize = 64 * 1024;

/// Recent output bytes, plus the seq of the last chunk pushed. Seq starts at 1 and rises by 1 per chunk.
#[derive(Default)]
struct Scrollback {
    bytes: VecDeque<u8>,
    seq: u64,
    /// Room for a 4 KiB OSC, such as a program resume report.
    parser: vte::Parser<4096>,
    modes: PtyModes,
}

#[derive(Default)]
struct PtyModes {
    paste: bool,
    title: Option<String>,
    /// The terminal's OSC 7577 token; `None` for agents.
    resume_token: Option<String>,
    /// A checked resume report waiting to be saved.
    resume: Option<crate::resume::Report>,
}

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

impl vte::Perform for PtyModes {
    fn osc_dispatch(&mut self, params: &[&[u8]], _: bool) {
        if let ([b"7577", body @ ..], Some(token)) = (params, &self.resume_token) {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            match crate::resume::parse(&body.join(&b';'), token, now) {
                Ok(report) => self.resume = Some(report),
                Err(e) => eprintln!("lekk: ignored a program resume report: {e}"),
            }
            return;
        }
        if let [b"0" | b"2", parts @ ..] = params {
            if parts.is_empty() {
                return;
            }
            let joined = parts.join(&b';');
            let title: String = String::from_utf8_lossy(&joined).chars()
                .filter(|c| !c.is_control())
                .collect();
            self.title = Some(lekk_core::model::title_from_prompt(&title).unwrap_or_default());
        }
    }

    fn csi_dispatch(&mut self, params: &vte::Params, intermediates: &[u8], ignore: bool, action: char) {
        if !ignore && intermediates == b"?" && matches!(action, 'h' | 'l')
            && params.iter().any(|param| param == [2004])
        {
            self.paste = action == 'h';
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if !ignore && intermediates.is_empty() && byte == b'c' {
            self.paste = false;
        }
    }
}

impl Scrollback {
    /// Append `chunk` and return its seq.
    fn push(&mut self, chunk: &[u8]) -> u64 {
        self.parser.advance(&mut self.modes, chunk);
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
    /// Prompts sent before the agent could read them, oldest first. Never held with another lock.
    queued: Mutex<HashMap<String, VecDeque<String>>>,
    prompt_send: Mutex<()>,
    task_waiters: Mutex<HashMap<i64, mpsc::Sender<Value>>>,
    /// Folder trust added for task workers, removed when each exits.
    // ponytail: in memory; a daemon crash leaves the trust in place.
    trust_grants: Mutex<HashMap<String, crate::trust::Grant>>,
    machine_watch: remote::MachineWatch,
    /// The Slack webhook from the Keychain, read once. `Some(None)`: none is set.
    slack: Mutex<Option<Option<String>>>,
    /// Detached helpers of stopped agents, per kind, until the last agent of that kind stops.
    helpers: Mutex<HashMap<String, Vec<crate::helpers::Proc>>>,
}

/// Whether agent `a` reads a prompt now: Claude once it has a session and no dialog,
/// other kinds when idle. The UI uses the same rule.
fn ready(a: &Agent) -> bool {
    if a.kind == "claude" {
        a.session_id.is_some() && a.status != AgentStatus::Waiting
    } else {
        a.status == AgentStatus::Idle
    }
}

/// The adapter for an agent kind. `None` means the kind cannot be hosted or resumed.
pub(crate) fn adapter(kind: &str) -> Option<&'static dyn AgentAdapter> {
    match kind {
        "claude" => Some(&Claude),
        "codex" => Some(&Codex),
        "agy" => Some(&Agy),
        #[cfg(test)]
        "fake" => Some(&tests::FAKE),
        #[cfg(test)]
        "fake-detach" => Some(&tests::FAKE_DETACH),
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
pub(crate) fn lekk_binary() -> Option<PathBuf> {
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
            queued: Mutex::new(HashMap::new()),
            prompt_send: Mutex::new(()),
            task_waiters: Mutex::new(HashMap::new()),
            trust_grants: Mutex::new(HashMap::new()),
            machine_watch: Mutex::new(HashMap::new()),
            slack: Mutex::new(None),
            helpers: Mutex::new(HashMap::new()),
        })
    }

    /// Accept loop. One thread per connection; it blocks on reads. One timer thread hibernates idle agents.
    pub fn serve(self: &Arc<Self>, listener: UnixListener) {
        match self.settle_orphans() {
            Ok(terminals) => self.restore_terminals(terminals),
            Err(e) => eprintln!("lekk: could not settle agents from the last run: {e}"),
        }
        self.watch_machines();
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
        let mut reader = BufReader::new(stream.try_clone()?);
        let conn: Conn = Arc::new(Mutex::new(stream));
        let mut line = Vec::new();
        // A request over the line limit ends the connection.
        while crate::chat::read_line(&mut reader, &mut line)? {
            let resp = match serde_json::from_slice::<Request>(&line) {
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
}

mod dispatch;
mod lifecycle;
mod remote;
mod integrations;
mod tasks;
mod watch;

#[cfg(test)]
mod tests;
