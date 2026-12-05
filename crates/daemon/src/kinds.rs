//! The agent kinds the New agent picker lists, and whether each program is on PATH.

use serde_json::{json, Value};

use crate::generic::AGENTS;
use crate::path_env::on_path;

/// Built-in kinds with their own adapters: id, label, program, chat.
const BUILTIN: [(&str, &str, &str, bool); 3] = [
    ("claude", "Claude", "claude", true),
    ("codex", "Codex", "codex", true),
    ("agy", "Antigravity", "agy", true),
];

pub(crate) fn known(id: &str) -> bool {
    BUILTIN.iter().any(|entry| entry.0 == id) || AGENTS.iter().any(|entry| entry.id == id)
}

/// Display name of a kind, such as "Copilot" for "copilot". `None` for a plain command.
pub(crate) fn label(id: &str) -> Option<&'static str> {
    BUILTIN.iter().find(|k| k.0 == id).map(|k| k.1)
        .or_else(|| AGENTS.iter().find(|k| k.id == id).map(|k| k.label))
}

/// Every program the kinds run. The daemon resolves their PATH once at startup.
pub fn programs() -> Vec<&'static str> {
    BUILTIN
        .iter()
        .map(|k| k.2)
        .chain(AGENTS.iter().map(|s| s.command))
        .collect()
}

/// The `kinds` reply: each kind, with `installed` set when its program is on `path`.
pub fn reply(path: &str) -> Value {
    let builtin = BUILTIN
        .iter()
        .map(|&(id, label, command, chat)| row(id, label, command, chat, path));
    let generic = AGENTS
        .iter()
        .map(|s| row(s.id, s.label, s.command, s.chat, path));
    json!({"kinds": builtin.chain(generic).collect::<Vec<_>>()})
}

fn row(id: &str, label: &str, command: &str, chat: bool, path: &str) -> Value {
    let models = crate::server::adapter(id).map_or_else(Vec::new, |agent| agent.models());
    json!({"id": id, "label": label, "installed": on_path(command, path), "chat": chat, "models": models})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn lists_installed_kinds_on_path() {
        let dir = std::env::temp_dir().join(format!("lekk-kinds-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let pi = dir.join("pi");
        fs::write(&pi, "").unwrap();
        fs::set_permissions(&pi, fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.to_string_lossy().into_owned();

        let kinds = reply(&path)["kinds"].as_array().unwrap().clone();
        let ids: Vec<_> = kinds.iter().map(|k| k["id"].as_str().unwrap()).collect();
        assert_eq!(&ids[..3], ["claude", "codex", "agy"]);
        assert!(ids.contains(&"pi") && ids.contains(&"copilot"));
        let installed: Vec<_> = kinds.iter().filter(|k| k["installed"] == true).collect();
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0]["id"], "pi");
        assert_eq!(installed[0]["chat"], false);
        assert!(programs().contains(&"pi") && programs().contains(&"claude"));
        fs::remove_dir_all(dir).unwrap();
    }
}
