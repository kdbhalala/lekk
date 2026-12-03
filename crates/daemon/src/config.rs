//! Daemon settings from `config.json` in the data dir. A missing file means the defaults.

use std::io;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
