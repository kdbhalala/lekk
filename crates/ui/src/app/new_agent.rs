//! New agent panel: kind, repo, optional branch and the first task. Start spawns, then sends the task.

use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    div, prelude::*, px, ClickEvent, Context, Div, FontWeight, KeyDownEvent, MouseButton,
    MouseDownEvent, Window,
};
use serde_json::json;
use ui::agents::{parse_kinds, picker_order, KindRow};
use ui::edit::{edit, Edit};
use ui::proto::branch_name;

use super::theme::{self, button, c, field, primary};
use super::{Lekk, Tab};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Field {
    Repo,
    Branch,
    Custom,
    Task,
}

pub(super) struct NewAgent {
    /// The machine the agent runs on. `None` is this Mac.
    machine: Option<String>,
    /// Wire name of the agent kind: a daemon kind id, or "custom".
    kind: String,
    /// Kinds from the daemon's `kinds` reply. Empty until it arrives.
    kinds: Vec<KindRow>,
    /// The "More…" list of kinds that are not installed is open.
    more: bool,
    repo: String,
    branch: String,
    task: String,
    /// Program and arguments for a custom command, split on spaces.
    custom: String,
    field: Field,
    error: Option<String>,
    starting: bool,
    recent: Vec<String>,
}

/// "~/x" becomes "$HOME/x". Other paths stay as typed.
fn expand_home(path: &str) -> String {
    match (path.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) => format!("{home}/{rest}"),
        _ => path.to_string(),
    }
}

pub(super) fn git_repo(path: &str) -> bool {
    !path.is_empty()
        && std::process::Command::new("git")
            .args(["-C", path, "rev-parse", "--is-inside-work-tree"])
            .output()
            .is_ok_and(|out| out.status.success() && out.stdout == b"true\n")
}

// The daemon has no creation timestamps. Use worktree creation time for ordering.
fn recent(mut entries: Vec<(SystemTime, String)>) -> Vec<String> {
    entries.sort_unstable_by(|a, b| b.cmp(a));
    let mut result = Vec::new();
    for (_, path) in entries {
        if !path.is_empty() && !result.contains(&path) {
            result.push(path);
        }
        if result.len() == 5 {
            break;
        }
    }
    result
}

#[test]
fn recent_keeps_newest_distinct_five() {
    let entries = ["a", "b", "c", "d", "e", "f", "b"]
        .into_iter()
        .enumerate()
        .map(|(i, s)| {
            (
                UNIX_EPOCH + std::time::Duration::from_secs(i as u64),
                s.into(),
            )
        })
        .collect();
    assert_eq!(recent(entries), ["b", "f", "e", "d", "c"]);
}

impl NewAgent {
    /// Fields in Tab order. The command field shows only for a custom command.
    fn order(&self) -> Vec<Field> {
        let mut order = vec![Field::Repo, Field::Branch];
        if self.kind == "custom" {
            order.push(Field::Custom);
        }
        order.push(Field::Task);
        order
    }
}

