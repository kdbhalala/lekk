//! Agent rows from daemon replies, grouped by project. Pure, no GUI code.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRow {
    pub id: String,
    pub kind: String,
    /// The daemon's display name for the kind; "" from an older daemon.
    pub kind_name: String,
    pub status: String,
    /// "" when unset or when the daemon is older than the title field.
    pub title: String,
    pub terminal_default: String,
    pub terminal_title: String,
    pub can_fork: bool,
    pub branch: String,
    /// The repo the agent belongs to. Falls back to the worktree.
    pub repo: String,
    /// Prompts the daemon holds until the agent can read them, oldest first.
    pub queued: Vec<String>,
    pub parent: String,
    pub worktree: String,
    pub ports: Vec<u16>,
    /// Unix seconds of the last output or status change, when the daemon saw one.
    pub active_at: Option<u64>,
}

/// Agent kinds the New agent panel offers: wire name and label.
pub const KINDS: [(&str, &str); 5] = [
    ("claude", "Claude"),
    ("codex", "Codex"),
    ("agy", "Antigravity"),
    ("cmd", "Command"),
    ("shell", "Shell"),
];

/// One agent kind from the daemon's `kinds` reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindRow {
    pub id: String,
    pub label: String,
    /// The kind's program is on the daemon's PATH.
    pub installed: bool,
    pub chat: bool,
    pub models: Vec<String>,
}

pub fn parse_kinds(reply: &Value) -> Vec<KindRow> {
    reply["kinds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|k| {
            Some(KindRow {
                id: k["id"].as_str()?.to_owned(),
                label: k["label"].as_str()?.to_owned(),
                installed: k["installed"].as_bool()?,
                chat: k["chat"].as_bool().unwrap_or(false),
                models: k["models"].as_array().into_iter().flatten()
                    .filter_map(|model| model.as_str().map(str::to_owned)).collect(),
            })
        })
        .collect()
}

/// Installed kinds first, then the others. Each group keeps the daemon's order.
pub fn picker_order(kinds: &[KindRow]) -> (Vec<&KindRow>, Vec<&KindRow>) {
    kinds.iter().partition(|k| k.installed)
}

impl AgentRow {
    /// Counted as an agent in status and notifications.
    pub fn listed(&self) -> bool {
        !self.is_terminal()
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self.kind.as_str(), "cmd" | "shell")
    }

    pub fn needs_input(&self) -> bool {
        self.listed() && self.status == "waiting"
    }

    /// Display name of the kind: the daemon's, then the built-in one. A plain command shows its raw kind.
    pub fn kind_label(&self) -> &str {
        if !self.kind_name.is_empty() {
            return &self.kind_name;
        }
        KINDS
            .iter()
            .find(|(k, _)| *k == self.kind)
            .map_or(self.kind.as_str(), |(_, label)| label)
    }

    /// The daemon advertises which kinds write readable chat transcripts.
    pub fn has_chat(&self, kinds: &[KindRow]) -> bool {
        kinds.iter().any(|kind| kind.id == self.kind && kind.chat)
    }

    /// The agent runs in its own git worktree, not in the repo checkout itself.
    pub fn has_worktree(&self) -> bool {
        let wt = self.worktree.trim_end_matches('/');
        !wt.is_empty() && wt != self.repo
    }

    /// A terminal uses its custom, live, or default name. An agent falls back to its branch or kind.
    pub fn label(&self) -> &str {
        if !self.terminal_default.is_empty() {
            return [&self.title, &self.terminal_title].into_iter()
                .find(|s| !s.trim().is_empty())
                .unwrap_or(&self.terminal_default);
        }
        [&self.title, &self.branch]
            .into_iter()
            .find(|s| !s.trim().is_empty())
            .map_or_else(|| self.kind_label(), |s| s.as_str())
    }

    /// The sidebar's second line: always the kind, then the branch unless the first line shows it.
    pub fn meta(&self) -> String {
        match self.branch.as_str() {
            "" => self.kind_label().to_owned(),
            b if b == self.label() => self.kind_label().to_owned(),
            b => format!("{} · {b}", self.kind_label()),
        }
    }
}

