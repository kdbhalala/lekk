//! Small popover menus, opened at the mouse: agent rows, projects, the header path.

use std::rc::Rc;

use gpui::{anchored, deferred, div, prelude::*, px, Context, MouseButton, Pixels, Point, Window};
use serde_json::json;

use super::management::Dialog;
use super::theme::{self, c};
use super::Lekk;

pub(super) enum MenuKind {
    Agent(String),
    Models,
    Tab(&'static str),
    /// A project, by repository path.
    Project(String),
    /// A worktree folder from the header.
    Path(String),
    Worktree(String),
}

pub(super) struct Menu {
    pub kind: MenuKind,
    pub at: Point<Pixels>,
}

type Action = Rc<dyn Fn(&mut Lekk, &mut Window, &mut Context<Lekk>)>;

/// One menu row: label, red when it destroys something, and what it does. An empty label is a divider.
struct Item(String, bool, Action);

fn item(label: &str, danger: bool, f: impl Fn(&mut Lekk, &mut Window, &mut Context<Lekk>) + 'static) -> Item {
    Item(label.to_owned(), danger, Rc::new(f))
}

impl Lekk {
    pub(super) fn open_menu(&mut self, kind: MenuKind, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.menu = Some(Menu { kind, at });
        cx.notify();
    }

