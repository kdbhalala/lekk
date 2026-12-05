//! Processes an agent leaves behind. Some CLIs start a detached helper, such as `opencode serve
//! --service`, that outlives the agent and is shared by its next runs. Lekk stops only processes
//! that descend from an agent it started, and only once no agent of that kind runs any more.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// One process, with its start time so a reused pid is never mistaken for it.
#[derive(Clone, Debug)]
pub(crate) struct Proc {
    pub pid: u32,
    ppid: u32,
    pgid: u32,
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

/// Split detached processes into the agent's own helpers, which run its program (such as
/// `opencode serve`), and the rest, such as a dev server the agent started, which keep running.
pub(crate) fn by_program(
    detached: Vec<Proc>,
    program: Option<&Path>,
    exe: impl Fn(u32) -> Option<PathBuf>,
) -> (Vec<Proc>, Vec<Proc>) {
    detached.into_iter().partition(|p| program.is_some() && exe(p.pid).as_deref() == program)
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
    fn only_detached_processes_running_the_agents_program_are_its_helpers() {
        let table = parse(PS);
        let detached = descendants(&table, 300);
        let exe = |pid| Some(PathBuf::from(if pid == 301 { "/bin/node" } else { "/opt/opencode" }));
        let (own, other) = by_program(detached.clone(), Some(Path::new("/opt/opencode")), exe);
        assert_eq!((pids(&own), pids(&other)), (vec![302], vec![301]));
        let (own, other) = by_program(detached, None, exe);
        assert_eq!((own.len(), other.len()), (0, 2));
        assert_eq!(executable(std::process::id()), std::env::current_exe().unwrap().canonicalize().ok());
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