pub fn parse_agents(reply: &Value) -> Vec<AgentRow> {
    reply["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(parse_agent)
        .collect()
}

/// One agent object from a list reply or an `agent_status` push.
pub fn parse_agent(a: &Value) -> Option<AgentRow> {
    let text = |k: &str| a[k].as_str().unwrap_or_default().to_string();
    let repo = Some(text("repo"))
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| text("worktree"));
    let repo = match repo.trim_end_matches('/') {
        "" => repo,
        trimmed => trimmed.to_string(),
    };
    let kind: String = a["kind"].as_str()?.into();
    let status: String = a["status"].as_str()?.into();
    Some(AgentRow {
        id: a["id"].as_str()?.into(),
        kind,
        kind_name: text("kind_label"),
        status,
        title: text("title"),
        terminal_default: text("terminal_default"),
        terminal_title: text("terminal_title"),
        can_fork: a["can_fork"] == true,
        branch: text("branch"),
        repo,
        queued: a["queued"].as_array().into_iter().flatten()
            .filter_map(|q| q.as_str().map(str::to_owned)).collect(),
        parent: text("parent"),
        worktree: text("worktree"),
        ports: a["ports"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| u16::try_from(p.as_u64()?).ok())
            .collect(),
        active_at: a["active_at"].as_u64(),
    })
}

/// Sidebar word for a status that is not plain running.
pub fn status_word(status: &str) -> Option<&'static str> {
    Some(match status {
        "waiting" => "Needs input",
        "idle" => "Idle",
        "hibernated" => "Hibernated",
        "done" => "Exited",
        "failed" => "Failed",
        _ => return None,
    })
}

