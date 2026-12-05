//! Processes an agent leaves behind. Some CLIs start a detached helper, such as `opencode serve
//! --service`, that outlives the agent and is shared by its next runs. Lekk stops only processes
//! that descend from an agent it started, and only once no agent of that kind runs any more.

use std::collections::HashMap;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// One process, with its start time so a reused pid is never mistaken for it.
#[derive(Clone, Debug)]
pub(crate) struct Proc {
    pub pid: u32,
    ppid: u32,
    pub pgid: u32,
    start: String,
}

/// The environment variable that tags every process of one agent launch.
pub(crate) const RUN_VAR: &str = "LEKK_RUN";

/// Every process on this machine, from `ps`. Empty when `ps` fails.
pub(crate) fn table() -> Vec<Proc> {
    ps(&["-A", "-o", "pid=,ppid=,pgid=,lstart="]).lines().filter_map(|l| parse_line(l).map(|(p, _)| p)).collect()
}

/// Processes whose environment holds `LEKK_RUN=<run>`. macOS hides the environment of its own
/// system binaries, so a helper that is one is not found; agent CLIs and their helpers are not.
pub(crate) fn tagged(run: &str) -> Vec<Proc> {
    let text = ps(&["-E", "-A", "-o", "pid=,ppid=,pgid=,lstart=,command="]);
    find_tagged(&text, run)
}

fn find_tagged(text: &str, run: &str) -> Vec<Proc> {
    let tag = format!("{RUN_VAR}={run}");
    text.lines()
        .filter_map(parse_line)
        .filter(|(_, rest)| rest.split_whitespace().any(|word| word == tag))
        .map(|(p, _)| p)
        .collect()
}

fn ps(args: &[&str]) -> String {
    Command::new("/bin/ps").args(args).output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default()
}

