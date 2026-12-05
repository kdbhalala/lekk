//! Processes an agent leaves behind. Some CLIs start a detached helper, such as `opencode serve
//! --service`, that outlives the agent and is shared by its next runs. Lekk stops only processes
//! that descend from an agent it started, and only once no agent of that kind runs any more.

use std::collections::HashMap;
use std::process::Command;

/// One process, with its start time so a reused pid is never mistaken for it.
#[derive(Clone, Debug)]
pub(crate) struct Proc {
    pub pid: u32,
    ppid: u32,
    pgid: u32,
    start: String,
}

/// Every process on this machine, from `ps`. Empty when `ps` fails.
pub(crate) fn table() -> Vec<Proc> {
    Command::new("/bin/ps")
        .args(["-A", "-o", "pid=,ppid=,pgid=,lstart="])
        .output()
        .map(|out| parse(&String::from_utf8_lossy(&out.stdout)))
        .unwrap_or_default()
}

fn parse(text: &str) -> Vec<Proc> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let mut number = || words.next()?.parse().ok();
            let (pid, ppid, pgid) = (number()?, number()?, number()?);
            let start = words.collect::<Vec<_>>().join(" ");
            Some(Proc { pid, ppid, pgid, start })
        })
        .collect()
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
        let _ = Command::new("/bin/kill").args([name, &p.pid.to_string()]).status();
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
    fn a_reused_pid_is_not_the_same_process() {
        let old = parse("  500   300   500 Sat Dec  5 06:00:00 2026")[0].clone();
        let orphaned = parse("  500     1   500 Sat Dec  5 06:00:00 2026")[0].clone();
        let reused = parse("  500     1   500 Sat Dec  5 07:00:00 2026")[0].clone();
        assert!(same(&old, &orphaned));
        assert!(!same(&old, &reused));
    }
}
