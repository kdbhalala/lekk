use std::path::PathBuf;

use daemon::server::{bind, Daemon};
use lekk_core::Store;

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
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
        let store = Store::open(&data.join("lekk.db"))?;
        let listener = bind(&sock)?;
        eprintln!("lekk: listening on {}", sock.display());
        Daemon::new(store).serve(listener);
        Ok(())
    };
    if let Err(e) = run() {
        eprintln!("lekk: {e}");
        std::process::exit(1);
    }
}
