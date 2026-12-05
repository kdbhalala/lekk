//! The one handler per daemon feature. The CLI and the MCP server both call `TOOLS`.

use std::io;
use std::path::Path;
use std::time::Duration;

use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};

use crate::ipc::Ipc;

/// Pushes each event line to the caller. Only `events_follow` uses it.
pub type Emit<'a> = &'a mut dyn FnMut(&Value);
pub type Run = fn(&Path, Value, Emit) -> Result<Value, String>;

pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON Schema of the arguments.
    pub schema: &'static str,
    pub run: Run,
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "task_start",
        description: "Start a coding agent with a task in an existing worktree. id defaults to LEKK_AGENT_ID.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"worktree":{"type":"string"},"kind":{"type":"string"},"text":{"type":"string"}},"required":["worktree","kind","text"]}"#,
        run: |sock, args, _| task_call(sock, "task_start", args),
    },
    Tool {
        name: "task_send",
        description: "Send a message to an agent by ID or name, or to the other agent of task_id. The recipient gets it as a prompt when idle.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"to":{"type":"string"},"task_id":{"type":"string"},"text":{"type":"string"}},"required":["text"]}"#,
        run: |sock, args, _| task_call(sock, "task_send", args),
    },
    Tool {
        name: "task_ask",
        description: "Ask your coordinator a question about task_id and wait up to wait_ms for the answer.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"task_id":{"type":"string"},"wait_ms":{"type":"integer","minimum":1,"maximum":600000},"text":{"type":"string"}},"required":["task_id","text"]}"#,
        run: |sock, mut args, _| {
            if args.is_object() {
                args["ask"] = json!(true);
                if args["wait_ms"].is_null() {
                    args["wait_ms"] = json!(100_000);
                }
            }
            task_call(sock, "task_send", args)
        },
    },
    Tool {
        name: "task_reply",
        description: "Reply to a message as its recipient.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"message_id":{"type":"integer"},"text":{"type":"string"}},"required":["message_id","text"]}"#,
        run: |sock, args, _| task_call(sock, "task_reply", args),
    },
    Tool {
        name: "task_done",
        description: "Complete your assigned task with a short result. Your coordinator receives the report.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"task_id":{"type":"string"},"text":{"type":"string"}},"required":["task_id","text"]}"#,
        run: |sock, args, _| task_call(sock, "task_done", args),
    },
    Tool {
        name: "task_list",
        description: "List recent tasks and optionally the selected agent's messages.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"messages":{"type":"boolean"}}}"#,
        run: |sock, args, _| task_call(sock, "task_list", args),
    },
    Tool {
        name: "settings_get",
        description: "Read application preferences.",
        schema: r#"{"type":"object","properties":{}}"#,
        run: |sock, _, _| call(sock, json!({"cmd":"settings_get"})),
    },
    Tool {
        name: "settings_set",
        description: "Update application preferences.",
        schema: r#"{"type":"object","properties":{"patch":{"type":"object","properties":{"theme":{"enum":["dark","light","system"]},"default_kind":{"type":"string"},"default_repo":{"type":"string"},"terminal_font_size":{"type":"integer","minimum":8,"maximum":28},"alert_sound":{"type":"boolean"}}}},"required":["patch"]}"#,
        run: |sock, args, _| call(sock, json!({"cmd":"settings_set","patch":args["patch"]})),
    },
    Tool {
        name: "automation_run",
        description: "Start a saved automation now: a new agent with its prompt in its worktree.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        run: |sock, args, _| call(sock, json!({"cmd":"automation_run","id":args["id"]})),
    },
    Tool {
        name: "agent_files_list",
        description: "List one directory in the agent worktree.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"path":{"type":"string"}},"required":["id"]}"#,
        run: |sock, mut args, _| {
            args["cmd"] = json!("files_list");
            call(sock, args)
        },
    },
    Tool {
        name: "agent_file_read",
        description: "Read a UTF-8 file in an agent worktree.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"path":{"type":"string"}},"required":["id","path"]}"#,
        run: |sock, mut args, _| {
            args["cmd"] = json!("file_read");
            call(sock, args)
        },
    },
    Tool {
        name: "agent_file_write",
        description: "Save a UTF-8 file in an agent worktree.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"path":{"type":"string"},"text":{"type":"string"}},"required":["id","path","text"]}"#,
        run: |sock, mut args, _| {
            args["cmd"] = json!("file_write");
            call(sock, args)
        },
    },
    Tool {
        name: "agent_commit",
        description: "Commit staged changes, or stage all changes and commit.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"message":{"type":"string"}},"required":["id","message"]}"#,
        run: |sock, mut args, _| {
            args["cmd"] = json!("commit");
            call(sock, args)
        },
    },
    Tool {
        name: "agent_push",
        description: "Push the current branch and set its upstream if needed.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        run: |sock, mut args, _| {
            args["cmd"] = json!("push");
            call(sock, args)
        },
    },
    Tool {
        name: "agent_pr_create",
        description: "Create a GitHub pull request with gh.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        run: |sock, mut args, _| {
            args["cmd"] = json!("pr_create");
            call(sock, args)
        },
    },
    Tool {
        name: "agent_remove",
        description: "Remove a stopped agent and its managed worktree.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"force":{"type":"boolean"},"delete_branch":{"type":"boolean"}},"required":["id"]}"#,
        run: |sock, mut args, _| {
            args["cmd"] = json!("worktree_remove");
            call(sock, args)
        },
    },
    Tool {
        name: "cleanup_preview",
        description: "List stopped agents with clean and merged worktrees.",
        schema: r#"{"type":"object","properties":{}}"#,
        run: |sock, mut args, _| {
            args["cmd"] = json!("cleanup_preview");
            call(sock, args)
        },
    },
    Tool {
        name: "cleanup_run",
        description: "Remove stopped agents with clean and merged worktrees.",
        schema: r#"{"type":"object","properties":{}}"#,
        run: |sock, mut args, _| {
            args["cmd"] = json!("cleanup_run");
            call(sock, args)
        },
    },
    Tool {
        name: "search",
        description: "Search agent chat messages for a case-insensitive substring.",
        schema: r#"{"type":"object","properties":{"query":{"type":"string"},"limit":{"type":"integer","minimum":0,"maximum":4294967295,"default":50}},"required":["query"]}"#,
        run: |sock, mut args, _| {
            args["cmd"] = json!("search");
            call(sock, args)
        },
    },
    Tool {
        name: "agent_wait",
        description: "Wait for an agent to reach any of the requested statuses.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"status":{"type":"array","items":{"type":"string","enum":["idle","waiting","running","done","failed","hibernated"]},"minItems":1},"timeout_ms":{"type":"integer","minimum":0,"default":600000}},"required":["id","status"]}"#,
        run: |sock, mut args, _| {
            args["cmd"] = json!("wait");
            call(sock, args)
        },
    },
    Tool {
        name: "agent_ports",
        description: "Show local ports detected in an agent's terminal and check which are listening.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        run: |sock, mut args, _| {
            args["cmd"] = json!("ports");
            call(sock, args)
        },
    },
    Tool {
        name: "agent_diff",
        description: "Show each changed file and its patch.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        run: |sock, args, _| call(sock, json!({"cmd":"diff","id":args["id"]})),
    },
    Tool {
        name: "agent_stage",
        description: "Stage one changed file.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"path":{"type":"string"}},"required":["id","path"]}"#,
        run: |sock, args, _| call(sock, json!({"cmd":"stage","id":args["id"],"path":args["path"]})),
    },
    Tool {
        name: "agent_unstage",
        description: "Unstage one changed file.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"path":{"type":"string"}},"required":["id","path"]}"#,
        run: |sock, args, _| call(sock, json!({"cmd":"unstage","id":args["id"],"path":args["path"]})),
    },
    Tool {
        name: "agent_revert",
        description: "Discard changes to one file after the agent stops.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"path":{"type":"string"}},"required":["id","path"]}"#,
        run: |sock, args, _| call(sock, json!({"cmd":"revert","id":args["id"],"path":args["path"]})),
    },
    Tool {
        name: "agent_spawn_worktree",
        description: "Create a branch and worktree, then start an agent there. kind is claude (default), codex or agy.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"repo":{"type":"string"},"branch":{"type":"string"},"kind":{"type":"string","enum":["claude","codex","agy","shell"]},"rows":{"type":"integer","minimum":0,"maximum":65535},"cols":{"type":"integer","minimum":0,"maximum":65535}},"required":["id","repo","branch"]}"#,
        run: |sock, mut args, _| {
            args["repo"] = json!(abs(args["repo"].as_str().ok_or("missing repo")?)?);
            args["cmd"] = json!("spawn_worktree");
            call(sock, args)
        },
    },
    Tool {
        name: "agent_chat",
        description: "Read the latest structured chat messages.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"limit":{"type":"integer","minimum":0,"maximum":4294967295,"default":200}},"required":["id"]}"#,
        run: |sock, args, _| call(sock, json!({"cmd": "chat", "id": args["id"], "limit": args["limit"]})),
    },
    Tool {
        name: "workspace_add",
        description: "Register a git worktree of a repo as a workspace.",
        schema: r#"{"type":"object","properties":{"repo":{"type":"string"},"path":{"type":"string"},"branch":{"type":"string"}},"required":["repo","path","branch"]}"#,
        run: workspace_add,
    },
    Tool {
        name: "workspace_list",
        description: "List registered workspaces.",
        schema: r#"{"type":"object","properties":{}}"#,
        run: workspace_list,
    },
    Tool {
        name: "agent_spawn",
        description: "Start an agent in a worktree. Empty argv runs kind: claude (default), codex agy or shell; a shell can inherit a parent agent's worktree. Resume takes its session id.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"worktree":{"type":"string"},"parent":{"type":"string"},"kind":{"type":"string","enum":["claude","codex","agy","shell"]},"argv":{"type":"array","items":{"type":"string"}},"resume":{"type":"string"}},"required":["id"],"anyOf":[{"required":["worktree"]},{"required":["parent"]}]}"#,
        run: agent_spawn,
    },
    Tool {
        name: "agent_list",
        description: "List agents with id, kind, status, title, branch and worktree.",
        schema: r#"{"type":"object","properties":{}}"#,
        run: agent_list,
    },
    Tool {
        name: "agent_get",
        description: "Show one agent.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        run: agent_get,
    },
    Tool {
        name: "agent_send",
        description: "Send a prompt to a running agent.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"text":{"type":"string"}},"required":["id","text"]}"#,
        run: agent_send,
    },
    Tool {
        name: "agent_stop",
        description: "Kill a running agent.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        run: agent_stop,
    },
    Tool {
        name: "agent_resize",
        description: "Resize an agent's terminal.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"rows":{"type":"integer"},"cols":{"type":"integer"}},"required":["id","rows","cols"]}"#,
        run: agent_resize,
    },
    Tool {
        name: "agent_hibernate",
        description: "Kill a resumable agent and keep its worktree and session for agent_resume. Refused when its kind cannot resume.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        run: agent_hibernate,
    },
    Tool {
        name: "agent_resume",
        description: "Start a hibernated agent again in its worktree with its session (claude --resume).",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        run: agent_resume,
    },
    Tool {
        name: "agent_keys",
        description: "Send raw keys to an agent, for menus such as the folder trust prompt. Names: enter, esc, up, down, left, right, tab, backspace, ctrl-c. Any other key is literal text.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"keys":{"type":"array","items":{"type":"string"}}},"required":["id","keys"]}"#,
        run: agent_keys,
    },
    Tool {
        name: "events_follow",
        description: "Read pushed events. Returns after count events, or after idle_timeout_ms with no event.",
        schema: r#"{"type":"object","properties":{"count":{"type":"integer"},"idle_timeout_ms":{"type":"integer"},"event":{"type":"string"}}}"#,
        run: events_follow,
    },
    Tool {
        name: "hook",
        description: "Pass a hook payload (JSON text: a Claude Code hook or Codex notify) for an agent, to update its status.",
        schema: r#"{"type":"object","properties":{"id":{"type":"string"},"payload":{"type":"string"}},"required":["id","payload"]}"#,
        run: hook,
    },
];

