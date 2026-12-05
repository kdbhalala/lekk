//! Codex CLI adapter. Its `notify` program reports each finished turn to `lekk hook`.
//! Approval and trust menus come from PTY text only.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use lekk_core::{AgentAdapter, AgentStatus, Capabilities, Launch, StatusInput};
use serde_json::{json, Value};

use crate::agy::last_status;

pub struct Codex;

/// Codex reports its state over OSC 7501: `idle`, `working`, `done`, `blocked:...:kind=permission`.
/// Idle comes only from it: the "? for shortcuts" composer shows before the trust menu.
/// It draws "Working (3s • esc to interrupt)" while it works; other menus select with a "› 1." line.
const MARKERS: [(&str, AgentStatus); 6] = [
    ("7501;state=idle", AgentStatus::Idle),
    ("7501;state=done", AgentStatus::Idle),
    ("7501;state=working", AgentStatus::Running),
    ("7501;state=blocked", AgentStatus::Waiting),
    ("esc to interrupt", AgentStatus::Running),
    ("› 1.", AgentStatus::Waiting),
];

impl Codex {
    pub(crate) fn fork(launch: &Launch<'_>, session: &str) -> Command {
        let mut cmd = Self::command(launch);
        cmd.args(["fork", session]);
        cmd
    }

    /// Flags shared by spawn and resume: no update menu, and `notify` calls `lekk hook <id>`.
    fn command(launch: &Launch<'_>) -> Command {
        let mut cmd = Command::new("codex");
        cmd.current_dir(launch.worktree)
            .env("LEKK_AGENT_ID", launch.agent_id)
            .args(["-c", "check_for_update_on_startup=false"]);
        if let Some(lekk) = launch.lekk {
            // A JSON string array is also a valid TOML array.
            let notify = json!([lekk, "hook", launch.agent_id]);
            cmd.arg("-c").arg(format!("notify={notify}"));
        }
        cmd
    }
}

impl AgentAdapter for Codex {
    fn capabilities(&self) -> Capabilities {
        Capabilities { resume: true, hooks_cover_status: false }
    }

    fn spawn(&self, launch: &Launch<'_>) -> Command {
        Self::command(launch)
    }

    fn resume(&self, launch: &Launch<'_>, session_id: &str) -> Option<Command> {
        let mut cmd = Self::command(launch);
        cmd.args(["resume", session_id]);
        Some(cmd)
    }

    fn send_prompt(&self, prompt: &str) -> Vec<u8> {
        format!("\x1b[200~{prompt}\x1b[201~\r").into_bytes()
    }

    /// Structured input is the `notify` JSON. Codex sends it only when a turn completes.
    fn interrupt_key(&self) -> &'static [u8] {
        b"\x1b"
    }

    fn models(&self) -> Vec<String> {
        home().and_then(|path| std::fs::File::open(path.join("models_cache.json")).ok())
            .and_then(|file| cached_models(file.take(2 * 1024 * 1024)))
            .unwrap_or_else(|| ["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.1-terra"].map(str::to_owned).into())
    }

    fn parse_status(&self, input: StatusInput<'_>) -> Option<AgentStatus> {
        match input {
            StatusInput::Structured(json) => {
                let v: Value = serde_json::from_str(json).ok()?;
                (v["type"] == "agent-turn-complete").then_some(AgentStatus::Idle)
            }
            StatusInput::Pty(text) => last_status(text, &MARKERS, false),
        }
    }
}

fn cached_models(reader: impl Read) -> Option<Vec<String>> {
    #[derive(serde::Deserialize)]
    struct Cache {
        models: Vec<Model>,
    }
    #[derive(serde::Deserialize)]
    struct Model {
        slug: String,
        visibility: String,
        priority: u32,
    }
    let mut cache: Cache = serde_json::from_reader(std::io::BufReader::new(reader)).ok()?;
    cache.models.retain(|model| model.visibility == "list" && !model.slug.is_empty());
    cache.models.sort_by_key(|model| model.priority);
    (!cache.models.is_empty()).then(|| cache.models.into_iter().map(|model| model.slug).collect())
}

#[test]
fn codex_cache_only_lists_visible_models_in_cli_order() {
    let cache = br#"{"models":[
        {"slug":"two","visibility":"list","priority":2},
        {"slug":"private","visibility":"hide","priority":1},
        {"slug":"one","visibility":"list","priority":1}
    ]}"#;
    assert_eq!(cached_models(&cache[..]).unwrap(), ["one", "two"]);
    assert!(cached_models(&b"{}"[..]).is_none());
}

/// The `thread-id` of a `notify` payload. Codex resumes by this id.
pub fn session_id(payload: &str) -> Option<String> {
    let v: Value = serde_json::from_str(payload).ok()?;
    Some(v.get("thread-id")?.as_str()?.to_string())
}

