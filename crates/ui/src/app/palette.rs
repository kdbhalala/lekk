use gpui::{prelude::*, Context, Div, KeyDownEvent, Window};
use serde_json::json;
use ui::edit::{edit, Edit};
use ui::layout::Axis;

use super::{management::{card, overlay}, theme::{button, c, field, ACCENT_DIM}, Lekk, Tab, TABS};

#[derive(Clone)]
enum Action {
    Agent(String),
    Worktree(String),
    NewAgent,
    Split(Axis),
    Zoom,
    Hibernate,
    Search,
    Settings,
    Tab(Tab),
}

#[derive(Default)]
pub(super) struct Palette {
    query: String,
    selected: usize,
    worktrees: Vec<String>,
}

fn matches(label: &str, query: &str) -> bool {
    let mut label = label.chars().flat_map(char::to_lowercase);
    query.chars().filter(|ch| !ch.is_whitespace()).flat_map(char::to_lowercase)
        .all(|wanted| label.any(|ch| ch == wanted))
}

#[test]
fn filter_matches_case_insensitive_subsequences() {
    assert!(matches("Split right", "sR"));
    assert!(matches("Édit Files", "é f"));
    assert!(!matches("Split right", "rs"));
    assert!(matches("Anything", ""));
}

impl Lekk {
    pub(super) fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = Some(Palette::default());
        self.search = None;
        self.dialog = None;
        self.new_agent = None;
        self.settings_open = false;
        if let Some(browser) = &self.browser {
            let _ = browser.focus_parent();
        }
        window.focus(&self.focus, cx);
        self.call(json!({"cmd":"workspace_list"}), cx, |v, reply, cx| {
            if let (Some(palette), Ok(reply)) = (&mut v.palette, reply) {
                palette.worktrees = reply["workspaces"].as_array().into_iter().flatten()
                    .filter_map(|row| row["worktree_path"].as_str().map(str::to_owned)).collect();
                cx.notify();
            }
        });
        cx.notify();
    }

    fn palette_entries(&self, state: &Palette) -> Vec<(String, Action)> {
        let mut rows = Vec::new();
        let mut add = |label: String, action| {
            if matches(&label, &state.query) {
                rows.push((label, action));
            }
        };
        for (label, action) in [
            ("New agent", Action::NewAgent),
            ("Search chats", Action::Search),
            ("Settings", Action::Settings),
        ] {
            add(label.into(), action);
        }
        if self.selected.is_some() {
            for (label, action) in [
                ("Split right", Action::Split(Axis::Row)),
                ("Split down", Action::Split(Axis::Col)),
                ("Zoom pane", Action::Zoom),
                ("Hibernate agent", Action::Hibernate),
            ] {
                add(label.into(), action);
            }
            for (label, tab) in TABS {
                add(label.into(), Action::Tab(tab));
            }
        }
        for agent in self.agents.iter().filter(|a| a.parent.is_empty()) {
            add(format!("Agent · {}", agent.label()), Action::Agent(agent.id.clone()));
        }
        let mut paths: Vec<_> = state.worktrees.iter().map(String::as_str)
            .chain(self.agents.iter().flat_map(|a| [a.repo.as_str(), a.worktree.as_str()]))
            .filter(|path| !path.is_empty()).collect();
        paths.sort_unstable();
        paths.dedup();
        for path in paths {
            add(format!("Worktree · {path}"), Action::Worktree(path.into()));
        }
        rows
    }

    fn palette_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = None;
        match action {
            Action::Agent(id) => {
                self.select(id, cx);
                self.set_tab(self.tab, window, cx);
            }
            Action::Worktree(path) => {
                if let Some(id) = self.agents.iter().find(|a| a.parent.is_empty() && (a.worktree == path || a.repo == path)).map(|a| a.id.clone()) {
                    self.select(id, cx);
                    self.set_tab(self.tab, window, cx);
                } else {
                    self.open_new_agent(Some(path), window, cx);
                }
            }
            Action::NewAgent => self.open_new_agent(None, window, cx),
            Action::Split(axis) => {
                self.set_tab(Tab::Terminal, window, cx);
                self.spawn_shell(Some(axis), cx);
            }
            Action::Zoom => {
                self.set_tab(Tab::Terminal, window, cx);
                self.zoom_pane(window, cx);
            }
            Action::Hibernate => self.lifecycle("hibernate", cx),
            Action::Search => self.open_search(window, cx),
            Action::Settings => self.open_settings(window, cx),
            Action::Tab(tab) => self.set_tab(tab, window, cx),
        }
        cx.notify();
    }

    pub(super) fn palette_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = &self.palette else { return };
        let key = &ev.keystroke;
        match key.key.as_str() {
            "escape" => self.palette = None,
            "enter" => {
                if let Some((_, action)) = self.palette_entries(state).into_iter().nth(state.selected) {
                    self.palette_action(action, window, cx);
                }
            }
            "up" | "down" => {
                let last = self.palette_entries(state).len().saturating_sub(1);
                let state = self.palette.as_mut().unwrap();
                state.selected = if key.key == "up" {
                    state.selected.saturating_sub(1)
                } else {
                    (state.selected + 1).min(last)
                };
            }
            _ => {
                let state = self.palette.as_mut().unwrap();
                if edit(&mut state.query, &key.key, key.key_char.as_deref(), key.modifiers.shift,
                        key.modifiers.platform || key.modifiers.control, false) == Edit::Changed
                {
                    state.selected = 0;
                }
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn palette_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        let state = self.palette.as_ref()?;
        let entries = self.palette_entries(state);
        let first = state.selected.saturating_sub(8);
        let mut panel = card().child(field(&state.query, "Find an agent, project or action", true));
        if entries.is_empty() {
            panel = panel.child("No matches");
        }
        for (index, (label, action)) in entries.into_iter().enumerate().skip(first).take(9) {
            panel = panel.child(button(&label).id(("palette-result", index))
                .when(index == state.selected, |d| d.bg(c(ACCENT_DIM)))
                .on_click(cx.listener(move |v, _, w, cx| v.palette_action(action.clone(), w, cx))));
        }
        Some(overlay(panel))
    }

    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = true;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn settings_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        self.settings_open.then(|| overlay(card().child("Settings")
            .child(button("Close").id("close-settings").on_click(cx.listener(|v, _, _, cx| {
                v.settings_open = false;
                cx.notify();
            })))))
    }
}
