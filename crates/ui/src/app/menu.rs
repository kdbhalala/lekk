//! Small popover menus, opened at the mouse: agent rows, projects, the header path.

use std::rc::Rc;

use gpui::{anchored, deferred, div, prelude::*, px, Context, MouseButton, Pixels, Point, Window};
use serde_json::json;

use super::management::Dialog;
use super::theme::{self, c};
use super::Lekk;

pub(super) enum MenuKind {
    Agent(String),
    Project,
    /// A worktree folder from the header.
    Path(String),
}

pub(super) struct Menu {
    pub kind: MenuKind,
    pub at: Point<Pixels>,
}

type Action = Rc<dyn Fn(&mut Lekk, &mut Window, &mut Context<Lekk>)>;

/// One menu row: label, red when it destroys something, and what it does.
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
            MenuKind::Agent(id) => {
                let Some(a) = self.agents.iter().find(|a| &a.id == id) else {
                    return Vec::new();
                };
                let mut items = Vec::new();
                let (rid, title) = (id.clone(), a.label().to_owned());
                items.push(item("Rename…", false, move |v, _, _| {
                    v.dialog = Some(Dialog::Rename { id: rid.clone(), text: title.clone() });
                }));
                let cmd = match a.status.as_str() {
                    "hibernated" => Some(("Resume", "resume")),
                    "running" | "idle" | "waiting" => Some(("Hibernate", "hibernate")),
                    _ => None,
                };
                if let Some((label, cmd)) = cmd {
                    let id = id.clone();
                    items.push(item(label, false, move |v, _, cx| {
                        v.call(json!({"cmd": cmd, "id": id}), cx, Self::report);
                    }));
                }
                if a.has_worktree() {
                    let (id, branch) = (id.clone(), a.branch.clone());
                    items.push(item("Remove worktree…", true, move |v, _, _| {
                        v.dialog = Some(Dialog::Remove {
                            id: id.clone(),
                            branch: branch.clone(),
                            delete: false,
                            dirty: false,
                            error: String::new(),
                            busy: false,
                        });
                    }));
                }
                let id = id.clone();
                items.push(item("Close agent…", true, move |v, _, _| {
                    v.dialog = Some(Dialog::Close { id: id.clone(), error: String::new() });
                }));
                items
            }
            MenuKind::Project => vec![item("Clean up merged worktrees…", false, |v, _, cx| {
                v.cleanup_preview(cx)
            })],
            MenuKind::Path(path) => {
                let (open, copy) = (path.clone(), path.clone());
                vec![
                    item("Open in Finder", false, move |v, _, cx| {
                        if let Err(e) = std::process::Command::new("open").arg(&open).spawn() {
                            v.error = Some(format!("Could not open Finder: {e}"));
                        }
                        cx.notify();
                    }),
                    item("Copy path", false, move |_, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()))
                    }),
                ]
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
            .on_mouse_down_out(cx.listener(|v, _, _, cx| {
                v.menu = None;
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        for (i, Item(label, danger, action)) in self.menu_items(&menu.kind).into_iter().enumerate() {
            list = list.child(
                div()
                    .id(("menu-item", i))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .when(danger, |d| d.text_color(c(theme::RED)))
                    .hover(|s| s.bg(c(theme::HOVER)))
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

    /// Rename the agent in the open Rename dialog.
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
