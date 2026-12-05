//! Start an agent in the selected worktree.

use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{div, prelude::*, px, ClickEvent, Context, Div, FontWeight, KeyDownEvent, Window};
use serde_json::json;
use ui::agents::{parse_kinds, picker_order, KindRow};
use ui::edit::{edit, Edit};

use super::management::{card, overlay};
use super::theme::{self, button, c, field, primary};
use super::Lekk;

pub(super) struct NewAgent {
    path: String,
    kind: String,
    kinds: Vec<KindRow>,
    more: bool,
    task: String,
    error: Option<String>,
    starting: bool,
}

pub(super) fn session_id(prefix: &str) -> String {
    format!("{prefix}-{}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos())
}

impl Lekk {
    pub(super) fn open_new_agent(&mut self, path: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = path.or_else(|| self.selected_worktree_path()) else {
            if self.worktrees.is_empty() {
                self.open_project_dialog(window, cx);
            }
            return;
        };
        self.new_agent_at(path, String::new(), cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Open the new-agent panel on worktree `path` with `task` typed in.
    pub(super) fn new_agent_at(&mut self, path: String, task: String, cx: &mut Context<Self>) {
        let machine = ui::machines::host_of(&path);
        self.new_agent = Some(NewAgent {
            path: path.clone(),
            kind: self.preferences["default_kind"].as_str().unwrap_or("claude").into(),
            kinds: Vec::new(),
            more: false,
            task,
            error: None,
            starting: false,
        });
        self.call(json!({"cmd":"kinds","machine":machine}), cx, move |v, reply, cx| {
            if let Some(p) = v.new_agent.as_mut().filter(|p| p.path == path) {
                match reply {
                    Ok(reply) => {
                        p.kinds = parse_kinds(&reply);
                        if !p.kinds.iter().any(|k| k.id == p.kind && k.installed) {
                            p.kind = p.kinds.iter().find(|k| k.installed).map_or(String::new(), |k| k.id.clone());
                        }
                    }
                    Err(e) => p.error = Some(e),
                }
            }
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn new_agent_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &mut self.new_agent else { return };
        let k = &ev.keystroke;
        if k.key == "escape" && !p.starting {
            self.new_agent = None;
            self.set_tab(self.tab, window, cx);
        } else {
            match edit(&mut p.task, &k.key, k.key_char.as_deref(), k.modifiers.shift,
                k.modifiers.platform || k.modifiers.control, true) {
                Edit::Submit => self.start_agent(window, cx),
                Edit::Changed => cx.notify(),
                Edit::Ignored => return,
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn start_agent(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(p) = self.new_agent.as_mut().filter(|p| !p.starting) else { return };
        if !p.kinds.iter().any(|k| k.id == p.kind && k.installed) {
            p.error = Some("Choose an installed agent.".into());
            return cx.notify();
        }
        p.starting = true;
        p.error = None;
        let host = ui::machines::host_of(&p.path);
        let id = host.map_or_else(|| session_id("ui"), |h| format!("{h}:{}", session_id("ui")));
        let req = json!({"cmd":"spawn","id":id,"kind":p.kind,"worktree":p.path,
            "task":p.task,"rows":self.rows,"cols":self.cols});
        let task = p.task.trim().to_owned();
        let window = window.window_handle();
        self.call(req, cx, move |v, reply, cx| {
            match reply {
                Ok(_) => {
                    if !task.is_empty() {
                        v.call(json!({"cmd":"prompt","id":id,"text":task}), cx, Self::report);
                    }
                    v.new_agent = None;
                    v.refresh_select(id, window, cx);
                }
                Err(e) => {
                    if let Some(p) = &mut v.new_agent {
                        p.starting = false;
                        p.error = Some(e);
                    }
                }
            }
            cx.notify();
        });
        cx.notify();
    }

    /// One button per installed kind, then More…. The chosen kind is highlighted.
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

    pub(super) fn new_agent_panel(&self, _window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let p = self.new_agent.as_ref()?;
        let controls = div().flex().justify_end().gap_2()
            .child(button("Cancel").id("cancel-new").on_click(cx.listener(|v, _, _, cx| {
                if v.new_agent.as_ref().is_some_and(|p| !p.starting) {
                    v.new_agent = None;
                    cx.notify();
                }
            })))
            .child(primary(if p.starting { "Starting…" } else { "Start agent" }).id("start-new")
                .on_click(cx.listener(|v, _, w, cx| v.start_agent(w, cx))));
        let location = self.worktrees.iter().find(|w| w.path == p.path).map_or_else(
            || ui::agents::folder_name(&p.path).to_owned(),
            |w| format!("{} · {}", ui::agents::folder_name(&w.repo), w.label()),
        );
        Some(overlay(card()
            .child(theme::title("New agent"))
            .child(theme::hint(location))
            .child(self.kind_picker(cx))
            .child(field(&p.task, "First task (optional)", true).min_h(px(96.)))
            .child(theme::hint("Enter starts. Shift+Enter adds a line."))
            .when_some(p.error.clone(), |d, e| d.child(div().text_color(c(theme::RED)).child(e)))
            .child(controls)))
    }
}