    fn menu_items(&self, kind: &MenuKind) -> Vec<Item> {
        match kind {
            MenuKind::Tab(label) => {
                let label = *label;
                let pinned = self.tab_pinned(label);
                let color = self.preferences["tabs"][label]["color"].clone();
                let mut items = vec![item(if pinned { "Unpin tab" } else { "Pin tab" }, false, move |v, _, cx| {
                    v.save_tab_style(label, !pinned, color.clone(), cx);
                })];
                for (title, color) in [("Default colour", None), ("Blue", Some("Blue")),
                    ("Green", Some("Green")), ("Red", Some("Red"))] {
                    items.push(item(title, false, move |v, _, cx| {
                        v.save_tab_style(label, pinned, json!(color), cx);
                    }));
                }
                items
            }
            MenuKind::Models => self.model_choices().iter().map(|model| {
                let prompt = format!("/model {model}");
                item(model, false, move |v, _, cx| v.submit_prompt(prompt.clone(), cx))
            }).collect(),
            MenuKind::Agent(id) => {
                let Some(a) = self.agents.iter().find(|a| &a.id == id) else {
                    return Vec::new();
                };
                let mut items = Vec::new();
                let rid = id.clone();
                items.push(item("Rename…", false, move |v, w, cx| {
                    v.open_rename(&rid, w, cx);
                }));
                if matches!(a.status.as_str(), "running" | "idle" | "waiting") && !matches!(a.kind.as_str(), "cmd" | "shell") {
                    let id = id.clone();
                    items.push(item("Hibernate  ⌘⇧H", false, move |v, _, cx| {
                        v.call(json!({"cmd": "hibernate", "id": id}), cx, Self::report);
                    }));
                }
                if a.can_fork {
                    let id = id.clone();
                    items.push(item("Fork chat", false, move |v, w, cx| {
                        let (window, host) = (w.window_handle(), ui::machines::host_of(&id).map(str::to_owned));
                        v.call(json!({"cmd":"fork","id":id}), cx, move |v, reply, cx| match reply {
                            Ok(reply) => {
                                if let Some(id) = reply["id"].as_str() {
                                    let id = host.as_ref().map_or_else(|| id.to_owned(), |h| format!("{h}:{id}"));
                                    v.refresh_select(id, window, cx);
                                }
                            }
                            Err(e) => v.report(Err(e), cx),
                        });
                    }));
                }
                let id = id.clone();
                items.push(item(if a.is_terminal() { "Close terminal…" } else { "Close agent…" }, true, move |v, _, _| {
                    v.dialog = Some(Dialog::Close { id: id.clone(), error: String::new() });
                }));
                items
            }
            MenuKind::Project(repo) => {
                let mut items: Vec<Item> = self.quick_commands(repo).into_iter().map(|(name, command)| {
                    let repo = repo.clone();
                    item(&format!("Run {name}"), false, move |v, w, cx| v.run_quick(&repo, command.clone(), w, cx))
                }).collect();
                if !items.is_empty() {
                    items.push(item("", false, |_, _, _| {}));
                }
                let setup_repo = repo.clone();
                items.push(item("Worktree setup command…", false, move |v, w, cx| {
                    v.open_setup_dialog(setup_repo.clone(), w, cx);
                }));
                let issue_repo = repo.clone();
                items.push(item("New worktree from issue…", false, move |v, _, cx| v.open_issues(issue_repo.clone(), cx)));
                let cleanup_repo = repo.clone();
                let repo = repo.clone();
                items.push(item("Quick commands…", false, move |v, _, _| {
                    v.dialog = Some(Dialog::Quick { repo: repo.clone(), name: String::new(), command: String::new(),
                        on_command: false });
                }));
                items.push(item("Clean up merged worktrees…", false, move |v, _, cx| v.cleanup_preview(cleanup_repo.clone(), cx)));
                items
            }
            MenuKind::Path(path) | MenuKind::Worktree(path) => {
                // A remote path is copied as that machine knows it, and Finder cannot open it.
                let copy = ui::machines::untagged(path).to_owned();
                let mut items = vec![item("Copy path", false, move |_, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()))
                })];
                if ui::machines::host_of(path).is_none() {
                    let open = path.clone();
                    items.insert(0, item("Open in Finder", false, move |v, _, cx| {
                        if let Err(e) = std::process::Command::new("open").args(finder_args(std::path::Path::new(&open))).spawn() {
                            v.error = Some(format!("Could not open Finder: {e}"));
                        }
                        cx.notify();
                    }));
                }
                if matches!(kind, MenuKind::Worktree(_)) {
                    if let Some(tree) = self.worktrees.iter().find(|w| &w.path == path && !w.main()) {
                        if !self.agents.iter().any(|a| &a.worktree == path && matches!(a.status.as_str(), "running" | "idle" | "waiting")) {
                            let (path, branch) = (path.clone(), tree.label().to_owned());
                            for (label, archive) in [("Archive…", true), ("Remove worktree…", false)] {
                                let (path, branch) = (path.clone(), branch.clone());
                                items.push(item(label, true, move |v, _, _| {
                                    v.dialog = Some(Dialog::WorktreeRemove {
                                        path: path.clone(), branch: branch.clone(), archive, busy: false, error: String::new(),
                                    });
                                }));
                            }
                        }
                    }
                }
                items
            }
        }
    }

    pub(super) fn menu_panel(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let menu = self.menu.as_ref()?;
        let mut list = div()
            .id("menu")
            .w(px(208.))
            .p_1()
            .flex()
            .flex_col()
            .rounded_md()
            .border_1()
            .border_color(c(theme::BORDER))
            .bg(c(theme::PANEL))
            .shadow_lg()
            .when(matches!(menu.kind, MenuKind::Models), |d| d.max_h(px(204.)).overflow_y_scroll())
            .on_mouse_down_out(cx.listener(|v, _, _, cx| {
                v.menu = None;
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        for (i, Item(label, danger, action)) in self.menu_items(&menu.kind).into_iter().enumerate() {
            if label.is_empty() {
                list = list.child(div().h(px(1.)).my_1().bg(c(theme::BORDER)));
                continue;
            }
            list = list.child(
                theme::item_row()
                    .id(("menu-item", i))
                    .when(danger, |d| d.text_color(c(theme::RED)))
                    .child(label)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.menu = None;
                        action(v, w, cx);
                        w.focus(&v.focus, cx);
                        cx.notify();
                    })),
            );
        }
        Some(deferred(anchored().position(menu.at).snap_to_window_with_margin(px(8.)).child(list)).with_priority(1))
    }

    pub(super) fn tab_pinned(&self, label: &str) -> bool {
        self.preferences["tabs"][label]["pinned"] == true
    }

    pub(super) fn tab_color(&self, label: &str) -> Option<u32> {
        match self.preferences["tabs"][label]["color"].as_str()? {
            "Blue" => Some(theme::ACCENT),
            "Green" => Some(theme::GREEN),
            "Red" => Some(theme::RED),
            _ => None,
        }
    }

    fn save_tab_style(&mut self, label: &str, pinned: bool, color: serde_json::Value, cx: &mut Context<Self>) {
        let mut tabs = self.preferences["tabs"].clone();
        tabs[label] = json!({"pinned":pinned,"color":color});
        self.preferences["tabs"] = tabs.clone();
        self.save_preferences(json!({"tabs":tabs}), cx);
        cx.notify();
    }

    /// Saved (name, command) pairs for a repository.
    pub(super) fn quick_commands(&self, repo: &str) -> Vec<(String, String)> {
        self.preferences["quick_commands"][repo].as_array().into_iter().flatten()
            .filter_map(|c| Some((c["name"].as_str()?.to_owned(), c["command"].as_str()?.to_owned())))
            .collect()
    }

    /// Store the list for `repo`, keeping other repositories' lists.
    pub(super) fn save_quick(&mut self, repo: &str, list: Vec<(String, String)>, cx: &mut Context<Self>) {
        let mut all = self.preferences["quick_commands"].clone();
        if !all.is_object() {
            all = json!({});
        }
        all[repo] = list.into_iter().map(|(name, command)| json!({"name": name, "command": command})).collect();
        self.preferences["quick_commands"] = all.clone();
        self.save_preferences(json!({"quick_commands": all}), cx);
        cx.notify();
    }

    /// Run `command` in a new shell under the selected agent, or the project's first agent.
    pub(super) fn run_quick(&mut self, repo: &str, command: String, window: &Window, cx: &mut Context<Self>) {
        let target = self.selected_agent().filter(|a| a.repo == repo).map(|a| a.id.clone())
            .or_else(|| self.agents.iter().find(|a| a.repo == repo && a.parent.is_empty()).map(|a| a.id.clone()));
        let Some(id) = target else {
            self.error = Some("Start an agent in this project first".into());
            return cx.notify();
        };
        if self.selected.as_ref() != Some(&id) {
            self.select(id, cx);
        }
        self.dialog = None;
        self.spawn_shell(None, Some(command), window, cx);
    }

    /// Add the name and command typed in the open Quick commands dialog.
    pub(super) fn add_quick(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Quick { repo, name, command, on_command }) = &mut self.dialog else { return };
        let (n, c) = (name.trim().to_owned(), command.trim().to_owned());
        if n.is_empty() || c.is_empty() {
            *on_command = !n.is_empty();
            return cx.notify();
        }
        let repo = repo.clone();
        name.clear();
        command.clear();
        *on_command = false;
        let mut list = self.quick_commands(&repo);
        list.push((n, c));
        self.save_quick(&repo, list, cx);
    }

    pub(super) fn open_rename(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.agents.iter().find(|row| row.id == id) else { return };
        let text = if row.is_terminal() { row.title.clone() } else { row.label().to_owned() };
        self.dialog = Some(Dialog::Rename { id: id.to_owned(), text });
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Save the custom name from the open Rename dialog.
    pub(super) fn rename(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Rename { id, text }) = &self.dialog else { return };
        let req = json!({"cmd": "rename", "id": id, "title": text});
        self.dialog = None;
        self.call(req, cx, Self::report);
    }

    /// Stop and forget the agent in the open Close dialog.
    pub(super) fn close_agent(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Close { id, .. }) = &self.dialog else { return };
        let target = id.clone();
        self.call(json!({"cmd": "close", "id": id}), cx, move |v, r, cx| {
            match (r, &mut v.dialog) {
                (Ok(_), _) => v.dialog = None,
                (Err(e), Some(Dialog::Close { id, error })) if *id == target => *error = e,
                (Err(e), _) => v.error = Some(e),
            }
            cx.notify();
        });
    }
}

/// `open` arguments that show `path` in Finder. `open` would launch a bundle folder such as
/// `x.app`, so Finder reveals anything but a plain folder.
fn finder_args(path: &std::path::Path) -> Vec<&std::ffi::OsStr> {
    let plain = path.is_dir() && path.extension().is_none();
    let reveal: &[&str] = if plain { &["--"] } else { &["-R", "--"] };
    reveal.iter().map(|a| a.as_ref()).chain([path.as_os_str()]).collect()
}

#[test]
fn finder_never_launches_a_bundle() {
    let dir = std::env::temp_dir().join(format!("lekk-finder-{}", std::process::id()));
    let app = dir.join("Tool.app");
    std::fs::create_dir_all(&app).unwrap();
    assert_eq!(finder_args(&dir), [std::ffi::OsStr::new("--"), dir.as_os_str()]);
    assert_eq!(finder_args(&app), [std::ffi::OsStr::new("-R"), "--".as_ref(), app.as_os_str()]);
    std::fs::remove_dir_all(dir).unwrap();
}
