//! Program resume reports (OSC 7577). A program in a Lekk terminal tells how to start it again;
//! after a restart Lekk runs that command in the terminal's new shell.
//! Format: `ESC ] 7577 ; pid=N:time=T:argv=B64,B64…[:cwd=B64]:mac=HEX ST`, or `clear=1` in place of
//! `argv`. `mac` is SHA-256 of the body before `:mac=`, then `:`, then the terminal's token.

use base64::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// The env var that carries the terminal's token. Its presence tells programs Lekk supports reports.
pub(crate) const TOKEN_VAR: &str = "OSC7577_TOKEN";
/// Reports whose time is further than this from the clock are ignored.
const CLOCK_WINDOW: u64 = 60;
const KNOWN: [&str; 6] = ["pid", "time", "argv", "cwd", "clear", "need"];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Report {
    /// Start `argv` in `cwd` after a restart. `pid` owns the record.
    Resume { pid: u32, argv: Vec<String>, cwd: Option<String> },
    Clear { pid: u32 },
}

impl Report {
    /// The stored form of a resume record.
    pub(crate) fn record(&self) -> Option<Value> {
        match self {
            Report::Resume { pid, argv, cwd } => Some(json!({"pid":pid,"argv":argv,"cwd":cwd})),
            Report::Clear { .. } => None,
        }
    }
}

fn decode(b64: &str) -> Result<String, String> {
    let bytes = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(b64.trim_end_matches('='))
        .map_err(|_| "bad base64")?;
    let text = String::from_utf8(bytes).map_err(|_| "not UTF-8")?;
    if text.chars().any(char::is_control) {
        return Err("control character".into());
    }
    Ok(text)
}

/// Parse and check one report body (the bytes after `7577;`).
pub(crate) fn parse(body: &[u8], token: &str, now: u64) -> Result<Report, String> {
    let body = std::str::from_utf8(body).map_err(|_| "not UTF-8")?;
    let (signed, mac) = body.rsplit_once(":mac=").ok_or("no mac")?;
    let want = Sha256::digest(format!("{signed}:{token}").as_bytes());
    let want: String = want.iter().map(|b| format!("{b:02x}")).collect();
    if mac != want {
        return Err("mac does not match".into());
    }
    let mut pid = None;
    let (mut time, mut argv, mut cwd, mut clear) = (None, None, None, false);
    for pair in signed.split(':') {
        let (key, value) = pair.split_once('=').ok_or("pair without =")?;
        match key {
            "pid" => pid = value.parse::<u32>().ok().filter(|p| *p > 0),
            "time" => time = value.parse::<u64>().ok(),
            "argv" => argv = Some(value.split(',').map(decode).collect::<Result<Vec<_>, _>>()?),
            "cwd" => cwd = Some(decode(value)?),
            "clear" => clear = value == "1",
            "need" if value.split(',').any(|k| !KNOWN.contains(&k)) => return Err("needs an unknown key".into()),
            _ => {}
        }
    }
    let pid = pid.ok_or("no pid")?;
    if time.is_none_or(|t| t.abs_diff(now) > CLOCK_WINDOW) {
        return Err("time is outside the clock window".into());
    }
    if cwd.as_deref().is_some_and(|c| !c.starts_with('/')) {
        return Err("cwd must be absolute".into());
    }
    match (argv, clear) {
        (None, true) => Ok(Report::Clear { pid }),
        (Some(argv), false) => {
            let program = argv.first().filter(|p| !p.is_empty()).ok_or("empty argv")?;
            if program.contains('/') && !program.starts_with('/') {
                return Err("program must be a bare name or an absolute path".into());
            }
            Ok(Report::Resume { pid, argv, cwd })
        }
        _ => Err("send argv or clear=1".into()),
    }
}

/// The shell line that starts a stored record again: `cd DIR && exec`-free, so the shell stays.
pub(crate) fn command_line(record: &Value) -> Option<String> {
    let argv: Vec<String> = serde_json::from_value(record["argv"].clone()).ok()?;
    if argv.is_empty() {
        return None;
    }
    let quoted: Vec<_> = argv.iter().map(|a| crate::claude::shell_quote(a)).collect();
    let run = quoted.join(" ");
    Some(match record["cwd"].as_str() {
        Some(cwd) => format!("cd {} && {run}\r", crate::claude::shell_quote(cwd)),
        None => format!("{run}\r"),
    })
}

/// Block until process `pid` exits, without polling. Returns at once when it is already gone.
pub(crate) fn wait_exit(pid: u32) {
    // SAFETY: plain kqueue calls on a descriptor this function owns; the event struct is zeroed first.
    unsafe {
        let kq = libc::kqueue();
        if kq < 0 {
            return;
        }
        let mut ev: libc::kevent = std::mem::zeroed();
        ev.ident = pid as usize;
        ev.filter = libc::EVFILT_PROC;
        ev.flags = libc::EV_ADD | libc::EV_ONESHOT;
        ev.fflags = libc::NOTE_EXIT;
        let mut out: libc::kevent = std::mem::zeroed();
        if libc::kevent(kq, &ev, 1, std::ptr::null_mut(), 0, std::ptr::null()) == 0 {
            libc::kevent(kq, std::ptr::null(), 0, &mut out, 1, std::ptr::null());
        }
        libc::close(kq);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The spec's example: token "dummy-token-replace-me", nvim -S with a session file.
    fn sign(signed: &str, token: &str) -> String {
        let mac: String = Sha256::digest(format!("{signed}:{token}").as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        format!("{signed}:mac={mac}")
    }

    #[test]
    fn a_signed_report_parses_and_a_wrong_token_or_time_does_not() {
        let b = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let signed = format!("pid=74877:time=1795543200:argv={},{},{}:cwd={}", b("nvim"), b("-S"), b("/s.vim"), b("/src"));
        let body = sign(&signed, "dummy-token-replace-me");
        assert_eq!(parse(body.as_bytes(), "dummy-token-replace-me", 1_795_543_210).unwrap(), Report::Resume {
            pid: 74877, argv: vec!["nvim".into(), "-S".into(), "/s.vim".into()], cwd: Some("/src".into()),
        });
        assert!(parse(body.as_bytes(), "other-token-0123456789", 1_795_543_210).is_err());
        assert!(parse(body.as_bytes(), "dummy-token-replace-me", 1_795_543_400).is_err(), "stale");
        let clear = sign("pid=74877:time=1795543200:clear=1", "dummy-token-replace-me");
        assert_eq!(parse(clear.as_bytes(), "dummy-token-replace-me", 1_795_543_200).unwrap(), Report::Clear { pid: 74877 });
        let relative = sign(&format!("pid=1:time=1795543200:argv={}", b("bin/x")), "t");
        assert!(parse(relative.as_bytes(), "t", 1_795_543_200).is_err());
        let need = sign(&format!("pid=1:time=1795543200:argv={}:need=frobnicate", b("x")), "t");
        assert!(parse(need.as_bytes(), "t", 1_795_543_200).is_err());
    }

    #[test]
    fn a_record_becomes_a_quoted_shell_line() {
        let record = json!({"pid":1,"argv":["pi","--resume","a b'c"],"cwd":"/my dir"});
        assert_eq!(command_line(&record).unwrap(), "cd '/my dir' && 'pi' '--resume' 'a b'\\''c'\r");
    }

    #[test]
    fn waiting_on_a_finished_process_returns() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        wait_exit(pid);
    }
}