/// Short age of `then` at `now`, both Unix seconds: "now", "5m", "3h", "2d".
pub fn ago(now: u64, then: u64) -> String {
    match now.saturating_sub(then) {
        s if s < 60 => "now".into(),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

#[test]
fn ages_and_status_words() {
    assert_eq!(ago(100, 100), "now");
    assert_eq!(ago(100, 200), "now");
    assert_eq!(ago(200, 50), "2m");
    assert_eq!(ago(7300, 0), "2h");
    assert_eq!(ago(200_000, 0), "2d");
    assert_eq!(status_word("waiting"), Some("Needs input"));
    assert_eq!(status_word("done"), Some("Exited"));
    assert_eq!(status_word("running"), None);
}

/// The last path part: "/x/lekk" is "lekk".
pub fn folder_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    trimmed
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeRow {
    pub repo: String,
    pub path: String,
    pub branch: String,
}

impl WorktreeRow {
    pub fn main(&self) -> bool {
        self.path == self.repo
    }

    pub fn label(&self) -> &str {
        if self.branch.is_empty() { "Detached HEAD" } else { &self.branch }
    }

    pub fn id(&self) -> String {
        let local = crate::machines::untagged(&self.path).trim_start_matches('/');
        crate::machines::host_of(&self.path).map_or_else(
            || format!("worktree/{local}"),
            |host| format!("{host}:worktree/{local}"),
        )
    }
}

pub fn parse_worktrees(reply: &Value) -> Vec<WorktreeRow> {
    reply["workspaces"].as_array().into_iter().flatten().filter_map(|w| {
        Some(WorktreeRow {
            repo: w["repo_path"].as_str()?.into(),
            path: w["worktree_path"].as_str()?.into(),
            branch: w["branch"].as_str().unwrap_or_default().into(),
        })
    }).collect()
}

pub fn worktree_projects<'a>(
    worktrees: &[WorktreeRow],
    agents: &'a [AgentRow],
) -> Vec<(WorktreeRow, Vec<&'a AgentRow>)> {
    let mut trees: Vec<_> = worktrees.iter().cloned().map(|tree| (tree, Vec::new())).collect();
    for a in agents.iter().filter(|a| a.parent.is_empty()) {
        let path = if a.worktree.is_empty() { &a.repo } else { &a.worktree };
        if path.is_empty() {
            continue;
        }
        let pos = trees.iter().position(|(w, _)| &w.path == path);
        let index = pos.unwrap_or_else(|| {
            trees.push((WorktreeRow { repo: a.repo.clone(), path: path.clone(), branch: a.branch.clone() }, Vec::new()));
            trees.len() - 1
        });
        trees[index].1.push(a);
    }
    for (_, rows) in &mut trees {
        rows.sort_by_key(|a| a.is_terminal());
    }
    trees.sort_by(|(a, _), (b, _)| {
        (crate::machines::host_of(&a.repo), folder_name(&a.repo), &a.repo)
            .cmp(&(crate::machines::host_of(&b.repo), folder_name(&b.repo), &b.repo))
            .then_with(|| (!a.main(), a.label(), &a.path).cmp(&(!b.main(), b.label(), &b.path)))
    });
    trees
}

#[test]
fn worktree_tree_keeps_empty_main_first_and_groups_agents_and_terminals() {
    let worktrees = parse_worktrees(&serde_json::json!({"workspaces":[
        {"repo_path":"/zeta","worktree_path":"/zeta-a","branch":"alpha"},
        {"repo_path":"/zeta","worktree_path":"/zeta","branch":"main"},
        {"repo_path":"/alpha","worktree_path":"/alpha","branch":"main"}
    ]}));
    let agents = parse_agents(&serde_json::json!({"agents":[
        {"id":"shell","kind":"shell","status":"done","worktree":"/zeta-a"},
        {"id":"split","kind":"shell","status":"running","worktree":"/zeta-a","parent":"shell"},
        {"id":"agent","kind":"claude","status":"running","worktree":"/zeta-a"}
    ]}));
    let tree = worktree_projects(&worktrees, &agents);
    assert_eq!(tree.iter().map(|(w, _)| w.path.as_str()).collect::<Vec<_>>(), ["/alpha", "/zeta", "/zeta-a"]);
    assert!(tree[1].1.is_empty());
    assert_eq!(tree[2].1.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["agent", "shell"]);
}

pub struct Project<'a> {
    pub name: &'a str,
    pub repo: &'a str,
    pub agents: Vec<&'a AgentRow>,
}

/// Projects by repo path, in name order. Agents keep their daemon order.
pub fn projects(agents: &[AgentRow]) -> Vec<Project<'_>> {
    let mut out: Vec<Project> = Vec::new();
    for a in agents.iter().filter(|a| a.listed()) {
        match out.iter_mut().find(|p| p.repo == a.repo) {
            Some(p) => p.agents.push(a),
            None => out.push(Project {
                name: folder_name(&a.repo),
                repo: &a.repo,
                agents: vec![a],
            }),
        }
    }
    // This Mac first, then each remote machine, so keyboard order matches the sidebar.
    out.sort_by_key(|p| (crate::machines::host_of(p.repo), p.name, p.repo));
    out
}

/// The agent `step` rows away from `current` in sidebar order, clamped at both ends.
pub fn step(agents: &[AgentRow], current: Option<&str>, step: isize) -> Option<String> {
    let order: Vec<&str> = projects(agents)
        .iter()
        .flat_map(|p| p.agents.iter().map(|a| a.id.as_str()))
        .collect();
    let last = order.len().checked_sub(1)?;
    let at = current.and_then(|id| order.iter().position(|x| *x == id));
    let next = match at {
        Some(i) => i.saturating_add_signed(step).min(last),
        None if step < 0 => last,
        None => 0,
    };
    Some(order[next].to_string())
}

/// One delegated task from a `task_list` reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRow {
    pub id: String,
    pub coordinator: String,
    pub worker: String,
    /// "Title (Kind)" from the daemon, for agents this list does not show.
    pub coordinator_name: String,
    pub worker_name: String,
    /// active, waiting (a question is open), done or failed.
    pub status: String,
    /// The newest message, else the task text.
    pub last: String,
}

