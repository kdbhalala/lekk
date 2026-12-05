use super::*;
use lekk_core::Capabilities;
use std::os::unix::fs::MetadataExt;
use std::io::BufRead;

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

/// An agent that starts a helper in its own process group, then exits by itself after 1 s.
/// Agent and helper are this test binary, as `opencode` and its `opencode serve` share one file.
/// A system binary would not do: macOS hides its environment, which carries the launch token.
pub(super) struct FakeDetach;
pub(super) static FAKE_DETACH: FakeDetach = FakeDetach;

impl AgentAdapter for FakeDetach {
    fn capabilities(&self) -> Capabilities {
        Capabilities { resume: false, hooks_cover_status: false }
    }
    fn spawn(&self, launch: &Launch<'_>) -> Command {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["--ignored", "--exact", "server::tests::detaching_agent"]).current_dir(launch.worktree);
        c
    }
    fn resume(&self, _: &Launch<'_>, _: &str) -> Option<Command> {
        None
    }
    fn send_prompt(&self, prompt: &str) -> Vec<u8> {
        prompt.as_bytes().to_vec()
    }
    fn parse_status(&self, _: StatusInput<'_>) -> Option<AgentStatus> {
        None
    }
}

/// The `FakeDetach` agent: starts `detached_sleeper` in a process group of its own, then exits.
#[test]
#[ignore = "run by helpers_of_an_agent_that_exits_by_itself_stop"]
#[expect(clippy::zombie_processes, reason = "the helper outlives this agent, as a real one does")]
fn detaching_agent() {
    use std::os::unix::process::CommandExt;
    Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "server::tests::detached_sleeper"])
        .process_group(0)
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_secs(1));
}

/// The detached helper of `FakeDetach`: writes its pid to `pid` in its folder, then waits.
#[test]
#[ignore = "run by helpers_of_an_agent_that_exits_by_itself_stop"]
fn detached_sleeper() {
    fs::write("pid", std::process::id().to_string()).unwrap();
    thread::sleep(Duration::from_secs(60));
}

#[test]
fn helpers_of_an_agent_that_exits_by_itself_stop() {
    let sock = start("selfexit");
    let wt = sock.parent().unwrap().join("wt");
    fs::create_dir_all(&wt).unwrap();
    let wt = wt.canonicalize().unwrap();
    let mut c = Client::connect(&sock);
    c.send(json!({"cmd": "subscribe"}));
    assert_eq!(c.recv()["ok"], true);
    c.send(json!({"cmd": "spawn", "id": "a1", "worktree": wt, "kind": "fake-detach"}));
    drain_until(&mut c, |v| v["event"] == "agent_done");
    let pid = fs::read_to_string(wt.join("pid")).expect("the helper started");
    // SIGTERM ends the sleeper at once; allow the daemon's 3 s SIGKILL grace in case it does not.
    let end = std::time::Instant::now() + Duration::from_secs(5);
    while Command::new("kill").args(["-0", &pid]).status().unwrap().success() {
        assert!(std::time::Instant::now() < end, "helper {pid} outlived its agent");
        thread::sleep(Duration::from_millis(100));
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
fn restart_reuses_the_worktree_when_there_is_no_session() {
    let sock = start("restart");
    let wt = sock.parent().unwrap().canonicalize().unwrap();
    let mut c = Client::connect(&sock);
    c.send(json!({"cmd":"spawn","id":"a1","worktree":wt,"kind":"fake"}));
    assert_eq!(c.recv()["ok"], true);
    c.send(json!({"cmd":"kill","id":"a1"}));
    assert_eq!(c.recv()["ok"], true);
    c.send(json!({"cmd":"wait","id":"a1","status":["done"],"timeout_ms":3000}));
    assert_eq!(c.recv()["status"], "done");

    c.send(json!({"cmd":"restart","id":"a1"}));
    assert_eq!(c.recv()["ok"], true);
    c.send(json!({"cmd":"get","id":"a1"}));
    let agent = c.recv()["agent"].clone();
    assert_eq!(agent["status"], "running");
    assert_eq!(agent["worktree"], json!(wt));
    assert!(agent["session_id"].is_null());
    c.send(json!({"cmd":"kill","id":"a1"}));
    assert_eq!(c.recv()["ok"], true);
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
    // A failed agent may be retried: it passes the status check and stops at the session.
    save("failed", "claude", AgentStatus::Failed, None);
    assert_eq!(res("failed"), "agent failed has no session id yet");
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

mod requests;

#[test]
fn a_request_over_the_line_limit_ends_the_connection() {
    let sock = start("long-request");
    let mut c = Client::connect(&sock);
    // The daemon stops reading after the limit, so the last bytes may not be written.
    let _ = c.w.write_all(&vec![b' '; crate::chat::LINE_LIMIT as usize + 10]);
    let mut rest = Vec::new();
    assert_eq!(io::Read::read_to_end(&mut c.r, &mut rest).unwrap(), 0);
    let mut c = Client::connect(&sock);
    c.send(json!({"cmd": "get", "id": "nope"}));
    assert_eq!(c.recv()["ok"], true);
}
