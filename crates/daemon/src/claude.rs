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
pub(crate) fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

impl AgentAdapter for Claude {
    fn capabilities(&self) -> Capabilities {
        Capabilities { resume: true, hooks_cover_status: true }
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
    fn interrupt_key(&self) -> &'static [u8] {
        b"\x1b"
    }

    fn models(&self) -> Vec<String> {
        ["sonnet", "opus", "haiku"].map(str::to_owned).into()
    }

    fn parse_status(&self, input: StatusInput<'_>) -> Option<AgentStatus> {
        match input {
            StatusInput::Structured(json) => {
                let v: serde_json::Value = serde_json::from_str(json).ok()?;
                match v.get("hook_event_name")?.as_str()? {
                    "SessionStart" | "Stop" => Some(AgentStatus::Idle),
                    "Notification" => Some(notification_status(&v)),
                    "UserPromptSubmit" | "PreToolUse" | "PostToolUse" => Some(AgentStatus::Running),
                    "SessionEnd" => Some(AgentStatus::Done),
                    _ => None,
                }
            }
            // ponytail: Claude prints "esc to interrupt" while it works, a "❯" input line when idle,
            // and a trust question before any hook runs. Other text is unknown. The daemon feeds only a short ANSI-stripped tail.
            StatusInput::Pty(text) => {
                if is_trust_prompt(text) {
                    Some(AgentStatus::Waiting)
                } else if text.contains("esc to interrupt") {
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

/// Status for a Notification hook. Permission and input requests wait. The idle notice keeps the agent idle.
fn notification_status(v: &Value) -> AgentStatus {
    let waits = match v["notification_type"].as_str() {
        Some(kind) => matches!(kind, "permission_prompt" | "elicitation_dialog"),
        None => v["message"].as_str().is_some_and(|m| {
            let m = m.to_lowercase();
            m.contains("permission") || m.contains("needs your input")
        }),
    };
    if waits {
        AgentStatus::Waiting
    } else {
        AgentStatus::Idle
    }
}

/// True when the screen shows Claude's trust question. The PTY text has no spaces, so compare without whitespace.
fn is_trust_prompt(text: &str) -> bool {
    const QUESTIONS: [&str; 4] = [
        "doyoutrustthefilesinthisfolder",
        "trustthecontentsofthisproject",
        "quicksafetycheck",
        "yes,itrustthisfolder",
    ];
    let squashed: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    QUESTIONS.iter().any(|q| squashed.contains(q))
}

/// The `session_id` field of a Claude Code hook payload, if present.
pub fn session_id(payload: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(payload).ok()?;
    Some(v.get("session_id")?.as_str()?.to_string())
}

/// True for a line that starts with the input prompt (`>` or `❯`), ignoring spaces and the box border.
fn is_prompt_line(line: &str) -> bool {
    line.trim_matches(|c: char| c.is_whitespace() || c == '│')
        .starts_with(['>', '❯'])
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

    /// Real payload, logged from Claude Code 2.1.336 after 60 s of idle.
    const IDLE_NOTICE: &str = r#"{"session_id":"dc9a636f-9d90-41c0-9a5b-2f9b849099c1","cwd":"/Users/x/wt","hook_event_name":"Notification","message":"Claude is waiting for your input","notification_type":"idle_prompt"}"#;
    /// Real payload, logged from Claude Code 2.1.336 when a turn ends.
    const STOP: &str = r#"{"session_id":"dc9a636f-9d90-41c0-9a5b-2f9b849099c1","cwd":"/Users/x/wt","permission_mode":"bypassPermissions","hook_event_name":"Stop","stop_hook_active":false,"last_assistant_message":"hi"}"#;
    /// Permission request in the documented shape. Not captured: the logged session ran in bypass mode.
    const PERMISSION: &str = r#"{"session_id":"s1","cwd":"/w","hook_event_name":"Notification","message":"Claude needs your permission to use Bash","notification_type":"permission_prompt"}"#;

    #[test]
    fn stop_sets_idle() {
        let s = |j| Claude.parse_status(StatusInput::Structured(j));
        assert_eq!(s(STOP), Some(AgentStatus::Idle));
    }

    #[test]
    fn idle_notice_keeps_idle_and_permission_waits() {
        let s = |j| Claude.parse_status(StatusInput::Structured(j));
        assert_eq!(s(IDLE_NOTICE), Some(AgentStatus::Idle));
        assert_eq!(s(PERMISSION), Some(AgentStatus::Waiting));
        // Without notification_type, the message decides.
        let no_type = |m: &str| format!(r#"{{"hook_event_name":"Notification","message":"{m}"}}"#);
        let permission = no_type("Claude needs your permission to use Bash");
        let idle = no_type("Claude is waiting for your input");
        assert_eq!(s(&permission), Some(AgentStatus::Waiting));
        assert_eq!(s(&idle), Some(AgentStatus::Idle));
    }

    #[test]
    fn trust_question_waits_on_pty_text() {
        // Real screen text, ANSI-stripped: the TUI moves the cursor with escapes, so no spaces remain.
        let screen = "Quicksafetycheck:Isthisaprojectyoucreatedoroneyoutrust?(Likeyour\nowncode)\n❯No,exit\nYesItrustthisfolder";
        assert_eq!(Claude.parse_status(StatusInput::Pty(screen)), Some(AgentStatus::Waiting));
    }

    #[test]
    fn idle_prompt_glyph_is_idle_on_pty_text() {
        // Claude 2.1.336 draws its input line with ❯, not >.
        let screen = "╭──╮\n│ ❯ Try \"fix lint errors\"          │\n╰──╯";
        assert_eq!(Claude.parse_status(StatusInput::Pty(screen)), Some(AgentStatus::Idle));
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
