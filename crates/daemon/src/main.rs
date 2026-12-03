use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use daemon::config;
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

fn main() {
    // Socket under the runtime dir (or the user cache dir on macOS); state under Application Support.
    let sock = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join("Library/Caches"))
        .join("lekk/lekk.sock");
    let data = home().join("Library/Application Support/lekk");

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
