//! Daemon settings from `config.json` in the data dir. A missing file means the defaults.

use std::io;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

/// Idle agents are hibernated after this many minutes.
const DEFAULT_IDLE_MINUTES: u64 = 30;

#[derive(Deserialize)]
struct Config {
    idle_hibernate_minutes: Option<u64>,
}

/// How long an agent may stay idle before the daemon hibernates it.
pub fn hibernate_after(path: &Path) -> Result<Duration, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => parse("{}"),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn parse(text: &str) -> Result<Duration, String> {
    let c: Config = serde_json::from_str(text).map_err(|e| format!("config: {e}"))?;
    match c.idle_hibernate_minutes.unwrap_or(DEFAULT_IDLE_MINUTES) {
        0 => Err("config: idle_hibernate_minutes must be 1 or more".into()),
        m => Ok(Duration::from_secs(m * 60)),
    }
}

fn document(path: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| e.to_string()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e.to_string()),
    }
}

pub(crate) fn settings(path: Option<&Path>) -> Result<Value, String> {
    Ok(match path {
        Some(path) => document(path)?["settings"].clone(),
        None => Value::Null,
    })
}

pub(crate) fn update(path: &Path, patch: Value) -> Result<Value, String> {
    let mut doc = document(path)?;
    let settings = &mut doc["settings"];
    let fields = patch.as_object().ok_or("settings must be an object")?;
    for (name, value) in fields {
        let allowed = match name.as_str() {
            "tabs" => tabs_valid(value),
            "theme" => matches!(value.as_str(), Some("dark" | "light" | "system")),
            "default_kind" => value.as_str().is_some_and(crate::kinds::known),
            "default_repo" => value.as_str().is_some_and(|p| p.is_empty() || Path::new(p).is_absolute() && lekk_core::git::is_repository(Path::new(p))),
            "terminal_font_size" => value.as_u64().is_some_and(|n| (8..=28).contains(&n)),
            "terminal_line_height" => value.as_u64().is_some_and(|n| (100..=200).contains(&n)),
            "terminal_scroll_lines" => value.as_u64().is_some_and(|n| (1..=20).contains(&n)),
            "alert_sound" => value.is_boolean(),
            "automations" => crate::automations::valid(value),
            "quick_commands" => quick_commands_valid(value),
            "machines" => value.as_array().is_some_and(|hosts| hosts.len() <= 20
                && hosts.iter().all(|h| h.as_str().is_some_and(host_alias_valid))),
            _ => false,
        };
        if !allowed {
            return Err(format!("invalid setting {name}"));
        }
        settings[name] = value.clone();
    }
    if settings.is_null() {
        *settings = json!({});
    }
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or("missing config directory")?)
        .map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(temp.as_file_mut(), &doc).map_err(|e| e.to_string())?;
    temp.persist(path).map_err(|e| e.to_string())?;
    Ok(doc["settings"].clone())
}

/// An ssh host alias: letters, digits, dot, dash and underscore. No leading dash, so ssh never reads it as an option.
fn host_alias_valid(host: &str) -> bool {
    !host.is_empty() && host.len() <= 64 && !host.starts_with('-')
        && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// `{"/abs/repo": [{"name": "Test", "command": "cargo test"}]}` with short, one-line strings.
fn quick_commands_valid(value: &Value) -> bool {
    let text = |v: &Value, max: usize| v.as_str().is_some_and(|s| !s.trim().is_empty() && s.len() <= max && !s.contains(['\n', '\r']));
    value.as_object().is_some_and(|repos| repos.iter().all(|(repo, list)| {
        // A remote repo is keyed `host:/abs/path`, as the UI tags it.
        let path = match repo.split_once(':') {
            Some((host, path)) if host_alias_valid(host) => path,
            _ => repo,
        };
        Path::new(path).is_absolute()
            && list.as_array().is_some_and(|list| list.len() <= 50
                && list.iter().all(|c| text(&c["name"], 60) && text(&c["command"], 1000)))
    }))
}

fn tabs_valid(value: &Value) -> bool {
    value.as_object().is_some_and(|tabs| tabs.iter().all(|(label, style)| {
        matches!(label.as_str(), "Chat" | "Terminal" | "Diff" | "Browser" | "Files")
            && style["pinned"].is_boolean()
            && (style["color"].is_null() || matches!(style["color"].as_str(), Some("Blue" | "Green" | "Red")))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_styles_survive_reload_and_reject_invalid_colors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let tabs = json!({"Diff":{"pinned":true,"color":"Green"}});
        update(&path, json!({"tabs":tabs})).unwrap();
        assert!(update(&path, json!({"tabs":{"Diff":{"pinned":true,"color":"Orange"}}})).is_err());
        assert_eq!(settings(Some(&path)).unwrap()["tabs"], tabs);
    }

    #[test]
    fn defaults_and_overrides() {
        assert_eq!(parse("{}").unwrap(), Duration::from_secs(30 * 60));
        assert_eq!(
            parse(r#"{"idle_hibernate_minutes": 5}"#).unwrap(),
            Duration::from_secs(5 * 60)
        );
        assert!(parse(r#"{"idle_hibernate_minutes": 0}"#).is_err());
        assert!(parse("not json").is_err());
    }
    #[test]
    fn quick_commands_need_absolute_repos_and_one_line_text() {
        assert!(quick_commands_valid(&json!({"/r": [{"name": "Test", "command": "cargo test"}]})));
        assert!(quick_commands_valid(&json!({"/r": []})));
        assert!(!quick_commands_valid(&json!({"r": []})));
        assert!(quick_commands_valid(&json!({"devbox:/r": [{"name": "Test", "command": "make"}]})));
        assert!(!quick_commands_valid(&json!({"-o:/r": []})));
        assert!(!quick_commands_valid(&json!({"devbox:r": []})));
        assert!(!quick_commands_valid(&json!({"/r": [{"name": "", "command": "ls"}]})));
        assert!(!quick_commands_valid(&json!({"/r": [{"name": "x", "command": "ls\nrm"}]})));
        assert!(!quick_commands_valid(&json!(["ls"])));
    }

    #[test]
    fn machines_are_safe_host_aliases() {
        assert!(host_alias_valid("dev-box.local_2"));
        for bad in ["", "-oProxyCommand=x", "a b", "user@host", "a;b", "a/b"] {
            assert!(!host_alias_valid(bad), "{bad}");
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.json");
        assert_eq!(update(&file, json!({"machines":["devbox"]})).unwrap()["machines"], json!(["devbox"]));
        assert!(update(&file, json!({"machines":["-oProxyCommand=sh"]})).is_err());
    }

    #[test]
    fn settings_merge_without_overwriting_daemon_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.json");
        std::fs::write(&file, r#"{"idle_hibernate_minutes":7}"#).unwrap();
        assert!(settings(Some(&file)).unwrap().is_null());
        assert!(update(&file, json!({"terminal_font_size":0})).is_err());
        assert!(update(&file, json!({"terminal_line_height":90})).is_err());
        assert!(update(&file, json!({"terminal_scroll_lines":0})).is_err());
        update(&file, json!({"theme":"light"})).unwrap();
        let settings = update(&file, json!({"alert_sound":false})).unwrap();
        assert_eq!(settings, json!({"theme":"light","alert_sound":false}));
        assert_eq!(hibernate_after(&file).unwrap(), Duration::from_secs(420));
    }

}
