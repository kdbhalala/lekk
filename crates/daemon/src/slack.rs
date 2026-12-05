//! Post an agent's "needs input" and "finished" moments to a Slack incoming webhook.
//! curl reads the URL and body from a config on stdin, so the webhook never shows in a process list.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::json;

/// A double-quoted curl config value.
pub(crate) fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The curl config that posts `text` to `webhook`.
fn config(webhook: &str, text: &str) -> String {
    let body = json!({ "text": text }).to_string();
    format!("url = {}\nheader = \"Content-Type: application/json\"\ndata-binary = {}\nmax-time = 10\nsilent\nfail\n",
        quote(webhook), quote(&body))
}

/// The message for agent `name` entering `status`; `None` for statuses Slack does not hear about.
pub(crate) fn message(name: &str, status: &str) -> Option<String> {
    // Slack reads <…> as links and mentions such as <!channel>: escape them, and cap the title.
    let name: String = name.chars().take(120).collect::<String>()
        .replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    match status {
        "waiting" => Some(format!("{name} needs input")),
        "idle" => Some(format!("{name} finished")),
        _ => None,
    }
}

/// Post on a thread of its own; a failure only logs. `LEKK_CURL` replaces curl in tests.
pub(crate) fn post(webhook: String, text: String) {
    std::thread::spawn(move || {
        let curl = std::env::var_os("LEKK_CURL").unwrap_or_else(|| "/usr/bin/curl".into());
        let run = Command::new(curl).args(["-K", "-"])
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
            .and_then(|mut child| {
                child.stdin.take().ok_or_else(|| std::io::Error::other("no stdin"))?
                    .write_all(config(&webhook, &text).as_bytes())?;
                child.wait()
            });
        match run {
            Ok(status) if status.success() => {}
            Ok(status) => eprintln!("lekk: Slack post failed: curl exited with {status}"),
            Err(e) => eprintln!("lekk: Slack post failed: {e}"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_escapes_the_body_and_messages_cover_two_statuses() {
        let c = config("https://hooks.slack.com/services/x", "Fix \"login\" needs input");
        assert!(c.starts_with("url = \"https://hooks.slack.com/services/x\"\n"));
        assert!(c.contains(r#"data-binary = "{\"text\":\"Fix \\\"login\\\" needs input\"}""#), "{c}");
        assert_eq!(message("Fix login (Claude)", "waiting").as_deref(), Some("Fix login (Claude) needs input"));
        assert_eq!(message("a", "idle").as_deref(), Some("a finished"));
        assert_eq!(message("a", "running"), None);
        assert_eq!(message("<!channel> & co", "idle").as_deref(), Some("&lt;!channel&gt; &amp; co finished"));
    }
}
