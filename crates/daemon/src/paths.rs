//! Where the daemon keeps its socket and state.

use std::path::{Path, PathBuf};

/// Socket and state directory. `lekk_home` (LEKK_HOME) puts both in one directory.
/// Without it, the socket goes under the runtime dir (or the macOS cache dir) and state under Application Support.
pub fn resolve(lekk_home: Option<PathBuf>, runtime_dir: Option<PathBuf>, home: &Path) -> (PathBuf, PathBuf) {
    if let Some(dir) = lekk_home {
        return (dir.join("lekk.sock"), dir);
    }
    let sock_base = runtime_dir.unwrap_or_else(|| home.join("Library/Caches"));
    (
        sock_base.join("lekk/lekk.sock"),
        home.join("Library/Application Support/lekk"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lekk_home_holds_socket_and_state() {
        let (sock, data) = resolve(Some("/tmp/h".into()), Some("/run".into()), Path::new("/Users/x"));
        assert_eq!(sock, Path::new("/tmp/h/lekk.sock"));
        assert_eq!(data, Path::new("/tmp/h"));
    }

    #[test]
    fn defaults_without_lekk_home() {
        let home = Path::new("/Users/x");
        let (sock, data) = resolve(None, None, home);
        assert_eq!(sock, Path::new("/Users/x/Library/Caches/lekk/lekk.sock"));
        assert_eq!(data, Path::new("/Users/x/Library/Application Support/lekk"));
        let (sock, _) = resolve(None, Some("/run".into()), home);
        assert_eq!(sock, Path::new("/run/lekk/lekk.sock"));
    }
}
