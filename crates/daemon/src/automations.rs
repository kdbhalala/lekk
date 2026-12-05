//! Automations: a saved prompt, agent kind and worktree that launchd starts on a schedule.
//! Each one is a plist in ~/Library/LaunchAgents that runs `lekk automation run ID`; the daemon
//! keeps no timer. Labels carry a hash of the data folder, so each LEKK_HOME owns its own plists.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;
use sha2::{Digest, Sha256};

const MAX: usize = 50;

fn text_ok(v: &Value, max: usize, one_line: bool) -> bool {
    v.as_str().is_some_and(|s| !s.trim().is_empty() && s.len() <= max && !(one_line && s.contains(['\n', '\r'])))
}

fn id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= 40 && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// `{"every": "hour" | "day" | "weekdays" | "week", "minute": 0-59, "hour": 0-23, "weekday": 0-6}`.
fn schedule_ok(s: &Value) -> bool {
    let n = |k: &str, max: u64| s[k].as_u64().is_some_and(|n| n <= max);
    n("minute", 59) && match s["every"].as_str() {
        Some("hour") => true,
        Some("day" | "weekdays") => n("hour", 23),
        Some("week") => n("hour", 23) && n("weekday", 6),
        _ => false,
    }
}

/// The `automations` setting: a short list of complete entries.
pub(crate) fn valid(list: &Value) -> bool {
    list.as_array().is_some_and(|list| list.len() <= MAX && list.iter().all(|a| {
        a["id"].as_str().is_some_and(id_ok)
            && text_ok(&a["name"], 60, true)
            && text_ok(&a["prompt"], 4000, false)
            && a["kind"].as_str().is_some_and(crate::kinds::known)
            && a["worktree"].as_str().is_some_and(|p| Path::new(p).is_absolute())
            && schedule_ok(&a["schedule"])
            && a["enabled"].is_boolean()
    }))
}