/// One `ps` line: pid, ppid, pgid, the 5 words of `lstart`, then anything after them.
fn parse_line(line: &str) -> Option<(Proc, &str)> {
    let mut rest = line.trim_start();
    let mut word = || {
        let (w, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        rest = tail.trim_start();
        (!w.is_empty()).then_some(w)
    };
    let (pid, ppid, pgid) = (word()?.parse().ok()?, word()?.parse().ok()?, word()?.parse().ok()?);
    let start = (0..5).map(|_| word()).collect::<Option<Vec<_>>>()?.join(" ");
    Some((Proc { pid, ppid, pgid, start }, rest))
}

#[cfg(test)]
fn parse(text: &str) -> Vec<Proc> {
    text.lines().filter_map(|l| parse_line(l).map(|(p, _)| p)).collect()
}

/// The processes below `root`, not `root` itself.
pub(crate) fn descendants(table: &[Proc], root: u32) -> Vec<Proc> {
    let mut found: Vec<Proc> = Vec::new();
    let mut parents = vec![root];
    while let Some(parent) = parents.pop() {
        for p in table.iter().filter(|p| p.ppid == parent && p.pid != root) {
            if !found.iter().any(|f| f.pid == p.pid) {
                parents.push(p.pid);
                found.push(p.clone());
            }
        }
    }
    found
}

/// Split an agent's descendants: those in its own process group end with it; the rest are
/// detached helpers that other runs of the same kind may share.
pub(crate) fn split(tree: Vec<Proc>, agent_group: u32) -> (Vec<Proc>, Vec<Proc>) {
    tree.into_iter().partition(|p| p.pgid == agent_group)
}

/// The nearest npm package containing the canonical program, or the program itself.
pub(crate) fn install_root(program: &Path) -> &Path {
    program.ancestors().skip(1).find(|path| {
        let Some(parent) = path.parent() else { return false };
        let scoped = path.file_name().is_some_and(|name| name.as_bytes().starts_with(b"@"));
        let parent_is_scope = parent.file_name().is_some_and(|name| name.as_bytes().starts_with(b"@"));
        (!scoped && parent.ends_with("node_modules"))
            || (parent_is_scope && parent.parent().is_some_and(|p| p.ends_with("node_modules")))
    }).unwrap_or(program)
}

/// Managed Pi replaces its process title, so its original Node arguments may be gone at shutdown.
pub(crate) fn managed_pi_entry(launcher: &Path) -> Option<PathBuf> {
    let install = launcher.parent()?.parent()?.join("install");
    let version = std::fs::read_to_string(install.join("current-version")).ok()?;
    let version = version.trim();
    if !matches!(Path::new(version).components().collect::<Vec<_>>().as_slice(), [std::path::Component::Normal(_)]) {
        return None;
    }
    crate::path_env::resolve(
        install.join("releases").join(version).join("node_modules/.bin/pi").to_str()?,
        "",
    )
}

/// Check the executable and each file argument against the agent's install roots.
fn matches_root(roots: &[PathBuf], files: impl IntoIterator<Item = PathBuf>) -> bool {
    files.into_iter().any(|file| roots.iter().any(|root| file.starts_with(root)))
}

pub(crate) fn by_root(
    detached: Vec<Proc>,
    roots: &[PathBuf],
) -> (Vec<Proc>, Vec<Proc>) {
    detached.into_iter().partition(|p| {
        !roots.is_empty() && (matches_root(roots, executable(p.pid))
            || matches_root(roots, file_args(p.pid)))
    })
}

/// A shell launcher can exec Node with a different entry point, as Pi does.
pub(crate) fn node_entry(pid: u32) -> Option<PathBuf> {
    if executable(pid)?.file_name()? != "node" {
        return None;
    }
    let args = arguments(pid)?;
    let entry = resolve_file(args.get(1)?, || cwd(pid))?;
    (install_root(&entry) != entry).then_some(entry)
}

fn file_args(pid: u32) -> impl Iterator<Item = PathBuf> {
    let directory = std::cell::OnceCell::new();
    arguments(pid).unwrap_or_default().into_iter().skip(1)
        .filter_map(move |arg| resolve_file(&arg, || directory.get_or_init(|| cwd(pid)).clone()))
}

fn resolve_file(arg: &Path, cwd: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
    if arg.as_os_str().is_empty() || arg.as_os_str().as_bytes().starts_with(b"-") {
        return None;
    }
    let path = if arg.is_absolute() { arg.canonicalize() } else { cwd()?.join(arg).canonicalize() }.ok()?;
    path.is_file().then_some(path)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn cwd(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(target_os = "macos")]
pub(crate) fn cwd(pid: u32) -> Option<PathBuf> {
    let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::uninit();
    let size = std::mem::size_of_val(&info) as i32;
    // SAFETY: proc_pidinfo writes at most size bytes into the output buffer.
    let read = unsafe {
        libc::proc_pidinfo(pid.try_into().ok()?, libc::PROC_PIDVNODEPATHINFO, 0, info.as_mut_ptr().cast(), size)
    };
    if read != size {
        return None;
    }
    // SAFETY: a full result initializes the structure.
    let path = unsafe { info.assume_init() }.pvi_cdir.vip_path;
    let bytes: Vec<_> = path.into_iter().flatten().map(|c| c as u8).take_while(|&b| b != 0).collect();
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
}

fn arguments(pid: u32) -> Option<Vec<PathBuf>> {
    #[cfg(not(target_os = "macos"))]
    let (raw, argc, offset) = (std::fs::read(format!("/proc/{pid}/cmdline")).ok()?, usize::MAX, 0);
    #[cfg(target_os = "macos")]
    let (raw, argc, offset) = {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid.try_into().ok()?];
        let mut size = 0;
        // SAFETY: sysctl reads the MIB and reports the buffer size through size.
        if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, std::ptr::null_mut(), &mut size, std::ptr::null_mut(), 0) } != 0 {
            return None;
        }
        let mut raw = vec![0u8; size];
        // SAFETY: raw is writable for size bytes.
        if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, raw.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) } != 0 {
            return None;
        }
        raw.truncate(size);
        let argc = i32::from_ne_bytes(raw.get(..4)?.try_into().ok()?).try_into().ok()?;
        // The executable path precedes argv, with NUL padding in between.
        let end = 4 + raw.get(4..)?.iter().position(|&b| b == 0)?;
        let offset = end + raw.get(end..)?.iter().position(|&b| b != 0)?;
        (raw, argc, offset)
    };
    Some(raw.get(offset..)?.split(|&b| b == 0).take(argc)
        .map(|arg| PathBuf::from(std::ffi::OsStr::from_bytes(arg))).collect())
}