pub fn find(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.name == name)
}

fn from<T: DeserializeOwned>(args: Value) -> Result<T, String> {
    serde_json::from_value(args).map_err(|e| format!("bad arguments: {e}"))
}

/// Paths go to the daemon, which runs in another directory, so make them absolute here.
fn abs(p: &str) -> Result<String, String> {
    std::path::absolute(p)
        .map_err(|e| format!("{p}: {e}"))?
        .into_os_string()
        .into_string()
        .map_err(|_| format!("{p}: path is not UTF-8"))
}

fn task_call(sock: &Path, cmd: &str, mut args: Value) -> Result<Value, String> {
    if !args.is_object() {
        return Err("expected task arguments".into());
    }
    if args["id"].is_null() {
        args["id"] = json!(std::env::var("LEKK_AGENT_ID").ok());
    }
    if args["id"].is_null() && cmd != "task_list" {
        return Err("set the agent id with --as or run inside a Lekk agent".into());
    }
    args["cmd"] = json!(cmd);
    call(sock, args)
}

fn call(sock: &Path, req: Value) -> Result<Value, String> {
    Ipc::connect_or_start(sock, false)?.request(&req)
}

#[derive(Deserialize)]
struct WorkspaceAdd {
    repo: String,
    path: String,
    branch: String,
}