/// launchd calendar entries for a schedule. Weekday 0 is Sunday, as launchd counts.
fn calendar(s: &Value) -> Vec<Vec<(&'static str, u64)>> {
    let (minute, hour, weekday) = (s["minute"].as_u64().unwrap_or(0), s["hour"].as_u64().unwrap_or(0), s["weekday"].as_u64().unwrap_or(1));
    match s["every"].as_str() {
        Some("hour") => vec![vec![("Minute", minute)]],
        Some("weekdays") => (1..=5).map(|d| vec![("Hour", hour), ("Minute", minute), ("Weekday", d)]).collect(),
        Some("week") => vec![vec![("Hour", hour), ("Minute", minute), ("Weekday", weekday)]],
        _ => vec![vec![("Hour", hour), ("Minute", minute)]],
    }
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The plist that runs `lekk automation run ID`. `home` is LEKK_HOME when the daemon has one.
fn plist(label: &str, lekk: &Path, home: Option<&Path>, id: &str, schedule: &Value) -> String {
    let args: String = [&lekk.to_string_lossy(), "automation", "run", id].iter()
        .map(|a| format!("<string>{}</string>", xml(a))).collect();
    let env = home.map_or(String::new(), |h| format!(
        "<key>EnvironmentVariables</key><dict><key>LEKK_HOME</key><string>{}</string></dict>", xml(&h.to_string_lossy())));
    let times: String = calendar(schedule).iter().map(|entry| {
        let keys: String = entry.iter().map(|(k, v)| format!("<key>{k}</key><integer>{v}</integer>")).collect();
        format!("<dict>{keys}</dict>")
    }).collect();
    format!(r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>Label</key><string>{label}</string><key>ProgramArguments</key><array>{args}</array>{env}<key>StartCalendarInterval</key><array>{times}</array><key>StandardErrorPath</key><string>/dev/null</string></dict></plist>
"#)
}

/// `dev.lekk.<hash of the data folder>.`: every plist label of this data folder starts with it.
fn prefix(data: &Path) -> String {
    let hash: String = Sha256::digest(data.to_string_lossy().as_bytes())[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("dev.lekk.{hash}.")
}

fn agents_dir() -> Option<PathBuf> {
    std::env::var_os("LEKK_LAUNCH_AGENTS").map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/LaunchAgents")))
}

/// `launchctl` with `args` in the user's GUI domain. `LEKK_LAUNCHCTL` replaces it in tests.
fn launchctl(args: &[&str]) {
    let program = std::env::var_os("LEKK_LAUNCHCTL").unwrap_or_else(|| "/bin/launchctl".into());
    let _ = Command::new(program).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

fn domain() -> String {
    // SAFETY: getuid has no preconditions.
    format!("gui/{}", unsafe { libc::getuid() })
}

/// Make the LaunchAgents plists of `data` match the enabled automations in `list`.
pub(crate) fn sync(data: &Path, list: &Value) -> Result<(), String> {
    let dir = agents_dir().ok_or("no LaunchAgents folder")?;
    let lekk = super::server::lekk_binary().ok_or("the lekk binary is missing")?;
    let home = std::env::var_os("LEKK_HOME").map(PathBuf::from);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let prefix = prefix(data);
    let mut wanted = Vec::new();
    for a in list.as_array().into_iter().flatten().filter(|a| a["enabled"] == true) {
        let id = a["id"].as_str().filter(|id| id_ok(id)).ok_or("bad automation id")?;
        let label = format!("{prefix}{id}");
        let path = dir.join(format!("{label}.plist"));
        let text = plist(&label, &lekk, home.as_deref(), id, &a["schedule"]);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            launchctl(&["bootout", &format!("{}/{label}", domain())]);
            std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
            launchctl(&["bootstrap", &domain(), &path.to_string_lossy()]);
        }
        wanted.push(path);
    }
    for entry in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(label) = name.strip_suffix(".plist").filter(|l| l.starts_with(&prefix)) {
            if !wanted.contains(&path) {
                launchctl(&["bootout", &format!("{}/{label}", domain())]);
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(schedule: Value) -> Value {
        json!([{"id":"a1","name":"Nightly","prompt":"Run the tests","kind":"claude","worktree":"/src","schedule":schedule,"enabled":true}])
    }

    #[test]
    fn only_complete_entries_with_known_schedules_are_valid() {
        assert!(valid(&entry(json!({"every":"day","hour":9,"minute":30}))));
        assert!(valid(&entry(json!({"every":"hour","minute":5}))));
        assert!(!valid(&entry(json!({"every":"day","minute":30}))), "day needs an hour");
        assert!(!valid(&entry(json!({"every":"week","hour":9,"minute":0,"weekday":7}))));
        assert!(!valid(&entry(json!({"every":"minute","minute":1}))));
        let mut bad = entry(json!({"every":"hour","minute":5}));
        bad[0]["id"] = json!("../x");
        assert!(!valid(&bad));
    }

    #[test]
    fn the_plist_runs_lekk_on_the_calendar_and_escapes_paths() {
        let p = plist("dev.lekk.ab.a1", Path::new("/A&B/lekk"), Some(Path::new("/h")), "a1",
            &json!({"every":"weekdays","hour":9,"minute":30}));
        assert!(p.contains("<array><string>/A&amp;B/lekk</string><string>automation</string><string>run</string><string>a1</string></array>"), "{p}");
        assert!(p.contains("<key>LEKK_HOME</key><string>/h</string>"));
        assert_eq!(p.matches("<key>Weekday</key>").count(), 5);
        assert!(p.contains("<dict><key>Hour</key><integer>9</integer><key>Minute</key><integer>30</integer><key>Weekday</key><integer>1</integer></dict>"));
        assert!(!plist("l", Path::new("/l"), None, "a1", &json!({"every":"hour","minute":0})).contains("LEKK_HOME"));
        assert!(prefix(Path::new("/x")).starts_with("dev.lekk.") && prefix(Path::new("/x")) != prefix(Path::new("/y")));
    }
}
