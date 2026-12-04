use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use daemon::config;
use daemon::path_env::{agent_path, login_shell_path};
use daemon::paths;
use daemon::server::{bind, Daemon};
use lekk_core::Store;

fn home() -> PathBuf {
    // No temp-dir fallback: a shared dir would let another user plant the socket or DB.
    match std::env::var_os("HOME") {
        Some(h) if !h.is_empty() => PathBuf::from(h),
        _ => {
            eprintln!("lekk: HOME is not set");
            std::process::exit(1);
        }
    }
}

/// The programs the agent kinds run. Their PATH is resolved once at startup.
const AGENT_PROGRAMS: [&str; 3] = ["claude", "codex", "agy"];

fn main() {
    // A GUI or minimal-env start lacks the login PATH. Spawned agents inherit this one.
    let path = std::env::var("PATH").unwrap_or_default();
    std::env::set_var("PATH", agent_path(&AGENT_PROGRAMS, &path, login_shell_path));
    let lekk_home = std::env::var_os("LEKK_HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let (sock, data) = paths::resolve(lekk_home, runtime_dir, &home());

    let run = || -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(&data)?;
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700))?;
        let store = Store::open(&data.join("lekk.db"))?;
        let hibernate_after = config::hibernate_after(&data.join("config.json"))?;
        let listener = bind(&sock)?;
        eprintln!("lekk: listening on {}", sock.display());
        Daemon::new(store, hibernate_after).serve(listener);
        Ok(())
    };
    if let Err(e) = run() {
        eprintln!("lekk: {e}");
        std::process::exit(1);
    }
}
