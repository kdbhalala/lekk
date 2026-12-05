//! Daemon wire format and diff line classes. Pure functions, no IO.

use std::ffi::OsString;
use std::path::PathBuf;

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub seq: u64,
    pub user: bool,
    pub text: String,
    pub kind: MessageKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageKind {
    Text,
    Model,
    Tool(String),
    Result,
}

pub fn messages(v: &Value) -> Vec<Message> {
    v["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            Some(Message {
                seq: m["seq"].as_u64()?,
                user: match m["role"].as_str()? {
                    "user" => true,
                    "assistant" => false,
                    _ => return None,
                },
                text: m["text"].as_str()?.into(),
                kind: match m["kind"].as_str()? {
                    "text" => MessageKind::Text,
                    "model" => MessageKind::Model,
                    "tool_use" => MessageKind::Tool(m["tool"].as_str()?.into()),
                    "tool_result" if m["text"].as_str()?.trim().is_empty() => return None,
                    "tool_result" => MessageKind::Result,
                    _ => return None,
                },
            })
        })
        .collect()
}

pub fn merge(chat: &mut Vec<Message>, incoming: Vec<Message>, watermark: u64) {
    for message in incoming.into_iter().filter(|m| m.seq > watermark) {
        if let Err(index) = chat.binary_search_by_key(&message.seq, |m| m.seq) {
            chat.insert(index, message);
        }
    }
}

#[test]
fn drops_empty_tool_results() {
    let v = serde_json::json!({"messages":[
        {"seq":1,"role":"user","kind":"tool_result","text":" \n"},
        {"seq":2,"role":"user","kind":"tool_result","text":"ok"}
    ]});
    assert_eq!(messages(&v).iter().map(|m| m.seq).collect::<Vec<_>>(), [2]);
}

#[test]
fn history_overlaps_pushes() {
    let line = r#"{"event":"chat","agent_id":"a","messages":[{"seq":3,"role":"assistant","kind":"tool_use","tool":"Bash","text":"echo hello"},{"seq":2,"role":"user","kind":"text","text":"hi"}]}"#;
    let Some(Push::Chat { messages, .. }) = parse_push(line) else {
        panic!()
    };
    assert_eq!(messages[0].kind, MessageKind::Tool("Bash".into()));
    let mut history = vec![messages[1].clone()];
    merge(&mut history, messages.clone(), 2);
    merge(&mut history, messages, 2);
    assert_eq!(history.iter().map(|m| m.seq).collect::<Vec<_>>(), [2, 3]);
}

/// A pushed daemon event. Replies to requests are not events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Push {
    Settings(Value),
    /// `seq` counts chunks per agent from 1. 0 means the daemon sent none.
    Output {
        agent_id: String,
        seq: u64,
        data: String,
    },
    Chat {
        agent_id: String,
        messages: Vec<Message>,
        snapshot: bool,
    },
    Removed {
        agent_id: String,
    },
    AgentDone {
        agent_id: String,
    },
    PaneIdle {
        agent_id: String,
    },
    DiffReady {
        agent_id: String,
    },
    Hibernated {
        agent_id: String,
    },
    Resumed {
        agent_id: String,
    },
    Error {
        agent_id: String,
        message: String,
    },
    /// A status or title change with the full agent row.
    Status {
        agent: Box<crate::agents::AgentRow>,
    },
    /// A task or task message changed: the task list is reloaded.
    Tasks,
    /// An event this client does not know, such as a newer status change. The list is reloaded.
    Changed {
        agent_id: String,
    },
}

