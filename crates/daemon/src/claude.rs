//! Claude Code adapter.

use std::path::Path;
use std::process::Command;

use lekk_core::{AgentAdapter, AgentStatus, Capabilities, StatusInput};

pub struct Claude;

impl AgentAdapter for Claude {
    fn capabilities(&self) -> Capabilities {
        Capabilities { resume: true }
    }

    fn spawn(&self, worktree: &Path) -> Command {
        let mut cmd = Command::new("claude");
        cmd.current_dir(worktree);
        cmd
    }

    fn resume(&self, worktree: &Path, session_id: &str) -> Option<Command> {
        let mut cmd = self.spawn(worktree);
        cmd.arg("--resume").arg(session_id);
        Some(cmd)
    }

    fn send_prompt(&self, prompt: &str) -> Vec<u8> {
        format!("{prompt}\r").into_bytes()
    }

    /// Structured input is a Claude Code hook payload (JSON on the hook's stdin).
    fn parse_status(&self, input: StatusInput<'_>) -> Option<AgentStatus> {
        match input {
            StatusInput::Structured(json) => {
                let v: serde_json::Value = serde_json::from_str(json).ok()?;
                match v.get("hook_event_name")?.as_str()? {
                    "Stop" | "Notification" => Some(AgentStatus::Idle),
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
    fn resume_adds_flag() {
        assert!(Claude.capabilities().resume);
        let cmd = Claude.resume(Path::new("/wt"), "abc").unwrap();
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args, ["--resume", "abc"]);
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/wt")));
    }
}
