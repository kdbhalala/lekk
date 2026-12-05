//! `lekk`: thin client of the daemon. Every command is one handler from `ops::TOOLS`.

mod ipc;
mod mcp;
mod ops;

use std::io::{self, Read, Write};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde_json::{json, Value};

#[derive(Parser)]
#[command(name = "lekk", about = "Drive the Lekk daemon: workspaces, agents, events, MCP", arg_required_else_help = true)]
struct Cli {
    /// Print raw JSON instead of text.
    #[arg(long, global = true)]
    json: bool,
    /// Print the agent guide.
    #[arg(long)]
    skill: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Manage workspaces (git worktrees).
    Workspace {
        #[command(subcommand)]
        cmd: WorkspaceCmd,
    },
    /// Manage agents.
    Agent {
        #[command(subcommand)]
        cmd: AgentCmd,
    },
    /// Delegate work and message other agents.
    Task {
        /// Sender ID. Defaults to LEKK_AGENT_ID inside a Lekk agent.
        #[arg(long = "as", global = true)]
        actor: Option<String>,
        #[command(subcommand)]
        cmd: TaskCmd,
    },
    /// List or remove clean, merged worktrees.
    Cleanup {
        #[command(subcommand)]
        cmd: CleanupCmd,
    },
    /// Search all agent chats.
    Search {
        text: String,
        #[arg(long)]
        limit: Option<u32>,
    },
    /// View or update application preferences.
    Settings { #[command(subcommand)] cmd: SettingsCmd },
    /// Saved automations. Settings > Automations schedules them through launchd.
    Automation { #[command(subcommand)] cmd: AutomationCmd },
    /// Read pushed events.
    Events {
        #[command(subcommand)]
        cmd: EventsCmd,
    },
    /// Update agent ID from a hook payload: PAYLOAD (Codex notify), else stdin (Claude Code hooks).
    Hook { id: String, payload: Option<String> },
    /// Run the MCP server over stdio.
    Mcp,
    /// Start the daemon in the background if none runs, then print its socket path.
    Daemon {
        /// Required: the daemon always runs in the background.
        #[arg(long, required = true)]
        detach: bool,
    },
}

#[derive(Subcommand)]
enum AutomationCmd {
    /// Start automation ID now. launchd runs this on the schedule.
    Run { id: String },
}

#[derive(Subcommand)]
enum SettingsCmd {
    Show,
    Set { patch: String },
}

#[derive(Subcommand)]
enum WorkspaceCmd {
    Add {
        #[arg(long)]
        repo: String,
        #[arg(long)]
        path: String,
        #[arg(long)]
        branch: String,
    },
    List,
}

#[derive(Subcommand)]
enum CleanupCmd {
    Preview,
    Run,
}

#[derive(Subcommand)]
enum AgentCmd {
    /// Start an agent. Arguments after `--` run as the command; none runs the agent KIND.
    Spawn {
        #[arg(long)]
        id: String,
        /// Agent kind: claude, codex, agy (Antigravity), shell, or a generic kind such as opencode, copilot or pi.
        #[arg(long, default_value = "claude", conflicts_with = "argv")]
        kind: String,
        #[arg(long, required_unless_present_any = ["repo", "parent"], conflicts_with = "repo")]
        worktree: Option<String>,
        #[arg(long, conflicts_with_all = ["repo", "resume", "argv"])]
        parent: Option<String>,
        #[arg(long, requires="branch",conflicts_with_all=["resume","argv"])]
        repo: Option<String>,
        #[arg(long, requires = "repo")]
        branch: Option<String>,
        #[arg(long)]
        resume: Option<String>,
        #[arg(last = true)]
        argv: Vec<String>,
    },
    List,
    Get {
        id: String,
    },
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
    Commit { id: String, #[arg(short, long)] message: String },
    Push { id: String },
    PrCreate { id: String },
    FilesList { id: String, #[arg(default_value = "")] path: String },
    FileRead { id: String, path: String },
    FileWrite { id: String, path: String, text: String },
    /// Show the latest chat messages.
    Chat {
        id: String,
        #[arg(long, default_value_t = 200)]
        limit: u32,
    },
    /// Send a prompt to agent ID.
    Send { id: String, text: String },
    Stop { id: String },
    /// Send raw keys to agent ID. Names: enter, esc, up, down, left, right, tab, backspace, ctrl-c. Other arguments are literal text.
    Keys {
        id: String,
        #[arg(required = true)]
        keys: Vec<String>,
    },
    /// Remove a stopped agent and its managed worktree.
    Remove {
        id: String,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        delete_branch: bool,
    },
    /// Wait for any of the comma-separated agent statuses.
    Wait {
        id: String,
        #[arg(long, value_delimiter = ',', required = true)]
        status: Vec<String>,
        #[arg(long)]
        timeout_ms: Option<u64>,
    },
    /// Show detected local server ports and whether they are listening.
    Ports { id: String },
    /// Kill an idle resumable agent but keep its worktree and session.
    Hibernate { id: String },
    /// Start a hibernated agent again with its session, in the same worktree.
    Resume { id: String },
    Resize {
        id: String,
        #[arg(long)]
        rows: u16,
        #[arg(long)]
        cols: u16,
    },
}

#[derive(Subcommand)]
enum EventsCmd {
    /// Print events as they arrive. Stop after COUNT events or IDLE_TIMEOUT_MS with none.
    Follow {
        #[arg(long)]
        count: Option<u64>,
        #[arg(long)]
        idle_timeout_ms: Option<u64>,
        /// Print only events of this name, such as task_message.
        #[arg(long)]
        event: Option<String>,
    },
}

#[derive(Subcommand)]
enum TaskCmd {
    /// Start a worker in an existing worktree and return its task ID.
    Start {
        #[arg(long)]
        worktree: String,
        #[arg(long, default_value = "claude")]
        kind: String,
        /// Set by a coordinator's daemon on another machine.
        #[arg(long, hide = true)]
        task_id: Option<String>,
        text: String,
    },
    /// Send a message to an agent by ID or name, or to the other side of a task.
    Send {
        #[arg(long)]
        to: Option<String>,
        #[arg(long = "task")]
        task_id: Option<String>,
        text: String,
    },
    /// Ask your coordinator a question and wait for the answer.
    Ask {
        task_id: String,
        text: String,
        /// Give up waiting after this many milliseconds; the answer then arrives as a prompt.
        #[arg(long, default_value_t = 100_000)]
        wait_ms: u64,
    },
    /// Reply to one message by number.
    Reply { message_id: i64, text: String },
    /// Complete a task as its worker.
    Done { task_id: String, text: String },
    /// List recent tasks and optionally the selected agent's recent messages.
    List {
        #[arg(long)]
        messages: bool,
    },
}

/// Map a parsed command to its tool name and arguments.
fn plan(cmd: Cmd) -> io::Result<(&'static str, Value)> {
    Ok(match cmd {
        Cmd::Task { actor, cmd } => match cmd {
            TaskCmd::Start { worktree, kind, task_id, text } =>
                ("task_start", json!({"id":actor,"worktree":worktree,"kind":kind,"task_id":task_id,"text":text})),
            TaskCmd::Send { to, task_id, text } =>
                ("task_send", json!({"id":actor,"to":to,"task_id":task_id,"text":text})),
            TaskCmd::Ask { task_id, text, wait_ms } =>
                ("task_ask", json!({"id":actor,"task_id":task_id,"wait_ms":wait_ms,"text":text})),
            TaskCmd::Reply { message_id, text } =>
                ("task_reply", json!({"id":actor,"message_id":message_id,"text":text})),
            TaskCmd::Done { task_id, text } =>
                ("task_done", json!({"id":actor,"task_id":task_id,"text":text})),
            TaskCmd::List { messages } =>
                ("task_list", json!({"id":actor,"messages":messages})),
        },
        Cmd::Workspace { cmd } => match cmd {
            WorkspaceCmd::Add { repo, path, branch } => {
                ("workspace_add", json!({"repo": repo, "path": path, "branch": branch}))
            }
            WorkspaceCmd::List => ("workspace_list", json!({})),
        },
        Cmd::Agent { cmd } => match cmd {
            AgentCmd::Spawn {
                id,
                kind,
                repo: Some(repo),
                branch,
                ..
            } => (
                "agent_spawn_worktree",
                json!({"id":id,"repo":repo,"branch":branch,"kind":kind}),
            ),
            AgentCmd::Spawn {
                id,
                kind,
                worktree,
                parent,
                resume,
                argv,
                ..
            } => (
                "agent_spawn",
                json!({"id": id, "worktree": worktree, "parent": parent, "resume": resume, "argv": argv, "kind": kind}),
            ),
            AgentCmd::Diff { id } => ("agent_diff", json!({"id":id})),
            AgentCmd::Stage { id, path } => ("agent_stage", json!({"id":id,"path":path})),
            AgentCmd::Unstage { id, path } => ("agent_unstage", json!({"id":id,"path":path})),
            AgentCmd::Revert { id, path } => ("agent_revert", json!({"id":id,"path":path})),
            AgentCmd::Commit { id, message } => ("agent_commit", json!({"id":id,"message":message})),
            AgentCmd::Push { id } => ("agent_push", json!({"id":id})),
            AgentCmd::PrCreate { id } => ("agent_pr_create", json!({"id":id})),
            AgentCmd::FilesList { id, path } => ("agent_files_list", json!({"id":id,"path":path})),
            AgentCmd::FileRead { id, path } => ("agent_file_read", json!({"id":id,"path":path})),
            AgentCmd::FileWrite { id, path, text } => ("agent_file_write", json!({"id":id,"path":path,"text":text})),
            AgentCmd::List => ("agent_list", json!({})),
            AgentCmd::Chat { id, limit } => ("agent_chat", json!({"id":id,"limit":limit})),
            AgentCmd::Get { id } => ("agent_get", json!({"id": id})),
            AgentCmd::Send { id, text } => ("agent_send", json!({"id": id, "text": text})),
            AgentCmd::Stop { id } => ("agent_stop", json!({"id": id})),
            AgentCmd::Keys { id, keys } => ("agent_keys", json!({"id": id, "keys": keys})),
            AgentCmd::Remove { id, force, delete_branch } => (
                "agent_remove", json!({"id": id, "force": force, "delete_branch": delete_branch}),
            ),
            AgentCmd::Wait { id, status, timeout_ms } => (
                "agent_wait", json!({"id": id, "status": status, "timeout_ms": timeout_ms}),
            ),
            AgentCmd::Ports { id } => ("agent_ports", json!({"id": id})),
            AgentCmd::Hibernate { id } => ("agent_hibernate", json!({"id": id})),
            AgentCmd::Resume { id } => ("agent_resume", json!({"id": id})),
            AgentCmd::Resize { id, rows, cols } => {
                ("agent_resize", json!({"id": id, "rows": rows, "cols": cols}))
            }
        },
        Cmd::Cleanup { cmd: CleanupCmd::Preview } => ("cleanup_preview", json!({})),
        Cmd::Cleanup { cmd: CleanupCmd::Run } => ("cleanup_run", json!({})),
        Cmd::Search { text, limit } => ("search", json!({"query": text, "limit": limit})),
        Cmd::Settings { cmd: SettingsCmd::Show } => ("settings_get", json!({})),
        Cmd::Settings { cmd: SettingsCmd::Set { patch } } => {
            ("settings_set", json!({"patch":serde_json::from_str::<Value>(&patch)?}))
        }
        Cmd::Automation { cmd: AutomationCmd::Run { id } } => ("automation_run", json!({"id": id})),
        Cmd::Events { cmd: EventsCmd::Follow { count, idle_timeout_ms, event } } => {
            ("events_follow", json!({"count": count, "idle_timeout_ms": idle_timeout_ms, "event": event}))
        }
        Cmd::Hook { id, payload } => {
            let payload = match payload {
                Some(p) => p,
                None => {
                    let mut p = String::new();
                    io::stdin().read_to_string(&mut p)?;
                    p
                }
            };
            ("hook", json!({"id": id, "payload": payload}))
        }
        Cmd::Mcp | Cmd::Daemon { .. } => unreachable!("handled before planning"),
    })
}

fn print_event(json_out: bool, ev: &Value) {
    let mut out = io::stdout().lock();
    if json_out {
        let _ = writeln!(out, "{ev}");
    } else if ev["event"] == "output" {
        let _ = write!(out, "{}", ev["data"].as_str().unwrap_or(""));
    } else {
        let _ = write!(out, "[{}] {}", ev["event"].as_str().unwrap_or("?"), ev["agent_id"].as_str().unwrap_or(""));
        if let Some(m) = ev["message"].as_str() {
            let _ = write!(out, ": {m}");
        }
        let _ = writeln!(out);
    }
    let _ = out.flush();
}

fn terminal_text(text: &str, keep_layout: bool) -> String {
    let mut output = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() && !(keep_layout && matches!(ch, '\n' | '\t')) {
            output.extend(ch.escape_default());
        } else {
            output.push(ch);
        }
    }
    output
}

/// Tasks and messages, one per line, with agents named by title and kind.
fn task_list_text(v: &Value) -> String {
    let s = |v: &Value| terminal_text(v.as_str().unwrap_or_default(), false);
    let mut out = String::new();
    for t in v["tasks"].as_array().into_iter().flatten() {
        let last = if t["last"].is_string() { &t["last"] } else { &t["text"] };
        out += &format!("{}  {}  {} -> {}: {}\n", s(&t["task_id"]), s(&t["status"]),
            s(&t["coordinator_name"]), s(&t["worker_name"]), s(last).replace("\\n", " "));
    }
    for m in v["messages"].as_array().into_iter().flatten() {
        out += &format!("#{} {} {} -> {}: {}\n", m["message_id"], s(&m["kind"]),
            s(&m["from_name"]), s(&m["to_name"]), s(&m["text"]).replace("\\n", " "));
    }
    if out.is_empty() { "No tasks.\n".into() } else { out }
}

fn print_result(tool: &str, json_out: bool, v: &Value) {
    if json_out {
        println!("{v}");
        return;
    }
    match tool {
        "task_start" => println!("{}", v["task_id"].as_str().unwrap_or_default()),
        "task_ask" => match v["answer"]["text"].as_str() {
            Some(answer) => println!("{answer}"),
            None => println!("No answer yet. It arrives as a prompt (message {}).", v["message_id"]),
        },
        "task_done" => println!("Reported done. Your coordinator gets it when idle."),
        "task_send" | "task_reply" => println!("Sent message {}. It arrives when the recipient is idle.", v["message_id"]),
        "task_list" => print!("{}", task_list_text(v)),
        "settings_get" | "settings_set" => println!("{}", v["settings"]),
        "automation_run" => println!("{}", v["agent"].as_str().unwrap_or_default()),
        "agent_file_read" => print!("{}", v["text"].as_str().unwrap_or_default()),
        "agent_files_list" => println!("{}", v["entries"]),
        "agent_commit" | "agent_push" | "agent_pr_create" => println!("{}", v["output"].as_str().unwrap_or_default()),
        "agent_spawn_worktree" => println!("{}", v["worktree"].as_str().unwrap_or("")),
        "agent_diff" => {
            for f in v["files"].as_array().into_iter().flatten() {
                println!(
                    "{} {} (+{} -{}){}",
                    terminal_text(f["status"].as_str().unwrap_or(""), false),
                    terminal_text(f["path"].as_str().unwrap_or(""), false),
                    f["additions"],
                    f["deletions"],
                    if f["staged"] == true { " [staged]" } else { "" }
                );
                print!("{}", terminal_text(f["patch"].as_str().unwrap_or(""), true));
            }
        }
        "agent_wait" => println!("{}", v["status"].as_str().unwrap_or("")),
        "agent_ports" => {
            for p in v["ports"].as_array().into_iter().flatten() {
                println!("{}\t{}", p["port"], if p["listening"] == true { "listening" } else { "closed" });
            }
        }
        "cleanup_preview" => {
            for a in v["agents"].as_array().into_iter().flatten() {
                println!("{}\t{}\t{}", a["id"], a["branch"], a["reason"]);
            }
        }
        "cleanup_run" => {
            for id in v["removed"].as_array().into_iter().flatten() {
                println!("{}", id.as_str().map(|s| terminal_text(s, false)).unwrap_or_default());
            }
        }
        "search" => {
            for hit in v["hits"].as_array().into_iter().flatten() {
                println!("{}:{} {} {}", hit["agent_id"], hit["seq"], hit["role"],
                    terminal_text(hit["snippet"].as_str().unwrap_or(""), false));
            }
        }
        "agent_chat" => {
            for m in v["messages"].as_array().into_iter().flatten().filter(|m| m["kind"] != "model") {
                println!(
                    "{} {} {}{}",
                    terminal_text(m["role"].as_str().unwrap_or(""), false),
                    terminal_text(m["kind"].as_str().unwrap_or(""), false),
                    m["tool"]
                        .as_str()
                        .map(|s| format!("{} ", terminal_text(s, false)))
                        .unwrap_or_default(),
                    terminal_text(m["text"].as_str().unwrap_or(""), false)
                );
            }
        }
        "agent_list" => {
            for a in v["agents"].as_array().into_iter().flatten() {
                println!(
                    "{}\t{}\t{}\t{}\t{}\t{}",
                    a["id"],
                    a["kind"],
                    a["status"],
                    terminal_text(a["title"].as_str().unwrap_or(""), false),
                    terminal_text(a["branch"].as_str().unwrap_or(""), false),
                    a["worktree"]
                );
            }
        }
        "workspace_list" => {
            for w in v["workspaces"].as_array().into_iter().flatten() {
                println!("{}\t{}\t{}", w["repo_path"], w["branch"], w["worktree_path"]);
            }
        }
        "agent_get" if !v["agent"].is_null() => {
            let a = &v["agent"];
            println!("{}\t{}\t{}\t{}", a["id"], a["kind"], a["status"], a["worktree"]);
        }
        _ => {}
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.skill {
        print!("{}", include_str!("agent-guide.txt"));
        return ExitCode::SUCCESS;
    }
    let Some(cmd) = cli.cmd else { return fail("select a command or pass --skill") };
    let sock = match ipc::socket_path() {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    if let Cmd::Daemon { .. } = cmd {
        // A remote UI reads this line to forward the socket over ssh.
        return match ipc::Ipc::connect_or_start(&sock, true) {
            Ok(_) => {
                println!("{}", sock.display());
                ExitCode::SUCCESS
            }
            Err(e) => fail(&e),
        };
    }
    if let Cmd::Mcp = cmd {
        return match mcp::serve(&sock) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(&e.to_string()),
        };
    }
    let (name, args) = match plan(cmd) {
        Ok(p) => p,
        Err(e) => return fail(&e.to_string()),
    };
    let tool = ops::find(name).expect("plan() names only registered tools");
    let json_out = cli.json;
    match (tool.run)(&sock, args, &mut |ev| print_event(json_out, ev)) {
        Ok(Value::Null) => ExitCode::SUCCESS,
        Ok(v) => {
            print_result(name, json_out, &v);
            ExitCode::SUCCESS
        }
        Err(e) => fail(&e),
    }
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("lekk: {msg}");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::{task_list_text, terminal_text};

    #[test]
    fn task_list_names_agents_and_keeps_ids_for_tasks() {
        let v = serde_json::json!({"tasks":[{"task_id":"task-1","status":"done","coordinator_name":"Boss (Claude)",
            "worker_name":"Fix parser (Codex)","text":"Fix","last":"fixed\nall"}],
            "messages":[{"message_id":4,"kind":"done","from_name":"Fix parser (Codex)","to_name":"Boss (Claude)","text":"fixed"}]});
        assert_eq!(task_list_text(&v), "task-1  done  Boss (Claude) -> Fix parser (Codex): fixed all\n\
            #4 done Fix parser (Codex) -> Boss (Claude): fixed\n");
        assert_eq!(task_list_text(&serde_json::json!({"tasks":[]})), "No tasks.\n");
    }

    #[test]
    fn escapes_controls_and_preserves_patch_layout() {
        let input = "é\t+\n\r\x1b[2J\u{9b}";
        assert_eq!(terminal_text(input, false), r"é\t+\n\r\u{1b}[2J\u{9b}");
        assert_eq!(terminal_text(input, true), "é\t+\n\\r\\u{1b}[2J\\u{9b}");
    }
}
