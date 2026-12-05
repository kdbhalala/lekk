//! Tokens and webhook URLs in the macOS Keychain, never in the database or settings file.
//! Bundled builds use a restricted Keychain access list. Standalone builds use the system tool.
//! Items use the service "Lekk <name>" and the account of this data folder, so each LEKK_HOME keeps its own.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

mod restricted;

static LOCK: Mutex<()> = Mutex::new(());

fn bundled_executable() -> Option<PathBuf> {
    std::env::current_exe().ok().filter(|p| restricted::bundled(p))
}

fn restricted_service(name: &str) -> String {
    format!("Lekk restricted {name}")
}
use std::process::{Command, Stdio};

/// Secrets Settings can set.
pub(crate) const NAMES: [&str; 4] = ["slack_webhook", "linear_token", "jira_site", "jira_token"];

fn service(name: &str) -> String {
    format!("Lekk {name}")
}

/// The Keychain account: this data folder, so test homes never touch the real one's items.
fn account(data: &Path) -> Result<String, String> {
    let account = data.to_string_lossy().into_owned();
    if account.contains(['"', '\\']) || account.chars().any(char::is_control) {
        return Err("the data folder path cannot name a Keychain item".into());
    }
    Ok(account)
}

/// Check a value before it is stored: a Slack webhook URL, or a token without spaces.
pub(crate) fn valid(name: &str, value: &str) -> bool {
    match name {
        "slack_webhook" => value.starts_with("https://hooks.slack.com/")
            && value.len() <= 512 && !value.chars().any(|c| c.is_whitespace() || c.is_control()),
        "linear_token" => !value.is_empty() && value.len() <= 512
            && !value.chars().any(|c| c.is_whitespace() || c.is_control()),
        // `email:api-token`, as Jira's basic auth takes it.
        "jira_token" => value.len() <= 512 && value.split_once(':').is_some_and(|(e, t)| e.contains('@') && !t.is_empty())
            && !value.chars().any(|c| c.is_whitespace() || c.is_control()),
        "jira_site" => value.len() <= 253 && value.contains('.') && !value.starts_with(['.', '-'])
            && value.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')),
        _ => false,
    }
}

/// Store `value`, or delete the item when it is empty.
pub(crate) fn set(data: &Path, name: &str, value: &str) -> Result<(), String> {
    if !NAMES.contains(&name) || !(value.is_empty() || valid(name, value)) {
        return Err(match name {
            "slack_webhook" => "Use a Slack webhook URL that starts with https://hooks.slack.com/.".into(),
            "jira_token" => "Use your Jira email and API token as email:token.".into(),
            "jira_site" => "Use your Jira site, such as acme.atlassian.net.".into(),
            _ => "This does not look like a Linear API key.".into(),
        });
    }
    let _lock = LOCK.lock().unwrap();
    let account = account(data)?;
    if let Some(exe) = bundled_executable() {
        restricted::set(&exe, &account, &restricted_service(name), value)?;
        return remove_legacy(&account, name);
    }
    legacy_set(&account, name, value)
}

fn legacy_set(account: &str, name: &str, value: &str) -> Result<(), String> {
    let service = service(name);
    let line = if value.is_empty() {
        format!("delete-generic-password -a \"{account}\" -s \"{service}\"\n")
    } else {
        let hex: String = value.bytes().map(|b| format!("{b:02x}")).collect();
        format!("add-generic-password -U -a \"{account}\" -s \"{service}\" -X {hex}\n")
    };
    let mut child = Command::new("/usr/bin/security").arg("-i")
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
        .spawn().map_err(|e| format!("Keychain: {e}"))?;
    child.stdin.take().ok_or("Keychain: no input")?.write_all(line.as_bytes()).map_err(|e| format!("Keychain: {e}"))?;
    child.wait().map_err(|e| format!("Keychain: {e}"))?;
    match (value.is_empty(), legacy_is_set(account, name)) {
        (true, _) | (false, true) => Ok(()),
        (false, false) => Err("Keychain did not store the value".into()),
    }
}

/// Whether the item exists. Reads only its attributes, never the secret.
pub(crate) fn is_set(data: &Path, name: &str) -> bool {
    let Ok(account) = account(data) else { return false };
    if bundled_executable().is_some() {
        return restricted::find(&account, &restricted_service(name), false).ok().flatten().is_some();
    }
    legacy_is_set(&account, name)
}

fn legacy_is_set(account: &str, name: &str) -> bool {
    Command::new("/usr/bin/security").args(["find-generic-password", "-a", account, "-s", &service(name)])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .status().is_ok_and(|s| s.success())
}

/// The stored value, or `None` when it is not set.
pub(crate) fn get(data: &Path, name: &str) -> Option<String> {
    let _lock = LOCK.lock().unwrap();
    let account = account(data).ok()?;
    if bundled_executable().is_some() {
        return restricted::find(&account, &restricted_service(name), true).ok().flatten();
    }
    legacy_get(&account, name)
}

pub(crate) fn migrate(data: &Path) {
    let Some(exe) = bundled_executable() else { return };
    let Ok(account) = account(data) else { return };
    let _lock = LOCK.lock().unwrap();
    for name in NAMES {
        let result = (|| {
            let legacy = service(name);
            if restricted::find(&account, &legacy, false)?.is_none() {
                return Ok(());
            }
            let service = restricted_service(name);
            if restricted::find(&account, &service, false)?.is_none() {
                let value = legacy_get(&account, name).ok_or("Keychain could not read the old credential")?;
                restricted::set(&exe, &account, &service, &value)?;
            }
            remove_legacy(&account, name)
        })();
        if let Err(e) = result {
            eprintln!("lekk: migrate Keychain item {name}: {e}");
        }
    }
}

fn remove_legacy(account: &str, name: &str) -> Result<(), String> {
    if legacy_is_set(account, name) {
        // The tool owns items it created. Security refuses to delete them from Lekk directly.
        legacy_set(account, name, "")?;
        if legacy_is_set(account, name) {
            return Err("Keychain did not remove the old credential".into());
        }
    }
    Ok(())
}

fn legacy_get(account: &str, name: &str) -> Option<String> {
    let out = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-a", account, "-s", &service(name), "-w"])
        .stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let value = String::from_utf8(out.stdout).ok()?.trim_end().to_owned();
    (out.status.success() && !value.is_empty()).then_some(value)
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_slack_hooks_and_plain_tokens_are_valid() {
        assert!(super::valid("slack_webhook", "https://hooks.slack.com/services/T/B/x"));
        assert!(!super::valid("slack_webhook", "https://evil.example/hook"));
        assert!(!super::valid("slack_webhook", "https://hooks.slack.com/a b"));
        assert!(super::valid("linear_token", "lin_api_abc"));
        assert!(!super::valid("linear_token", "two words"));
        assert!(super::valid("jira_token", "me@acme.com:ATT123"));
        assert!(!super::valid("jira_token", "ATT123"));
        assert!(super::valid("jira_site", "acme.atlassian.net"));
        assert!(!super::valid("jira_site", "evil.com/x?"));
        assert!(!super::valid("github_token", "x"));
    }
}
