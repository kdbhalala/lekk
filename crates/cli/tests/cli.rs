//! Runs the `lekk` binary against an in-process daemon on a temp socket.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use std::time::Duration;

use daemon::server::{bind, Daemon};
use lekk_core::Store;
use serde_json::Value;

fn temp_socket(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lekk-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir.join("lekk.sock")
}

fn start_daemon(sock: &Path) {
    let listener = bind(sock).expect("bind test socket");
    let d = Daemon::new(Store::open_in_memory().expect("in-memory store"), Duration::from_secs(1800));
    thread::spawn(move || d.serve(listener));
}

fn lekk(sock: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_lekk"))
        .args(args)
        .env("LEKK_SOCKET", sock)
        .output()
        .expect("run lekk")
}

#[test]
fn list_commands_print_json() {
    let sock = temp_socket("list");
    start_daemon(&sock);

    let agents = lekk(&sock, &["--json", "agent", "list"]);
    assert!(agents.status.success(), "{}", String::from_utf8_lossy(&agents.stderr));
    let v: Value = serde_json::from_slice(&agents.stdout).expect("agent list prints JSON");
    assert_eq!(v["ok"], true);
    assert_eq!(v["agents"], serde_json::json!([]));

    let ws = lekk(&sock, &["--json", "workspace", "list"]);
    assert!(ws.status.success(), "{}", String::from_utf8_lossy(&ws.stderr));
    let v: Value = serde_json::from_slice(&ws.stdout).expect("workspace list prints JSON");
    assert_eq!(v["workspaces"], serde_json::json!([]));
}

#[test]
fn lekk_home_selects_socket_dir() {
    let dir = std::env::temp_dir().join(format!("lekk-home-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    start_daemon(&dir.join("lekk.sock"));

    let out = Command::new(env!("CARGO_BIN_EXE_lekk"))
        .args(["--json", "agent", "list"])
        .env_remove("LEKK_SOCKET")
        .env("LEKK_HOME", &dir)
        .output()
        .expect("run lekk");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).expect("agent list prints JSON");
    assert_eq!(v["agents"], serde_json::json!([]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mcp_tools_list_returns_every_tool() {
    let sock = temp_socket("mcp");
    let mut child = Command::new(env!("CARGO_BIN_EXE_lekk"))
        .arg("mcp")
        .env("LEKK_SOCKET", &sock)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run lekk mcp");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#).unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#).unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list"}}"#).unwrap();
    stdin.flush().unwrap();

    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let init: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(init["id"], 1);
    assert!(init["result"]["capabilities"]["tools"].is_object());

    line.clear();
    stdout.read_line(&mut line).unwrap(); // the notification gets no reply, so this is tools/list
    let list: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(list["id"], 2);
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for want in [
        "workspace_add",
        "workspace_list",
        "agent_spawn",
        "agent_list",
        "agent_get",
        "agent_send",
        "agent_stop",
        "agent_resize",
        "agent_hibernate",
        "agent_resume",
        "agent_keys",
        "events_follow",
        "hook",
    ] {
        assert!(names.contains(&want), "missing {want} in {names:?}");
    }

    drop(stdin);
    assert!(child.wait().unwrap().success());
}