/// Codex's data dir: `$CODEX_HOME`, else `~/.codex`.
pub fn home() -> Option<PathBuf> {
    match std::env::var_os("CODEX_HOME").filter(|h| !h.is_empty()) {
        Some(h) => Some(PathBuf::from(h)),
        None => Some(PathBuf::from(std::env::var_os("HOME")?).join(".codex")),
    }
}

/// The transcript of thread `id`: `sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl` under `codex_home`.
// ponytail: walks the whole sessions tree once per agent; index by date if it gets slow.
pub fn transcript(codex_home: &Path, id: &str) -> Option<PathBuf> {
    let suffix = format!("-{id}.jsonl");
    let mut dirs = vec![codex_home.join("sessions")];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.to_string_lossy().ends_with(&suffix) {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shape of a real codex 0.174 `notify` payload (keys read from its binary).
    const TURN_DONE: &str = r#"{"type":"agent-turn-complete","thread-id":"01a23f96-a11c-7061-bc61-bdc08af2ae5e","turn-id":"t1","cwd":"/wt","input-messages":["hi"],"last-assistant-message":"done"}"#;

    #[test]
    fn notify_sets_idle_and_session() {
        let s = |j| Codex.parse_status(StatusInput::Structured(j));
        assert_eq!(s(TURN_DONE), Some(AgentStatus::Idle));
        assert_eq!(s(r#"{"type":"other"}"#), None);
        assert_eq!(s("not json"), None);
        assert_eq!(session_id(TURN_DONE).as_deref(), Some("01a23f96-a11c-7061-bc61-bdc08af2ae5e"));
    }

    #[test]
    fn parses_real_screens() {
        let p = |t| Codex.parse_status(StatusInput::Pty(t));
        // ANSI-stripped frames from codex 0.174. OSC payloads stay in the text.
        let start = "›Ask Codex to do anything   ? for shortcuts";
        assert_eq!(p(start), None);
        let trust = format!("{start} Trustthisfolder?› 1. Trust and continue enter continue · esc back\x1b]7501;state=blocked:app=codex:kind=permission:id=startup/trust\x1b\\");
        assert_eq!(p(&trust), Some(AgentStatus::Waiting));
        let trusted = format!("{trust}\x1b]7501;state=clear:id=startup/trust\x1b\\ ›Ask\x1b]7501;state=idle:app=codex\x1b\\");
        assert_eq!(p(&trusted), Some(AgentStatus::Idle));
        assert_eq!(p("›Run this ? for shortcuts\n•Working(0s • esc to interrupt)"), Some(AgentStatus::Running));
        assert_eq!(p("x\x1b]7501;state=working:app=codex\x1b\\ › Create"), Some(AgentStatus::Running));
        assert_eq!(p("esc to interrupt ? for shortcuts\x1b]7501;state=done:app=codex\x1b\\ ▸ Worked for 5s"), Some(AgentStatus::Idle));
        let limit = "•Working(0s • esc to interrupt) ■ You’ve hit your usage limit. Switch to gpt-6-luna? › 1. Switch to gpt-6-luna 2. Keep current model";
        assert_eq!(p(limit), Some(AgentStatus::Waiting));
    }

    #[test]
    fn spawn_and_resume_pass_notify_and_resume_id() {
        let lekk = Path::new("/bin/lekk");
        let launch = Launch { worktree: Path::new("/wt"), agent_id: "a1", lekk: Some(lekk) };
        let args = |c: &Command| -> Vec<String> {
            c.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        let cmd = Codex.spawn(&launch);
        assert_eq!(cmd.get_program(), "codex");
        assert_eq!(
            args(&cmd),
            ["-c", "check_for_update_on_startup=false", "-c", r#"notify=["/bin/lekk","hook","a1"]"#]
        );
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/wt")));
        let cmd = Codex.resume(&launch, "t-1").unwrap();
        assert_eq!(args(&cmd)[4..], ["resume", "t-1"]);
        let bare = Launch { lekk: None, ..launch };
        assert_eq!(args(&Codex.spawn(&bare)).len(), 2);
    }

    #[test]
    fn finds_transcript_by_thread_id() {
        let home = std::env::temp_dir().join(format!("lekk-codex-{}", std::process::id()));
        let day = home.join("sessions/2026/12/04");
        std::fs::create_dir_all(&day).unwrap();
        let file = day.join("rollout-2026-12-04T11-16-06-abc-1.jsonl");
        std::fs::write(&file, "").unwrap();
        assert_eq!(transcript(&home, "abc-1"), Some(file));
        assert_eq!(transcript(&home, "nope"), None);
        std::fs::remove_dir_all(home).unwrap();
    }
}