/// Parse one pushed line. Returns None for replies and lines with no agent.
pub fn parse_push(line: &str) -> Option<Push> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v["event"] == "settings_changed" {
        return Some(Push::Settings(v["settings"].clone()));
    }
    let agent_id = v.get("agent_id")?.as_str()?.to_string();
    Some(match v.get("event")?.as_str()? {
        "chat" => Push::Chat {
            agent_id,
            messages: messages(&v),
            snapshot: v["snapshot"].as_bool().unwrap_or(false),
        },
        "output" => Push::Output {
            agent_id,
            seq: v["seq"].as_u64().unwrap_or(0),
            data: v.get("data")?.as_str()?.to_string(),
        },
        "agent_status" => Push::Status {
            agent: Box::new(crate::agents::parse_agent(v.get("agent")?)?),
        },
        "agent_removed" => Push::Removed { agent_id },
        "task_message" | "tasks_changed" | "task_delivered" => Push::Tasks,
        "agent_done" => Push::AgentDone { agent_id },
        "pane_idle" => Push::PaneIdle { agent_id },
        "diff_ready" => Push::DiffReady { agent_id },
        "agent_hibernated" => Push::Hibernated { agent_id },
        "agent_resumed" => Push::Resumed { agent_id },
        "error" => Push::Error {
            agent_id,
            message: v.get("message")?.as_str()?.to_string(),
        },
        _ => Push::Changed { agent_id },
    })
}