/// The executable file of a running process, symlinks followed.
pub(crate) fn executable(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let path = {
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let pid = i32::try_from(pid).ok()?;
        // SAFETY: the buffer is valid for its full length, which is passed as its size.
        let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        buf.truncate(usize::try_from(len).ok().filter(|&n| n > 0)?);
        PathBuf::from(<std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(buf))
    };
    #[cfg(not(target_os = "macos"))]
    let path = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    path.canonicalize().ok()
}

/// Add the detached helpers of a stopped agent of `kind`. Returns those to stop now: all of that
/// kind's helpers once no other agent of the kind still runs, else none.
pub(crate) fn release(
    kept: &mut HashMap<String, Vec<Proc>>,
    kind: &str,
    helpers: Vec<Proc>,
    kind_still_runs: bool,
) -> Vec<Proc> {
    kept.entry(kind.to_owned()).or_default().extend(helpers);
    if kind_still_runs {
        return Vec::new();
    }
    kept.remove(kind).unwrap_or_default()
}

/// Send SIGTERM to each process that still runs with the same start time, then SIGKILL to any
/// left after `GRACE`. `opencode serve` starts a slow shutdown on the first SIGTERM and can hang.
pub(crate) fn stop(procs: &[Proc]) {
    if procs.is_empty() {
        return;
    }
    signal(procs, "-TERM");
    let procs = procs.to_vec();
    std::thread::spawn(move || {
        std::thread::sleep(GRACE);
        signal(&procs, "-KILL");
    });
}

const GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// The same process: pid and start time. Its parent changes to 1 once the agent exits.
fn same(a: &Proc, b: &Proc) -> bool {
    a.pid == b.pid && a.start == b.start
}

