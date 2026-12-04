//! Claude Code adapter.

use std::path::Path;
use std::process::Command;

use lekk_core::{AgentAdapter, AgentStatus, Capabilities, Launch, StatusInput};
use serde_json::{json, Value};

/// Every Claude Code event that `lekk hook` receives.
const HOOK_EVENTS: [&str; 7] = [
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Stop",
    "Notification",
    "SessionStart",
    "SessionEnd",
];

pub struct Claude;

/// Settings JSON for `--settings`. Each event runs `lekk hook` with the agent id from `$LEKK_AGENT_ID`.
pub fn hook_settings(lekk: &Path) -> String {
    let command = format!("{} hook \"$LEKK_AGENT_ID\"", shell_quote(&lekk.to_string_lossy()));
    let entry = json!([{"hooks": [{"type": "command", "command": command}]}]);
    let hooks: serde_json::Map<String, Value> = HOOK_EVENTS
        .iter()
        .map(|event| (event.to_string(), entry.clone()))
        .collect();
    json!({"hooks": hooks}).to_string()
}

/// Single-quote `s` for a POSIX shell.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

impl AgentAdapter for Claude {
    fn capabilities(&self) -> Capabilities {
        Capabilities { resume: true }
    }

    fn spawn(&self, launch: &Launch<'_>) -> Command {
        let mut cmd = Command::new("claude");
        // Lekk agents are top-level sessions and resume needs their transcript.
        cmd.current_dir(launch.worktree)
            .env("LEKK_AGENT_ID", launch.agent_id)
            .env_remove("CLAUDE_CODE_CHILD_SESSION");
        if let Some(lekk) = launch.lekk {
            cmd.arg("--settings").arg(hook_settings(lekk));
        }
        cmd
    }

    fn resume(&self, launch: &Launch<'_>, session_id: &str) -> Option<Command> {
        let mut cmd = self.spawn(launch);
        cmd.arg("--resume").arg(session_id);
        Some(cmd)
    }

    /// Bracketed paste keeps a multi-line prompt as one input. The CR after the end marker submits it.
    fn send_prompt(&self, prompt: &str) -> Vec<u8> {
        format!("\x1b[200~{prompt}\x1b[201~\r").into_bytes()
    }

    /// Structured input is a Claude Code hook payload (JSON on the hook's stdin).
    fn parse_status(&self, input: StatusInput<'_>) -> Option<AgentStatus> {
        match input {
            StatusInput::Structured(json) => {
                let v: serde_json::Value = serde_json::from_str(json).ok()?;
                match v.get("hook_event_name")?.as_str()? {
                    "Stop" => Some(AgentStatus::Idle),
                    "Notification" => Some(AgentStatus::Waiting),
                    "UserPromptSubmit" | "PreToolUse" | "PostToolUse" => Some(AgentStatus::Running),
                    "SessionEnd" => Some(AgentStatus::Done),
                    _ => None,
                }
            }
            // ponytail: Claude prints "esc to interrupt" while it works and a "> " input line when idle.
            // Other text is unknown. The daemon feeds only a short ANSI-stripped tail.
            StatusInput::Pty(text) => {
                if text.contains("esc to interrupt") {
                    Some(AgentStatus::Running)
                } else if text.lines().any(is_prompt_line) {
                    Some(AgentStatus::Idle)
                } else {
                    None
                }
            }
        }
    }
}

/// The `session_id` field of a Claude Code hook payload, if present.
pub fn session_id(payload: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(payload).ok()?;
    Some(v.get("session_id")?.as_str()?.to_string())
}

/// True for a line that starts with the input prompt, ignoring spaces and the box border.
fn is_prompt_line(line: &str) -> bool {
    line.trim_matches(|c: char| c.is_whitespace() || c == '│')
        .starts_with('>')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hook_payloads() {
        let s = |j| Claude.parse_status(StatusInput::Structured(j));
        assert_eq!(s(r#"{"hook_event_name":"Stop"}"#), Some(AgentStatus::Idle));
        assert_eq!(
            s(r#"{"hook_event_name":"Notification"}"#),
            Some(AgentStatus::Waiting)
        );
        assert_eq!(
            s(r#"{"hook_event_name":"PreToolUse"}"#),
            Some(AgentStatus::Running)
        );
        assert_eq!(s(r#"{"hook_event_name":"Other"}"#), None);
        assert_eq!(s("not json"), None);
    }

    #[test]
    fn parses_pty_text() {
        let p = |t| Claude.parse_status(StatusInput::Pty(t));
        assert_eq!(p("│ > Try again\n? for shortcuts"), Some(AgentStatus::Idle));
        assert_eq!(p("> "), Some(AgentStatus::Idle));
        assert_eq!(
            p("✶ Thinking… (esc to interrupt)\n│ > "),
            Some(AgentStatus::Running)
        );
        assert_eq!(p("compiling 3 files"), None);
    }

    #[test]
    fn reads_session_id_from_hook() {
        assert_eq!(
            session_id(r#"{"hook_event_name":"Stop","session_id":"abc"}"#),
            Some("abc".into())
        );
        assert_eq!(session_id(r#"{"hook_event_name":"Stop"}"#), None);
        assert_eq!(session_id("not json"), None);
    }

    #[test]
    fn spawn_and_resume_register_hooks_and_agent_id() {
        let lekk = Path::new("/bin/lekk");
        let launch = Launch { worktree: Path::new("/wt"), agent_id: "a1", lekk: Some(lekk) };
        assert!(Claude.capabilities().resume);

        let cmd = Claude.spawn(&launch);
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[0], "--settings");
        let settings: Value = serde_json::from_str(&args[1]).unwrap();
        for event in HOOK_EVENTS {
            let command = &settings["hooks"][event][0]["hooks"][0]["command"];
            assert_eq!(command, "'/bin/lekk' hook \"$LEKK_AGENT_ID\"", "{event}");
        }
        assert_eq!(args.len(), 2);
        assert!(cmd.get_envs().any(|(k, v)| k == "LEKK_AGENT_ID" && v == Some("a1".as_ref())));
        assert!(cmd.get_envs().any(|(k, v)| k == "CLAUDE_CODE_CHILD_SESSION" && v.is_none()));
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/wt")));

        let cmd = Claude.resume(&launch, "abc").unwrap();
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[2..], ["--resume", "abc"]);
        assert!(cmd.get_envs().any(|(k, v)| k == "CLAUDE_CODE_CHILD_SESSION" && v.is_none()));
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/wt")));
    }

    #[test]
    fn prompt_is_pasted_then_submitted() {
        assert_eq!(
            Claude.send_prompt("line one\nline two"),
            b"\x1b[200~line one\nline two\x1b[201~\r".to_vec()
        );
    }

    #[test]
    fn no_hooks_without_lekk_binary() {
        let launch = Launch { worktree: Path::new("/wt"), agent_id: "a1", lekk: None };
        let cmd = Claude.spawn(&launch);
        assert_eq!(cmd.get_args().count(), 0);
    }
}