impl Lekk {
    /// Open the panel. `repo` comes from a project's "+"; otherwise the selected agent's repo.
    pub(super) fn open_new_agent(
        &mut self,
        repo: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let repo = repo
            .or_else(|| self.selected_agent().map(|a| a.repo.clone()))
            .or_else(|| self.preferences["default_repo"].as_str().filter(|p| !p.is_empty()).map(str::to_owned))
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|d| d.display().to_string())
            })
            .unwrap_or_default();
        let machine = ui::machines::host_of(&repo).filter(|h| self.machines.iter().any(|m| m.host == *h)).map(str::to_owned);
        let repo = ui::machines::untagged(&repo).to_owned();
        self.new_agent = Some(NewAgent {
            machine,
            kind: self.preferences["default_kind"].as_str().unwrap_or("claude").into(),
            kinds: Vec::new(),
            more: false,
            repo,
            branch: String::new(),
            task: String::new(),
            custom: String::new(),
            field: Field::Task,
            error: None,
            starting: false,
            recent: Vec::new(),
        });
        self.load_machine_lists(cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Ask the panel's machine for its installed kinds and recent repositories.
    fn load_machine_lists(&mut self, cx: &mut Context<Self>) {
        let Some(machine) = self.new_agent.as_ref().map(|p| p.machine.clone()) else { return };
        self.call(json!({"cmd":"kinds","machine":machine}), cx, |v, reply, cx| {
            if let (Some(panel), Ok(reply)) = (&mut v.new_agent, reply) {
                panel.kinds = parse_kinds(&reply);
            }
            cx.notify();
        });
        self.call(json!({"cmd":"workspace_list","machine":machine}), cx, |v, reply, cx| {
            let Some(panel) = &mut v.new_agent else {
                return;
            };
            let machine = panel.machine.as_deref();
            let mut entries = Vec::new();
            let mut add = |repo: &str, worktree: &str| {
                let created = std::fs::metadata(worktree)
                    .and_then(|m| m.created())
                    .unwrap_or(UNIX_EPOCH);
                entries.push((created, repo.to_owned()));
            };
            for agent in v.agents.iter().filter(|a| ui::machines::host_of(&a.repo) == machine) {
                let repo = ui::machines::untagged(&agent.repo);
                add(repo, repo);
            }
            if let Ok(reply) = reply {
                for w in reply["workspaces"].as_array().into_iter().flatten() {
                    if let (Some(repo), Some(tree)) =
                        (w["repo_path"].as_str(), w["worktree_path"].as_str())
                    {
                        add(repo, tree);
                    }
                }
            }
            panel.recent = recent(entries);
            cx.notify();
        });
    }

    /// Switch the panel to another machine: its kinds and repositories differ.
    fn set_machine(&mut self, machine: Option<String>, cx: &mut Context<Self>) {
        let Some(p) = self.new_agent.as_mut().filter(|p| p.machine != machine) else { return };
        p.machine = machine;
        p.kinds.clear();
        p.recent.clear();
        p.repo.clear();
        p.error = None;
        self.load_machine_lists(cx);
        cx.notify();
    }

    pub(super) fn new_agent_key(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = self.new_agent.as_mut() else {
            return;
        };
        let k = &ev.keystroke;
        let order = p.order();
        let last = order.len() - 1;
        let at = order.iter().position(|f| *f == p.field).unwrap_or(last);
        match k.key.as_str() {
            "escape" => {
                self.new_agent = None;
                if self.tab == Tab::Chat {
                    window.focus(&self.prompt_focus, cx);
                }
            }
            "tab" if k.modifiers.shift => p.field = order[(at + last) % order.len()],
            "tab" => p.field = order[(at + 1) % order.len()],
            _ => {
                let multiline = p.field == Field::Task;
                let text = match p.field {
                    Field::Repo => &mut p.repo,
                    Field::Branch => &mut p.branch,
                    Field::Custom => &mut p.custom,
                    Field::Task => &mut p.task,
                };
                let command = k.modifiers.platform || k.modifiers.control;
                match edit(
                    text,
                    &k.key,
                    k.key_char.as_deref(),
                    k.modifiers.shift,
                    command,
                    multiline,
                ) {
                    Edit::Submit if multiline => return self.start_agent(cx),
                    Edit::Submit => p.field = order[at + 1],
                    Edit::Changed => {}
                    Edit::Ignored => return,
                }
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn start_agent(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.new_agent.as_mut() else {
            return;
        };
        if p.starting {
            return;
        }
        // A remote path is checked by that machine's daemon when it starts the agent.
        let remote = p.machine.as_ref().map(|m| format!("{m}:"));
        let repo = match &remote {
            Some(prefix) => format!("{prefix}{}", p.repo.trim()),
            None => expand_home(p.repo.trim()),
        };
        if remote.is_none() && !git_repo(&repo) {
            p.error = Some("Choose a folder inside a Git repository.".into());
            return cx.notify();
        }
        let argv: Vec<String> = if p.kind == "custom" {
            p.custom.split_whitespace().map(str::to_owned).collect()
        } else {
            Vec::new()
        };
        if p.kind == "custom" && argv.is_empty() {
            p.error = Some("Type a command.".into());
            return cx.notify();
        }
        let id = format!(
            "{}ui-{}",
            remote.as_deref().unwrap_or(""),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        );
        let (rows, cols) = (self.rows, self.cols);
        let req = match branch_name(&p.branch) {
            Ok(None) => {
                json!({"cmd": "spawn", "id": id, "kind": p.kind, "worktree": repo, "argv": argv, "task": p.task, "rows": rows, "cols": cols})
            }
            Ok(Some(branch)) => {
                json!({"cmd": "spawn_worktree", "id": id, "kind": p.kind, "repo": repo, "branch": branch, "argv": argv, "task": p.task, "rows": rows, "cols": cols})
            }
            Err(e) => {
                p.error = Some(e);
                return cx.notify();
            }
        };
        p.starting = true;
        p.error = None;
        let task = p.task.trim().to_string();
        self.call(req, cx, move |v, reply, cx| {
            match reply {
                Ok(_) => {
                    // The daemon holds the task until the agent is ready to read it.
                    if !task.is_empty() {
                        v.call(json!({"cmd": "prompt", "id": id, "text": task}), cx, Self::report);
                    }
                    v.new_agent = None;
                    v.select(id, cx);
                }
                Err(e) => {
                    if let Some(p) = v.new_agent.as_mut() {
                        p.starting = false;
                        p.error = Some(e);
                    }
                }
            }
            v.refresh(cx);
            cx.notify();
        });
        cx.notify();
    }

    /// One button per installed kind, then Custom command and More…. The chosen kind is highlighted.
    fn kind_picker(&self, cx: &mut Context<Self>) -> Div {
        let Some(p) = &self.new_agent else {
            return div();
        };
        let (installed, more) = picker_order(&p.kinds);
        let mut row = div().flex().flex_wrap().gap_2();
        for k in installed {
            let b = if k.id == p.kind {
                primary(&k.label)
            } else {
                button(&k.label)
            };
            let id = k.id.clone();
            row = row.child(b.id(k.id.clone()).on_click(cx.listener(
                move |v, _: &ClickEvent, _, cx| {
                    if let Some(p) = v.new_agent.as_mut() {
                        p.kind.clone_from(&id);
                    }
                    cx.notify();
                },
            )));
        }
        let custom = if p.kind == "custom" {
            primary("Custom command")
        } else {
            button("Custom command")
        };
        row = row.child(
            custom
                .id("custom")
                .on_click(cx.listener(|v, _: &ClickEvent, _, cx| {
                    if let Some(p) = v.new_agent.as_mut() {
                        p.kind = "custom".into();
                    }
                    cx.notify();
                })),
        );
        let more_label = if p.more { "Less…" } else { "More…" };
        row = row.child(button(more_label).id("more-kinds").on_click(cx.listener(
            |v, _: &ClickEvent, _, cx| {
                if let Some(p) = v.new_agent.as_mut() {
                    p.more = !p.more;
                }
                cx.notify();
            },
        )));
        let mut col = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child("Agent"),
            )
            .child(row);
        if p.more {
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_color(c(theme::MUTED))
                    .children(
                        more.into_iter()
                            .map(|k| div().child(format!("{} · not installed", k.label))),
                    ),
            );
        }
        col
    }

    /// "This Mac" and each saved machine. Shown once a machine is added.
    fn machine_picker(&self, cx: &mut Context<Self>) -> Div {
        let Some(p) = &self.new_agent else {
            return div();
        };
        let choices = std::iter::once(None).chain(self.machines.iter().map(|m| Some(m.host.clone())));
        let mut row = div().flex().flex_wrap().gap_2();
        for (i, machine) in choices.enumerate() {
            let label = machine.clone().unwrap_or_else(|| "This Mac".into());
            let b = if p.machine == machine { primary(&label) } else { button(&label) };
            row = row.child(b.id(("machine", i)).on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                v.set_machine(machine.clone(), cx)
            })));
        }
        div().flex().flex_col().gap_1().child(div().font_weight(FontWeight::MEDIUM).child("Machine")).child(row)
    }

    fn panel_field(&self, which: Field, label: &str, hint: &str, cx: &mut Context<Self>) -> Div {
        let Some(p) = &self.new_agent else {
            return div();
        };
        let (text, placeholder) = match which {
            Field::Repo => (&p.repo, "/path/to/repo"),
            Field::Branch => (&p.branch, "Leave empty to work in the repo itself"),
            Field::Custom => (&p.custom, "For example: pi --help"),
            Field::Task => (&p.task, "What should the agent do?"),
        };
        let mut input = field(text, placeholder, p.field == which)
            .id(label.to_string())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, _: &MouseDownEvent, window, cx| {
                    if let Some(p) = v.new_agent.as_mut() {
                        p.field = which;
                    }
                    window.focus(&v.focus, cx);
                    cx.stop_propagation();
                    cx.notify();
                }),
            );
        if which == Field::Task {
            input = input.min_h(px(96.));
        } else {
            input = input.truncate();
        }
        if which != Field::Task {
            input = input.font_family(theme::MONO);
        }
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(label.to_string()),
            )
            .child(input)
            .when(!hint.is_empty(), |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(c(theme::MUTED))
                        .child(hint.to_string()),
                )
            })
    }

    pub(super) fn new_agent_panel(
        &self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let p = self.new_agent.as_ref()?;
        let shown = ui::machines::untagged(&p.repo);
        let mut others = p.recent.iter().filter(|r| r.as_str() != shown && **r != p.repo).peekable();
        let card = div()
            .id("new-agent-panel")
            .w(px(520.))
            // A short window scrolls the fields and keeps the buttons in view.
            .max_h(gpui::relative(0.9))
            .flex()
            .flex_col()
            .gap_4()
            .p_4()
            .rounded_md()
            .bg(c(theme::PANEL))
            .border_1()
            .border_color(c(theme::BORDER))
            .shadow_lg()
            // Clicks inside the card must not reach the backdrop, which cancels.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_size(px(theme::TITLE_SIZE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(p.machine.as_ref().map_or("New agent".into(), |m| format!("New agent on {m}"))),
            )
            .child(
                div()
                    .id("new-agent-body")
                    .flex()
                    .flex_col()
                    .gap_4()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(!self.machines.is_empty(), |d| d.child(self.machine_picker(cx)))
                    .child(self.kind_picker(cx))
                    .when(p.kind == "custom", |d| {
                        d.child(self.panel_field(
                            Field::Custom,
                            "Command",
                            "Runs in the repo. Arguments split on spaces. No shell.",
                            cx,
                        ))
                    })
                    .child(self.panel_field(Field::Repo, "Repo", "", cx))
                    .when_some(p.error.clone(), |d, e| {
                        d.child(div().text_color(c(theme::RED)).child(e))
                    })
                    .when(p.machine.is_none(), |d| d.child(button("Choose…").id("choose-repo").self_start().on_click(cx.listener(
                        |_, _: &ClickEvent, _, cx| {
                            let paths = cx.prompt_for_paths(gpui::PathPromptOptions {
                                files: false,
                                directories: true,
                                multiple: false,
                                prompt: None,
                            });
                            cx.spawn(async move |view, cx| {
                                if let Ok(Ok(Some(paths))) = paths.await {
                                    if let Some(path) = paths.first() {
                                        let path = path.display().to_string();
                                        let _ = view.update(cx, |v, cx| {
                                            if let Some(p) = &mut v.new_agent {
                                                if git_repo(&path) {
                                                    p.repo = path;
                                                    p.error = None;
                                                } else {
                                                    p.error = Some(
                                                        "Choose a folder inside a Git repository."
                                                            .into(),
                                                    );
                                                }
                                                cx.notify();
                                            }
                                        });
                                    }
                                }
                            })
                            .detach();
                        },
                    ))))
                    // The repo already in the field is not a choice; listing it again pushes First task out of view.
                    .when(others.peek().is_some(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .child(theme::hint("Recent"))
                                .children(others.map(|path| {
                                    let path = path.clone();
                                    theme::item_row().id(path.clone()).font_family(theme::MONO).text_xs()
                                        .child(path.clone()).on_click(cx.listener(
                                        move |v, _: &ClickEvent, _, cx| {
                                            if let Some(p) = &mut v.new_agent {
                                                p.repo.clone_from(&path);
                                                p.error = None;
                                            }
                                            cx.notify();
                                        },
                                    ))
                                })),
                        )
                    })
                    .child(self.panel_field(
                        Field::Branch,
                        "Branch",
                        "A branch name makes a new git worktree for this agent.",
                        cx,
                    ))
                    .child(self.panel_field(
                        Field::Task,
                        "First task",
                        "Enter starts. Shift+Enter adds a line.",
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(button("Cancel  esc").id("cancel-new").on_click(cx.listener(
                        |v, _: &ClickEvent, _, cx| {
                            v.new_agent = None;
                            cx.notify();
                        },
                    )))
                    .child(
                        primary(if p.starting {
                            "Starting…"
                        } else {
                            "Start agent"
                        })
                        .id("start-new")
                        .on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.start_agent(cx))),
                    ),
            );
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::rgba(0x0000_0099))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|v, _: &MouseDownEvent, _, cx| {
                        v.new_agent = None;
                        cx.notify();
                    }),
                )
                .child(card),
        )
    }
}

#[test]
fn expands_home_only_at_the_start() {
    let home = std::env::var("HOME").unwrap();
    assert_eq!(expand_home("~/src/x"), format!("{home}/src/x"));
    assert_eq!(expand_home("/a/~/b"), "/a/~/b");
}