fn signal(procs: &[Proc], name: &str) {
    let now = table();
    for p in procs.iter().filter(|p| now.iter().any(|n| same(n, p))) {
        // A process may end between the check and the signal; that is fine.
        let _ = Command::new("/bin/kill").args([name, &p.pid.to_string()])
            .stderr(std::process::Stdio::null()).status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PS: &str = "\
    1     0     1 Sat Dec  5 06:00:00 2026
  100     1   100 Sat Dec  5 06:10:00 2026
  200   100   200 Sat Dec  5 06:11:00 2026
  201   200   200 Sat Dec  5 06:11:01 2026
  300   200   300 Sat Dec  5 06:11:02 2026
  301   300   301 Sat Dec  5 06:11:03 2026
  302   300   300 Sat Dec  5 06:11:04 2026
  400     1   400 Sat Dec  5 06:12:00 2026
";

    fn pids(procs: &[Proc]) -> Vec<u32> {
        let mut pids: Vec<u32> = procs.iter().map(|p| p.pid).collect();
        pids.sort_unstable();
        pids
    }

    #[test]
    fn only_the_agents_own_tree_is_considered() {
        let table = parse(PS);
        assert_eq!(table.len(), 8);
        assert_eq!(table[1].start, "Sat Dec 5 06:10:00 2026");
        // Agent 200 runs a child in its group (201) and a detached serve (300) with its own MCP child (301).
        let tree = descendants(&table, 200);
        assert_eq!(pids(&tree), [201, 300, 301, 302]);
        let (own, detached) = split(tree, 200);
        assert_eq!(pids(&own), [201]);
        assert_eq!(pids(&detached), [300, 301, 302]);
        // A user's own serve (400) is not below any agent.
        assert!(descendants(&table, 100).iter().all(|p| p.pid != 400));
    }

    #[test]
    fn shared_helpers_stop_with_the_last_agent_of_their_kind() {
        let table = parse(PS);
        let serve = descendants(&table, 300);
        let mut kept = HashMap::new();
        assert!(release(&mut kept, "opencode", vec![table[4].clone()], true).is_empty());
        assert!(release(&mut kept, "copilot", Vec::new(), false).is_empty());
        let stopped = release(&mut kept, "opencode", serve, false);
        assert_eq!(pids(&stopped), [300, 301, 302]);
        assert!(kept.is_empty());
    }

    #[test]
    fn leftovers_are_found_by_their_launch_token_only() {
        let text = "\
  300     1   300 Sat Dec  5 06:11:02 2026     opencode serve PATH=/bin LEKK_RUN=abc HOME=/h
  301     1   301 Sat Dec  5 06:11:03 2026     opencode serve LEKK_RUN=abcd
  302     1   302 Sat Dec  5 06:11:04 2026     sh -c echo LEKK_RUN=abc-x
  303     1   303 Sat Dec  5 06:11:05 2026     node mcp LEKK_RUN=abc
";
        assert_eq!(pids(&find_tagged(text, "abc")), [300, 303]);
        assert!(find_tagged(text, "").is_empty());
    }

    #[test]
    fn install_root_uses_the_nearest_package() {
        for (program, root) in [
            ("/opt/node_modules/@openai/codex/bin/codex.js", "/opt/node_modules/@openai/codex"),
            ("/opt/node_modules/a/node_modules/b/cli.js", "/opt/node_modules/a/node_modules/b"),
            ("/opt/node_modules/@scope", "/opt/node_modules/@scope"),
            ("/opt/opencode", "/opt/opencode"),
        ] {
            assert_eq!(install_root(Path::new(program)), Path::new(root));
        }
    }

    #[test]
    fn node_helpers_match_by_file_argument() {
        let roots = [PathBuf::from("/opt/node_modules/@github/copilot"), PathBuf::from("/opt/opencode")];
        let matches = |files: &[&str]| matches_root(&roots, files.iter().map(PathBuf::from));
        assert!(matches(&["/opt/opencode"]));
        assert!(matches(&["/bin/node", "/opt/node_modules/@github/copilot/mcp helper.js"]));
        assert!(!matches(&["/bin/node", "/project/server.js"]));
        assert!(!matches(&["/bin/node", "/home/.npm/_npx/node_modules/@github/copilot/mcp.js"]));
        assert!(!matches(&["/bin/node", "/opt/node_modules/@github/copilot-other/mcp.js"]));
        assert!(!matches(&["/bin/python3"]));
    }

    #[test]
    fn reads_current_process() {
        let pid = std::process::id();
        assert_eq!(executable(pid), std::env::current_exe().unwrap().canonicalize().ok());
        assert_eq!(cwd(pid), std::env::current_dir().unwrap().canonicalize().ok());
        assert!(arguments(pid).is_some_and(|args| !args.is_empty()));
    }

    #[test]
    fn a_reused_pid_is_not_the_same_process() {
        let old = parse("  500   300   500 Sat Dec  5 06:00:00 2026")[0].clone();
        let orphaned = parse("  500     1   500 Sat Dec  5 06:00:00 2026")[0].clone();
        let reused = parse("  500     1   500 Sat Dec  5 07:00:00 2026")[0].clone();
        assert!(same(&old, &orphaned));
        assert!(!same(&old, &reused));
    }
}