/// Same precedence as the CLI: LEKK_SOCKET, LEKK_HOME, XDG_RUNTIME_DIR, then HOME.
pub fn socket_path(
    lekk_socket: Option<OsString>,
    lekk_home: Option<OsString>,
    xdg_runtime: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    if let Some(socket) = lekk_socket {
        return Some(PathBuf::from(socket));
    }
    if let Some(dir) = lekk_home.filter(|h| !h.is_empty()) {
        return Some(PathBuf::from(dir).join("lekk.sock"));
    }
    let base = match xdg_runtime {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(home.filter(|h| !h.is_empty())?).join("Library/Caches"),
    };
    Some(base.join("lekk/lekk.sock"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Header,
    Hunk,
    Add,
    Del,
    Context,
}

#[derive(Debug, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    pub status: String,
    pub staged: bool,
    pub additions: u32,
    pub deletions: u32,
    pub patch: String,
}

pub fn parse_diff_reply(reply: &Value) -> Option<Vec<FileDiff>> {
    reply["files"]
        .as_array()?
        .iter()
        .map(|file| {
            let status = file["status"].as_str()?;
            if !matches!(
                status,
                "modified" | "added" | "deleted" | "renamed" | "untracked" | "conflict"
            ) {
                return None;
            }
            Some(FileDiff {
                path: file["path"].as_str()?.into(),
                status: status.into(),
                staged: file["staged"].as_bool()?,
                additions: file["additions"].as_u64()?.try_into().ok()?,
                deletions: file["deletions"].as_u64()?.try_into().ok()?,
                patch: file["patch"].as_str()?.into(),
            })
        })
        .collect()
}

/// Classify patch lines without mistaking changed text for file headers.
pub fn patch_lines(patch: &str) -> impl Iterator<Item = (DiffKind, &str)> {
    patch.lines().scan(false, |in_hunk, line| {
        let kind = if line.starts_with("diff ") {
            *in_hunk = false;
            DiffKind::Header
        } else if line.starts_with("@@") {
            *in_hunk = true;
            DiffKind::Hunk
        } else if *in_hunk {
            match line.as_bytes().first() {
                Some(b'+') => DiffKind::Add,
                Some(b'-') => DiffKind::Del,
                _ => DiffKind::Context,
            }
        } else {
            DiffKind::Header
        };
        Some((kind, line))
    })
}

/// The branch typed for a new worktree agent. Empty means a plain agent; inner whitespace is refused.
pub fn branch_name(input: &str) -> Result<Option<&str>, String> {
    let name = input.trim();
    if name.is_empty() {
        Ok(None)
    } else if name.contains(char::is_whitespace) {
        Err(format!("Branch name {name:?} has a space"))
    } else {
        Ok(Some(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_names_are_trimmed_and_spaces_refused() {
        assert_eq!(branch_name("  "), Ok(None));
        assert_eq!(branch_name(" feat/x-1 \n"), Ok(Some("feat/x-1")));
        assert!(branch_name("feat-\u{a0}hello").is_err());
        assert!(branch_name("feat hello").is_err());
    }

    #[test]
    fn parses_pushed_events_and_skips_replies() {
        assert_eq!(
            parse_push(r#"{"event":"output","agent_id":"a1","data":"hi\r\n"}"#),
            Some(Push::Output {
                agent_id: "a1".into(),
                seq: 0,
                data: "hi\r\n".into()
            })
        );
        assert_eq!(
            parse_push(r#"{"event":"output","agent_id":"a1","seq":7,"data":"x"}"#),
            Some(Push::Output {
                agent_id: "a1".into(),
                seq: 7,
                data: "x".into()
            })
        );
        assert_eq!(
            parse_push(r#"{"event":"agent_hibernated","agent_id":"a1"}"#),
            Some(Push::Hibernated {
                agent_id: "a1".into()
            })
        );
        assert_eq!(
            parse_push(r#"{"event":"agent_done","agent_id":"a1"}"#),
            Some(Push::AgentDone {
                agent_id: "a1".into()
            })
        );
        let Some(Push::Status { agent }) = parse_push(
            r#"{"event":"agent_status","agent_id":"a1","agent":{"id":"a1","kind":"claude","status":"waiting","title":"T","branch":"b","repo":"/r"}}"#,
        ) else {
            panic!()
        };
        assert_eq!((agent.status.as_str(), agent.label()), ("waiting", "T"));
        assert_eq!(parse_push(r#"{"ok":true}"#), None);
        assert_eq!(
            parse_push(r#"{"event":"agent_waiting","agent_id":"a1"}"#),
            Some(Push::Changed {
                agent_id: "a1".into()
            })
        );
        assert_eq!(parse_push("not json"), None);
    }

    #[test]
    fn classifies_patch_headers_and_changed_text() {
        use DiffKind::*;
        let patch = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n--- text\n+++ text\n same";
        assert_eq!(
            patch_lines(patch).map(|(kind, _)| kind).collect::<Vec<_>>(),
            [Header, Header, Header, Hunk, Del, Add, Context]
        );
    }

    #[test]
    fn parses_diff_files_and_rejects_invalid_replies() {
        let mut reply = serde_json::json!({"ok":true,"files":[{
            "path":"notes.txt","status":"untracked","staged":false,
            "additions":1,"deletions":0,"patch":"+hello"
        }]});
        assert_eq!(
            parse_diff_reply(&reply),
            Some(vec![FileDiff {
                path: "notes.txt".into(),
                status: "untracked".into(),
                staged: false,
                additions: 1,
                deletions: 0,
                patch: "+hello".into(),
            }])
        );
        reply["files"][0]["additions"] = serde_json::json!(u64::MAX);
        assert_eq!(parse_diff_reply(&reply), None);
        assert_eq!(
            parse_diff_reply(&serde_json::json!({"files":[]})),
            Some(vec![])
        );
    }

    #[test]
    fn socket_path_follows_daemon_rule() {
        assert_eq!(
            socket_path(
                Some("/tmp/override.sock".into()),
                Some("/tmp/lekk".into()),
                Some("/run/u".into()),
                Some("/Users/k".into()),
            ),
            Some(PathBuf::from("/tmp/override.sock"))
        );
        assert_eq!(
            socket_path(None, Some("/tmp/lekk".into()), Some("/run/u".into()), None),
            Some(PathBuf::from("/tmp/lekk/lekk.sock"))
        );
        assert_eq!(
            socket_path(None, Some("".into()), Some("/run/u".into()), None),
            Some(PathBuf::from("/run/u/lekk/lekk.sock"))
        );
        assert_eq!(
            socket_path(None, None, None, Some("/Users/k".into())),
            Some(PathBuf::from("/Users/k/Library/Caches/lekk/lekk.sock"))
        );
        assert_eq!(socket_path(None, None, None, Some("".into())), None);
    }
}
