use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::{fs::PermissionsExt, net::UnixStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::{json, Value};

struct Daemon(Child);

impl Daemon {
    fn start(home: &Path, binary: &Path) -> Self {
        let mut daemon = Self(Command::new(binary)
            .env("LEKK_HOME", home).env("CLAUDE_CONFIG_DIR", home)
            .env("PATH", format!("{}:/usr/bin:/bin", home.display())).env_remove("SHELL")
            .stderr(Stdio::piped()).spawn().unwrap());
        let mut output = String::new();
        BufReader::new(daemon.0.stderr.as_mut().unwrap()).read_line(&mut output).unwrap();
        assert!(output.starts_with("lekk: listening on"), "{output}");
        daemon
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn call(home: &Path, message: Value) -> Value {
    let mut stream = UnixStream::connect(home.join("lekk.sock")).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    writeln!(stream, "{message}").unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["ok"], true, "{reply}");
    reply
}

#[test]
fn sigkill_recovery_revokes_worker_trust() {
    let dir = tempfile::Builder::new().prefix(".lekkt.").tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
    let home = dir.path();
    let bin = home.join("daemon");
    fs::copy(env!("CARGO_BIN_EXE_daemon"), &bin).unwrap();
    let claude = home.join("claude");
    fs::write(&claude, "#!/bin/sh\nexec /bin/cat\n").unwrap();
    fs::set_permissions(claude, fs::Permissions::from_mode(0o700)).unwrap();
    let repo = home.join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    let config = home.join(".claude.json");
    let mut daemon = Daemon::start(home, &bin);
    call(home, json!({"cmd":"spawn","id":"coordinator","worktree":repo,"kind":"claude"}));
    for _ in 0..2 {
        call(home, json!({"cmd":"task_start","id":"coordinator","worktree":repo,"kind":"claude","text":"test"}));
    }
    let db = lekk_core::Store::open(&home.join("lekk.db")).unwrap();
    assert_eq!(db.trust_grants().unwrap().len(), 2);
    assert!(fs::read_to_string(&config).unwrap().contains("hasTrustDialogAccepted"));
    daemon.0.kill().unwrap(); // Child::kill sends SIGKILL on Unix.
    daemon.0.wait().unwrap();
    let _restarted = Daemon::start(home, &bin);
    call(home, json!({"cmd":"secret_status"})); // The accept loop starts after trust recovery.
    assert!(!fs::read_to_string(config).unwrap().contains("hasTrustDialogAccepted"));
    assert!(db.trust_grants().unwrap().is_empty());
}

#[test]
fn first_automation_launch_gets_trust_and_exit_revokes_it() {
    let dir = tempfile::Builder::new().prefix(".lekkt.").tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
    let home = dir.path();
    let bin = home.join("daemon");
    fs::copy(env!("CARGO_BIN_EXE_daemon"), &bin).unwrap();
    let claude = home.join("claude");
    fs::write(&claude, r#"#!/bin/sh
grep -q '"hasTrustDialogAccepted": true' "$CLAUDE_CONFIG_DIR/.claude.json"
"#).unwrap();
    fs::set_permissions(claude, fs::Permissions::from_mode(0o700)).unwrap();
    let repo = home.join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::write(home.join("config.json"), json!({"settings":{"automations":[
        {"id":"test","worktree":repo,"kind":"claude","prompt":"test","name":"Test",
         "schedule":{"every":"hour","minute":0},"enabled":false}
    ]}}).to_string()).unwrap();
    let _daemon = Daemon::start(home, &bin);
    let run = call(home, json!({"cmd":"automation_run","id":"test"}));
    let outcome = call(home, json!({"cmd":"wait","id":run["agent"],"status":["done","failed"],"timeout_ms":4000}));
    assert_eq!(outcome["status"], "done", "{outcome}");
    let config = fs::read_to_string(home.join(".claude.json")).unwrap();
    assert!(!config.contains("hasTrustDialogAccepted"));
}