pub fn parse_tasks(reply: &Value) -> Vec<TaskRow> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    reply["tasks"].as_array().into_iter().flatten().map(|t| TaskRow {
        id: text(&t["task_id"]),
        coordinator: text(&t["coordinator"]),
        worker: text(&t["worker"]),
        coordinator_name: text(&t["coordinator_name"]),
        worker_name: text(&t["worker_name"]),
        status: text(&t["status"]),
        last: text(if t["last"].is_string() { &t["last"] } else { &t["text"] }),
    }).collect()
}

/// The tasks agent `id` takes part in, newest first: as coordinator, or as worker.
pub fn tasks_of<'a>(tasks: &'a [TaskRow], id: &'a str) -> impl Iterator<Item = &'a TaskRow> {
    tasks.iter().filter(move |t| t.coordinator == id || t.worker == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rows() -> Vec<AgentRow> {
        parse_agents(&json!({"agents":[
            {"id":"a","kind":"claude","status":"waiting","title":"Fix login","branch":"fix","repo":"/r/zeta/"},
            {"id":"b","kind":"claude","status":"idle","worktree":"/r/alpha","session_id":"s1"},
            {"id":"c","kind":"claude","status":"running","title":" ","branch":"feat","repo":"/r/zeta"},
            {"id":"d","kind":"claude"}
        ]}))
    }

    #[test]
    fn terminal_names_prefer_custom_then_live_then_default() {
        let mut terminal = parse_agent(&json!({
            "id": "term", "kind": "shell", "status": "running",
            "title": "Logs", "terminal_title": "npm run dev", "terminal_default": "Terminal 2"
        })).unwrap();
        assert_eq!(terminal.label(), "Logs");
        terminal.title.clear();
        assert_eq!(terminal.label(), "npm run dev");
        terminal.terminal_title.clear();
        assert_eq!(terminal.label(), "Terminal 2");
    }

    #[test]
    fn labels_fall_back_and_old_daemons_parse() {
        let r = rows();
        assert_eq!(r.len(), 3);
        assert_eq!(
            r.iter().map(AgentRow::label).collect::<Vec<_>>(),
            ["Fix login", "Claude", "feat"]
        );
        assert_eq!(r[1].repo, "/r/alpha");
        let trust = parse_agents(&json!({"agents":[{"id":"t","kind":"claude","status":"idle","queued":["fix it"]}]}));
        assert_eq!(trust[0].queued, ["fix it"]);
        assert!(r[0].queued.is_empty());
        // A new agent with no title or branch shows its kind, not its raw id.
        assert_eq!(trust[0].label(), "Claude");
        // The second line always names the kind, and the branch only when the first line does not.
        assert_eq!(r.iter().map(AgentRow::meta).collect::<Vec<_>>(), ["Claude · fix", "Claude", "Claude"]);
        let copilot = parse_agents(&json!({"agents":[{"id":"p","kind":"copilot","kind_label":"Copilot","status":"idle"}]}));
        assert_eq!(copilot[0].label(), "Copilot");
        let other = parse_agents(&json!({"agents":[
            {"id":"x","kind":"codex","status":"idle"},
            {"id":"y","kind":"agy","status":"waiting"},
            {"id":"z","kind":"cmd","status":"idle"}
        ]}));
        assert_eq!(
            other.iter().map(AgentRow::kind_label).collect::<Vec<_>>(),
            ["Codex", "Antigravity", "Command"]
        );
        let kinds = parse_kinds(&json!({"kinds":[
            {"id":"codex","label":"Codex","installed":true,"chat":true},
            {"id":"agy","label":"Antigravity","installed":true,"chat":true}
        ]}));
        assert_eq!(
            other.iter().map(|agent| agent.has_chat(&kinds)).collect::<Vec<_>>(),
            [true, true, false]
        );
        assert_eq!(r[0].kind_label(), "Claude");
    }

    #[test]
    fn only_an_agent_outside_its_repo_has_a_worktree() {
        let agents = parse_agents(&json!({"agents":[
            {"id":"r","kind":"cmd","status":"running","worktree":"/r/"},
            {"id":"w","kind":"cmd","status":"running","repo":"/r","worktree":"/r-wt"},
            {"id":"n","kind":"cmd","status":"running"}
        ]}));
        assert_eq!(
            agents
                .iter()
                .map(AgentRow::has_worktree)
                .collect::<Vec<_>>(),
            [false, true, false]
        );
    }

    #[test]
    fn terminal_rows_do_not_count_as_agents() {
        let agents = parse_agents(&json!({"agents":[
            {"id":"a","kind":"claude","status":"idle","ports":[5173]},
            {"id":"s","kind":"shell","status":"running","parent":"a","worktree":"/wt"},
            {"id":"t","kind":"shell","status":"running","worktree":"/wt"},
            {"id":"c","kind":"cmd","status":"waiting","worktree":"/wt"}
        ]}));
        assert_eq!(agents.iter().filter(|a| a.listed()).count(), 1);
        assert!(!agents[3].needs_input());
        assert_eq!(agents[0].ports, [5173]);
        assert_eq!(agents[1].parent, "a");
        assert_eq!(agents[1].worktree, "/wt");
        assert_eq!(projects(&agents)[0].agents.len(), 1);
        assert_eq!(step(&agents, Some("a"), 1).as_deref(), Some("a"));
    }

    #[test]
    fn groups_by_repo_and_steps_in_sidebar_order() {
        let r = rows();
        let p = projects(&r);
        assert_eq!(
            p.iter().map(|p| p.name).collect::<Vec<_>>(),
            ["alpha", "zeta"]
        );
        assert_eq!(p[1].agents.len(), 2);
        assert_eq!(step(&r, Some("b"), 1).as_deref(), Some("a"));
        assert_eq!(step(&r, Some("c"), 1).as_deref(), Some("c"));
        assert_eq!(step(&r, Some("b"), -1).as_deref(), Some("b"));
        assert_eq!(step(&r, None, -1).as_deref(), Some("c"));
        assert_eq!(step(&[], None, 1), None);
        assert_eq!(folder_name("/r/zeta/"), "zeta");
    }
}

#[cfg(test)]
mod kind_tests {
    use super::*;
    use serde_json::json;

    fn ids(kinds: &[&KindRow]) -> Vec<String> {
        kinds.iter().map(|k| k.id.clone()).collect()
    }

    #[test]
    fn picker_lists_installed_kinds_first() {
        let reply = json!({"kinds": [
            {"id": "claude", "label": "Claude", "installed": false, "chat": true},
            {"id": "pi", "label": "Pi", "installed": true, "chat": false},
            {"id": "amp", "label": "Amp", "installed": false, "chat": false},
            {"id": "codex", "label": "Codex", "installed": true, "chat": true},
            {"id": "broken", "label": "Broken"}
        ]});
        let kinds = parse_kinds(&reply);
        assert_eq!(kinds.len(), 4, "a row without `installed` is skipped");
        let (installed, more) = picker_order(&kinds);
        assert_eq!(ids(&installed), ["pi", "codex"]);
        assert_eq!(ids(&more), ["claude", "amp"]);
    }

    #[test]
    fn tasks_parse_and_filter_by_agent() {
        let reply = serde_json::json!({"tasks":[
            {"task_id":"t2","coordinator":"boss","worker":"w2","status":"done","text":"Two","last":"fixed"},
            {"task_id":"t1","coordinator":"boss","worker":"w1","status":"active","text":"One","last":null},
        ]});
        let tasks = parse_tasks(&reply);
        assert_eq!((tasks[0].last.as_str(), tasks[1].last.as_str()), ("fixed", "One"));
        assert_eq!(tasks_of(&tasks, "boss").count(), 2);
        assert_eq!(tasks_of(&tasks, "w1").map(|t| t.id.as_str()).collect::<Vec<_>>(), ["t1"]);
        assert_eq!(tasks_of(&tasks, "other").count(), 0);
    }
}
