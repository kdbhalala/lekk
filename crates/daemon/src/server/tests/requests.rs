//! Request-level tests: scrollback, workspaces, waits, hooks and prompts.

use super::*;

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
        json!([{"id": "a1", "kind": "claude", "kind_label": "Claude", "status": "idle", "worktree": "/wt/a1", "session_id": null, "title": "", "parent": "", "ports": [], "branch": "", "repo": "", "active_at": null, "queued": [], "can_fork": false}])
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
fn project_worktrees_include_external_checkouts_and_protect_running_terminals() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().canonicalize().unwrap().join("repo");
    fs::create_dir(&repo).unwrap();
    run_git(&repo, &["init", "-q", "-b", "main"]);
    run_git(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "base"]);
    let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);
    let request = |value| call(&d, value);
    request(json!({"cmd":"project_add","repo":repo})).unwrap();
    let external = repo.with_file_name("external");
    git::create_worktree(&repo, &external, "external").unwrap();
    assert_eq!(request(json!({"cmd":"list"})).unwrap()["workspaces"], json!([
        {"repo_path":repo,"worktree_path":repo,"branch":"main"},
        {"repo_path":repo,"worktree_path":external,"branch":"external"}
    ]));
    let id = format!("worktree{}", external.display());
    fs::write(external.join("draft.txt"), "draft").unwrap();
    assert_eq!(request(json!({"cmd":"file_read","id":id,"path":"draft.txt"})).unwrap()["text"], "draft");
    fs::remove_file(external.join("draft.txt")).unwrap();

    assert!(request(json!({"cmd":"workspace_remove","worktree":repo})).is_err());
    request(json!({"cmd":"spawn","id":"terminal","worktree":external,"argv":["cat"]})).unwrap();
    let remove = json!({"cmd":"workspace_remove","worktree":external});
    assert_eq!(request(remove.clone()).unwrap_err(), "stop all agents and terminals in this worktree first");
    request(json!({"cmd":"kill","id":"terminal"})).unwrap();
    request(json!({"cmd":"wait","id":"terminal","status":["done","failed"],"timeout_ms":3000})).unwrap();
    request(remove).unwrap();
    assert!(!external.exists());
    assert!(repo.join(".git").is_dir());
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
fn command_names_use_terminal_numbers_instead_of_tasks_or_hooks() {
    let sock = start("spawn-title");
    let wt = sock.parent().unwrap().join("wt");
    fs::create_dir_all(&wt).unwrap();
    let mut c = Client::connect(&sock);
    for (id, task, name) in [("untitled", None, "Terminal 1"), ("titled", Some("first task\nmore"), "Terminal 2")] {
        c.send(json!({"cmd":"spawn","id":id,"worktree":wt,"argv":["cat"],"task":task}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({"cmd":"prompt","id":id,"text":"Please address these review comments:"}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({"cmd":"hook","id":id,"payload":r#"{"hook_event_name":"UserPromptSubmit","prompt":"Please address these review comments:"}"#}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({"cmd":"get","id":id}));
        let agent = &c.recv()["agent"];
        assert_eq!(agent["title"], "");
        assert_eq!(agent["terminal_default"], name);
        c.send(json!({"cmd":"kill","id":id}));
        assert_eq!(c.recv()["ok"], true);
    }
}

#[test]
fn terminal_title_parser_accepts_osc_zero_and_two_across_reads() {
    let mut scroll = Scrollback::default();
    scroll.push(b"\x1b]0;npm run ");
    assert_eq!(scroll.modes.title.take(), None);
    scroll.push(b"dev\x07");
    assert_eq!(scroll.modes.title.take().as_deref(), Some("npm run dev"));
    scroll.push(b"\x1b]1;icon\x07");
    assert_eq!(scroll.modes.title.take(), None);
    scroll.push(b"\x1b]2;Build; test\x1b\\");
    assert_eq!(scroll.modes.title.take().as_deref(), Some("Build; test"));
    scroll.push(b"\x1b]2;\x07");
    assert_eq!(scroll.modes.title.take().as_deref(), Some(""));
}

#[test]
fn terminal_title_is_pushed_and_survives_reconnect() {
    let sock = start("terminal-title");
    let mut sub = Client::connect(&sock);
    sub.send(json!({"cmd":"subscribe"}));
    assert_eq!(sub.recv()["ok"], true);
    let mut client = Client::connect(&sock);
    client.send(json!({"cmd":"spawn", "id":"term", "worktree":sock.parent(),
        "argv":["sh", "-c", r"printf '\033]0;npm run dev\007'"]}));
    assert_eq!(client.recv()["ok"], true);
    drain_until(&mut sub, |v| v["event"] == "agent_status"
        && v["agent"]["terminal_title"] == "npm run dev");
    drain_until(&mut sub, |v| v["event"] == "agent_done");
    let mut reconnected = Client::connect(&sock);
    reconnected.send(json!({"cmd":"list"}));
    assert_eq!(reconnected.recv()["agents"][0]["terminal_title"], "npm run dev");
}

#[test]
fn terminal_rename_can_be_saved_and_cleared() {
    let sock = start("terminal-rename");
    let mut c = Client::connect(&sock);
    c.send(json!({"cmd":"spawn","id":"term","worktree":sock.parent(),"argv":["cat"]}));
    assert_eq!(c.recv()["ok"], true);
    for (name, expected) in [("  Logs  ", "Logs"), ("  ", "")] {
        c.send(json!({"cmd":"rename","id":"term","title":name}));
        assert_eq!(c.recv()["ok"], true);
        c.send(json!({"cmd":"get","id":"term"}));
        let agent = &c.recv()["agent"];
        assert_eq!(agent["title"], expected);
        assert_eq!(agent["terminal_default"], "Terminal 1");
    }
    c.send(json!({"cmd":"close","id":"term"}));
    assert_eq!(c.recv()["ok"], true);
}

#[test]
fn paste_mode_tracks_split_sequences_and_resets() {
    let mut scroll = Scrollback::default();
    let plain = b"test\r";
    let wrapped = b"\x1b[200~test\x1b[201~\r";
    let prompt = |s: &Scrollback| prompt_bytes("test", None, s.modes.paste);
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

#[test]
fn prompts_wait_until_the_agent_is_idle_and_go_in_order() {
    let sock = start("prompt-queue");
    let wt = sock.parent().unwrap().join("wt");
    fs::create_dir_all(&wt).unwrap();
    let mut c = Client::connect(&sock);
    let mut ask = |req: Value| {
        c.send(req);
        c.recv()
    };
    assert_eq!(ask(json!({"cmd":"spawn","id":"q","worktree":wt,"kind":"fake"}))["ok"], true);
    // Still starting: both prompts wait.
    assert_eq!(ask(json!({"cmd":"prompt","id":"q","text":"one"}))["queued"], true);
    assert_eq!(ask(json!({"cmd":"prompt","id":"q","text":"two"}))["queued"], true);
    assert_eq!(ask(json!({"cmd":"get","id":"q"}))["agent"]["queued"], json!(["one", "two"]));
    // Idle sends the oldest; it runs, so the next one waits for the next idle.
    ask(json!({"cmd":"hook","id":"q","payload":STOP}));
    let agent = ask(json!({"cmd":"get","id":"q"}))["agent"].clone();
    assert_eq!((agent["status"].as_str(), agent["queued"].clone()), (Some("running"), json!(["two"])));
    ask(json!({"cmd":"hook","id":"q","payload":STOP}));
    assert_eq!(ask(json!({"cmd":"get","id":"q"}))["agent"]["queued"], json!([]));
    // A ready agent with nothing held gets the prompt at once.
    ask(json!({"cmd":"hook","id":"q","payload":STOP}));
    assert_eq!(ask(json!({"cmd":"prompt","id":"q","text":"three"}))["queued"], Value::Null);
    ask(json!({"cmd":"kill","id":"q"}));
}

#[test]
fn project_setup_runs_only_for_new_worktrees_with_a_command() {
    let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("project");
    fs::create_dir(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["-c", "user.name=Test", "-c", "user.email=test@example.org",
        "commit", "--allow-empty", "-m", "init"]);
    call(&d, json!({"cmd":"project_add","repo":repo})).unwrap();
    call(&d, json!({"cmd":"worktree_create","repo":repo,"branch":"before"})).unwrap();
    assert!(d.store.lock().unwrap().list_agents().unwrap().is_empty());
    call(&d, json!({"cmd":"project_setup","repo":repo,"command":"printf ready > setup.txt"})).unwrap();
    let reply = call(&d, json!({"cmd":"worktree_create","repo":repo,"branch":"after"})).unwrap();
    let agents = d.store.lock().unwrap().list_agents().unwrap();
    assert_eq!(agents.len(), 1);
    let a = &agents[0];
    assert_eq!(a.worktree.to_str().unwrap(), reply["worktree"]);
    assert_eq!(a.kind, "cmd");
    call(&d, json!({"cmd":"wait","id":a.id,"status":["done"],"timeout_ms":5000})).unwrap();
    assert_eq!(fs::read_to_string(a.worktree.join("setup.txt")).unwrap(), "ready");
}

#[test]
fn project_cleanup_archives_only_confirmed_clean_merged_worktrees() {
    let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("project");
    fs::create_dir(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["-c", "user.name=Test", "-c", "user.email=test@example.org",
        "commit", "--allow-empty", "-m", "init"]);
    let create = |branch| {
        let r = call(&d, json!({"cmd":"worktree_create","repo":repo,"branch":branch})).unwrap();
        PathBuf::from(r["worktree"].as_str().unwrap())
    };
    let clean = create("clean");
    let dirty = create("dirty");
    fs::write(dirty.join("new.txt"), "keep").unwrap();
    let preview = call(&d, json!({"cmd":"project_cleanup","repo":repo})).unwrap();
    assert_eq!(preview["agents"].as_array().unwrap().len(), 1);
    assert_eq!(preview["agents"][0]["branch"], "clean");
    assert!(call(&d, json!({"cmd":"worktree_archive","worktree":dirty})).is_err());
    assert!(call(&d, json!({"cmd":"project_cleanup","repo":repo,"worktrees":[clean, dirty]})).is_err());
    assert!(clean.exists());
    call(&d, json!({"cmd":"project_cleanup","repo":repo,"worktrees":[clean]})).unwrap();
    assert!(!clean.exists());
    assert!(dirty.exists());
    run_git(&repo, &["show-ref", "--verify", "refs/heads/clean"]);
}

#[test]
fn startup_restores_terminal_rows_in_saved_folders() {
    let d = Daemon::new(Store::open_in_memory().unwrap(), IDLE);
    let base = tempfile::tempdir().unwrap();
    let worktree = base.path().canonicalize().unwrap();
    let cwd = worktree.join("nested");
    fs::create_dir(&cwd).unwrap();
    let terminal = Agent {
        id: "term".into(), kind: "cmd".into(), status: AgentStatus::Running,
        worktree: worktree.clone(), parent: None, session_id: None, title: "Demo".into(),
    };
    {
        let store = d.store.lock().unwrap();
        store.save_agent(&terminal).unwrap();
        store.set_terminal_cwd(&terminal.id, &cwd).unwrap();
    }
    let restore = d.settle_orphans().unwrap();
    assert_eq!(restore.len(), 1);
    d.restore_terminals(restore);
    let pid = d.panes.lock().unwrap()["term"].pane.pid.unwrap();
    assert_eq!(crate::helpers::cwd(pid).unwrap(), cwd);
    let store = d.store.lock().unwrap();
    let a = store.load_agent("term").unwrap().unwrap();
    assert_eq!(a.kind, "shell");
    assert_eq!(a.worktree, worktree);
    assert_eq!(a.title, "Demo");
    drop(store);
    call(&d, json!({"cmd":"close","id":"term"})).unwrap();
}

#[test]
fn task_messages_reach_idle_agents_in_order_and_questions_wait_for_answers() {
    let sock = start("tasks");
    let wt = sock.parent().unwrap().join("wt");
    fs::create_dir_all(&wt).unwrap();
    let mut c = Client::connect(&sock);
    let mut ask = |req: Value| {
        c.send(req);
        c.recv()
    };
    ask(json!({"cmd":"spawn","id":"boss","worktree":wt,"kind":"fake"}));
    ask(json!({"cmd":"hook","id":"boss","payload":STOP}));
    let task = ask(json!({"cmd":"task_start","id":"boss","worktree":wt,"kind":"fake","text":"Fix the parser"}));
    let (task_id, worker) = (task["task_id"].as_str().unwrap().to_owned(), task["worker"].as_str().unwrap().to_owned());
    let inbox = |ask: &mut dyn FnMut(Value) -> Value, id: &str| -> Vec<(String, bool)> {
        let v = ask(json!({"cmd":"task_list","id":id,"messages":true}));
        v["messages"].as_array().unwrap().iter().rev().filter(|m| m["to"] == id)
            .map(|m| (m["kind"].as_str().unwrap().to_owned(), m["delivered"].as_bool().unwrap())).collect()
    };
    // The worker is still starting: its task waits.
    assert_eq!(inbox(&mut ask, &worker), [("task".to_owned(), false)]);
    ask(json!({"cmd":"hook","id":&worker,"payload":STOP}));
    assert_eq!(inbox(&mut ask, &worker), [("task".to_owned(), true)]);
    // The boss is busy: a message and the done report queue in order.
    ask(json!({"cmd":"prompt","id":"boss","text":"busy"}));
    ask(json!({"cmd":"task_send","id":&worker,"task_id":&task_id,"text":"halfway"}));
    let done = ask(json!({"cmd":"task_done","id":&worker,"task_id":&task_id,"text":"parser fixed"}));
    assert_eq!(inbox(&mut ask, "boss"), [("message".to_owned(), false), ("done".to_owned(), false)]);
    ask(json!({"cmd":"hook","id":"boss","payload":STOP}));
    assert_eq!(inbox(&mut ask, "boss"), [("message".to_owned(), true), ("done".to_owned(), false)]);
    ask(json!({"cmd":"hook","id":"boss","payload":STOP}));
    assert_eq!(inbox(&mut ask, "boss"), [("message".to_owned(), true), ("done".to_owned(), true)]);
    let listed = ask(json!({"cmd":"task_list","id":"boss"}));
    assert_eq!((listed["tasks"][0]["status"].as_str(), listed["tasks"][0]["result"].as_str()), (Some("done"), Some("parser fixed")));
    // Agents are named by title and kind, not by id.
    assert_eq!(listed["tasks"][0]["worker_name"], "Fix the parser (fake)");
    assert_eq!(done["from_name"], "Fix the parser (fake)");
    // Only the recipient replies, once.
    let reply = json!({"cmd":"task_reply","id":"boss","message_id":done["message_id"],"text":"thanks"});
    assert_eq!(ask(json!({"cmd":"task_reply","id":&worker,"message_id":done["message_id"],"text":"x"}))["ok"], false);
    assert_eq!(ask(reply.clone())["kind"], "reply");
    assert_eq!(ask(json!({"cmd":"task_reply","id":"boss","message_id":done["message_id"],"text":"other"}))["ok"], false);
    ask(json!({"cmd":"kill","id":&worker}));
    ask(json!({"cmd":"kill","id":"boss"}));
}

#[test]
fn a_question_blocks_until_the_coordinator_answers() {
    let sock = start("task-ask");
    let wt = sock.parent().unwrap().join("wt");
    fs::create_dir_all(&wt).unwrap();
    let mut c = Client::connect(&sock);
    let mut ask = |req: Value| {
        c.send(req);
        c.recv()
    };
    ask(json!({"cmd":"spawn","id":"boss","worktree":wt,"kind":"fake"}));
    let task = ask(json!({"cmd":"task_start","id":"boss","worktree":wt,"kind":"fake","text":"Pick a name"}));
    let (task_id, worker) = (task["task_id"].as_str().unwrap().to_owned(), task["worker"].as_str().unwrap().to_owned());
    let asker = {
        let sock = sock.clone();
        thread::spawn(move || {
            let mut c = Client::connect(&sock);
            c.send(json!({"cmd":"task_send","id":worker,"task_id":task_id,"ask":true,"wait_ms":10_000,"text":"Which name?"}));
            c.recv()
        })
    };
    // The boss answers once the question is stored.
    let question = loop {
        let v = ask(json!({"cmd":"task_list","id":"boss","messages":true}));
        if let Some(q) = v["messages"].as_array().unwrap().iter().find(|m| m["kind"] == "question") {
            break q["message_id"].clone();
        }
        thread::sleep(Duration::from_millis(20));
    };
    ask(json!({"cmd":"task_reply","id":"boss","message_id":question,"text":"lekk"}));
    assert_eq!(asker.join().unwrap()["answer"]["text"], "lekk");
    let v = ask(json!({"cmd":"task_list","id":"boss"}));
    assert_eq!(v["tasks"][0]["status"], "active");
    ask(json!({"cmd":"kill","id":"boss"}));
}

#[test]
fn a_coordinator_on_another_machine_starts_messages_and_answers_a_worker() {
    let sock = start("task-peer");
    let wt = sock.parent().unwrap().join("wt");
    fs::create_dir_all(&wt).unwrap();
    let mut c = Client::connect(&sock);
    let mut ask = |req: Value| {
        c.send(req);
        c.recv()
    };
    let id = "task-0123456789abcdef0123456789abcdef";
    let start = json!({"cmd":"task_start","id":"peer:boss","worktree":wt,"kind":"fake","text":"Pick a name"});
    assert_eq!(ask(start.clone())["ok"], false, "a peer must name its task");
    let task = ask(json!({"cmd":"task_start","id":"peer:boss","worktree":wt,"kind":"fake","text":"Pick a name","task_id":id}));
    assert_eq!((task["task_id"].as_str(), task["coordinator_name"].as_str()), (Some(id), Some("Coordinator on another machine")));
    let worker = task["worker"].as_str().unwrap().to_owned();
    assert_eq!(ask(json!({"cmd":"task_send","id":"peer:boss","text":"hi","to":&worker}))["ok"], false, "a peer needs the task");
    assert_eq!(ask(json!({"cmd":"task_send","id":"peer:boss","task_id":id,"text":"use lekk"}))["to"], worker.as_str());
    let q = ask(json!({"cmd":"task_send","id":&worker,"task_id":id,"ask":true,"text":"Which name?"}));
    assert_eq!(q["to"], "peer:boss");
    let reply = ask(json!({"cmd":"task_reply","id":"peer:boss","message_id":q["message_id"],"text":"lekk"}));
    assert_eq!((reply["kind"].as_str(), reply["to"].as_str()), (Some("reply"), Some(worker.as_str())));
    let listed = ask(json!({"cmd":"task_list","id":"peer:boss","messages":true}));
    assert_eq!(listed["messages"].as_array().unwrap().len(), 4);
    ask(json!({"cmd":"kill","id":&worker}));
}