fn workspace_add(sock: &Path, args: Value, _: Emit) -> Result<Value, String> {
    let a: WorkspaceAdd = from(args)?;
    call(
        sock,
        json!({"cmd": "workspace_add", "repo": abs(&a.repo)?, "path": abs(&a.path)?, "branch": a.branch}),
    )
}

fn workspace_list(sock: &Path, _: Value, _: Emit) -> Result<Value, String> {
    call(sock, json!({"cmd": "workspace_list"}))
}

#[derive(Deserialize)]
struct Spawn {
    id: String,
    worktree: Option<String>,
    parent: Option<String>,
    #[serde(default)]
    argv: Vec<String>,
    resume: Option<String>,
    kind: Option<String>,
}

fn agent_spawn(sock: &Path, args: Value, _: Emit) -> Result<Value, String> {
    let a: Spawn = from(args)?;
    if a.worktree.is_none() && a.parent.is_none() {
        return Err("missing worktree or parent".into());
    }
    call(
        sock,
        json!({"cmd": "spawn", "id": a.id, "worktree": a.worktree.as_deref().map(abs).transpose()?, "parent": a.parent, "argv": a.argv, "resume": a.resume, "kind": a.kind}),
    )
}

fn agent_list(sock: &Path, _: Value, _: Emit) -> Result<Value, String> {
    call(sock, json!({"cmd": "list"}))
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

fn agent_get(sock: &Path, args: Value, _: Emit) -> Result<Value, String> {
    let a: Id = from(args)?;
    call(sock, json!({"cmd": "get", "id": a.id}))
}

#[derive(Deserialize)]
struct Send {
    id: String,
    text: String,
}

fn agent_send(sock: &Path, args: Value, _: Emit) -> Result<Value, String> {
    let a: Send = from(args)?;
    call(sock, json!({"cmd": "prompt", "id": a.id, "text": a.text}))
}

fn agent_stop(sock: &Path, args: Value, _: Emit) -> Result<Value, String> {
    let a: Id = from(args)?;
    call(sock, json!({"cmd": "kill", "id": a.id}))
}

fn agent_hibernate(sock: &Path, args: Value, _: Emit) -> Result<Value, String> {
    let a: Id = from(args)?;
    call(sock, json!({"cmd": "hibernate", "id": a.id}))
}

fn agent_resume(sock: &Path, args: Value, _: Emit) -> Result<Value, String> {
    let a: Id = from(args)?;
    call(sock, json!({"cmd": "resume", "id": a.id}))
}

/// Bytes for one key argument: a key name, or literal text.
pub fn key_bytes(key: &str) -> &str {
    match key {
        "enter" => "\r",
        "esc" => "\x1b",
        "up" => "\x1b[A",
        "down" => "\x1b[B",
        "right" => "\x1b[C",
        "left" => "\x1b[D",
        "tab" => "\t",
        "backspace" => "\x7f",
        "ctrl-c" => "\x03",
        text => text,
    }
}

fn keys_data(keys: &[String]) -> String {
    keys.iter().map(|k| key_bytes(k)).collect()
}

#[derive(Deserialize)]
struct Keys {
    id: String,
    keys: Vec<String>,
}

fn agent_keys(sock: &Path, args: Value, _: Emit) -> Result<Value, String> {
    let a: Keys = from(args)?;
    call(sock, json!({"cmd": "input", "id": a.id, "data": keys_data(&a.keys)}))
}

#[derive(Deserialize)]
struct Resize {
    id: String,
    rows: u16,
    cols: u16,
}

fn agent_resize(sock: &Path, args: Value, _: Emit) -> Result<Value, String> {
    let a: Resize = from(args)?;
    call(sock, json!({"cmd": "resize", "id": a.id, "rows": a.rows, "cols": a.cols}))
}

#[derive(Deserialize)]
struct Follow {
    count: Option<u64>,
    idle_timeout_ms: Option<u64>,
    event: Option<String>,
}

/// Streams events through `emit` and returns `null`.
fn events_follow(sock: &Path, args: Value, emit: Emit) -> Result<Value, String> {
    let a: Follow = from(args)?;
    let mut ipc = Ipc::connect_or_start(sock, false)?;
    ipc.request(&json!({"cmd": "subscribe"}))?;
    if let Some(ms) = a.idle_timeout_ms {
        ipc.set_idle_timeout(Duration::from_millis(ms)).map_err(|e| e.to_string())?;
    }
    let mut seen = 0;
    while a.count.is_none_or(|n| seen < n) {
        match ipc.next_line() {
            Ok(Some(ev)) if a.event.as_ref().is_none_or(|name| ev["event"] == name.as_str()) => {
                emit(&ev);
                seen += 1;
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => break,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(Value::Null)
}

#[derive(Deserialize)]
struct Hook {
    id: String,
    payload: String,
}

fn hook(sock: &Path, args: Value, _: Emit) -> Result<Value, String> {
    let a: Hook = from(args)?;
    call(sock, json!({"cmd": "hook", "id": a.id, "payload": a.payload}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_are_unique_and_schemas_parse() {
        let mut names: Vec<_> = TOOLS.iter().map(|t| t.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), TOOLS.len());
        for t in TOOLS {
            serde_json::from_str::<Value>(t.schema).unwrap_or_else(|e| panic!("{}: {e}", t.name));
        }
    }

    #[test]
    fn key_names_map_to_bytes() {
        assert_eq!(key_bytes("enter"), "\r");
        assert_eq!(key_bytes("down"), "\x1b[B");
        assert_eq!(key_bytes("esc"), "\x1b");
        assert_eq!(key_bytes("ctrl-c"), "\x03");
        assert_eq!(key_bytes("yes"), "yes");
        let keys: Vec<String> = ["down", "enter", "y"].iter().map(|s| s.to_string()).collect();
        assert_eq!(keys_data(&keys), "\x1b[B\ry");
    }

    #[test]
    fn bad_arguments_are_reported_not_sent() {
        let sock = Path::new("/nonexistent/lekk.sock");
        let err = (find("agent_spawn").unwrap().run)(sock, json!({"id": 1}), &mut |_| {}).unwrap_err();
        assert!(err.starts_with("bad arguments"), "{err}");
    }
}
