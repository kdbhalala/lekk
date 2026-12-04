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
                    "tool_use" => MessageKind::Tool(m["tool"].as_str()?.into()),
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
    /// `seq` counts chunks per agent from 1. 0 means the daemon sent none.
    Output {
        agent_id: String,
        seq: u64,
        data: String,
    },
    Chat {
        agent_id: String,
        messages: Vec<Message>,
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
}

/// Parse one pushed line. Returns None for replies and unknown events.
pub fn parse_push(line: &str) -> Option<Push> {
    let v: Value = serde_json::from_str(line).ok()?;
    let agent_id = v.get("agent_id")?.as_str()?.to_string();
    Some(match v.get("event")?.as_str()? {
        "chat" => Push::Chat {
            agent_id,
            messages: messages(&v),
        },
        "output" => Push::Output {
            agent_id,
            seq: v["seq"].as_u64().unwrap_or(0),
            data: v.get("data")?.as_str()?.to_string(),
        },
        "agent_done" => Push::AgentDone { agent_id },
        "pane_idle" => Push::PaneIdle { agent_id },
        "diff_ready" => Push::DiffReady { agent_id },
        "agent_hibernated" => Push::Hibernated { agent_id },
        "agent_resumed" => Push::Resumed { agent_id },
        "error" => Push::Error {
            agent_id,
            message: v.get("message")?.as_str()?.to_string(),
        },
        _ => return None,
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

/// Classify one line of `git diff` output for colouring.
// ponytail: a body line that starts with "++" or "--" shows as a header. Display only, so fine.
pub fn classify_diff_line(line: &str) -> DiffKind {
    if line.starts_with("diff ")
        || line.starts_with("index ")
        || line.starts_with("+++")
        || line.starts_with("---")
    {
        DiffKind::Header
    } else if line.starts_with("@@") {
        DiffKind::Hunk
    } else if line.starts_with('+') {
        DiffKind::Add
    } else if line.starts_with('-') {
        DiffKind::Del
    } else {
        DiffKind::Context
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(parse_push(r#"{"ok":true}"#), None);
        assert_eq!(parse_push(r#"{"event":"bogus","agent_id":"a1"}"#), None);
        assert_eq!(parse_push("not json"), None);

        assert_eq!(classify_diff_line("+added"), DiffKind::Add);
        assert_eq!(classify_diff_line("-gone"), DiffKind::Del);
        assert_eq!(classify_diff_line("--- a/x.rs"), DiffKind::Header);
        assert_eq!(classify_diff_line("@@ -1 +1 @@"), DiffKind::Hunk);
        assert_eq!(classify_diff_line(" same"), DiffKind::Context);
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
