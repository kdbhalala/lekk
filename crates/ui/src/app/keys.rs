//! Keyboard: app shortcuts, menu keys, and keys for the focused field or terminal.

use super::*;
use gpui::{Keystroke, OperatingSystem};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope { App, Pane, Text }

pub(super) const SHORTCUTS: &[(Scope, &str, &str, &str)] = &[
    (Scope::App, "agent.new", "New agent", "cmd-n"),
    (Scope::App, "terminal.new", "New terminal", "cmd-t"),
    (Scope::App, "palette.open", "Command palette", "cmd-k"),
    (Scope::App, "search.open", "Search agents", "cmd-shift-f"),
    (Scope::App, "settings.open", "Settings", "cmd-,"),
    (Scope::App, "shortcuts.open", "Keyboard shortcuts", "cmd-/"),
    (Scope::App, "app.quit", "Quit Lekk", "cmd-q"),
    (Scope::App, "agent.previous", "Previous agent", "cmd-up"),
    (Scope::App, "agent.next", "Next agent", "cmd-down"),
    (Scope::App, "agent.hibernate", "Hibernate agent", "cmd-shift-h"),
    (Scope::App, "file.save", "Save file", "cmd-s"),
    (Scope::App, "tab.chat", "Chat tab", "cmd-1"),
    (Scope::App, "tab.terminal", "Terminal tab", "cmd-2"),
    (Scope::App, "tab.diff", "Diff tab", "cmd-3"),
    (Scope::App, "tab.browser", "Browser tab", "cmd-4"),
    (Scope::App, "tab.files", "Files tab", "cmd-5"),
    (Scope::Pane, "pane.split_right", "Split right", "cmd-d"),
    (Scope::Pane, "pane.split_down", "Split down", "cmd-shift-d"),
    (Scope::Pane, "pane.close", "Close pane", "cmd-w"),
    (Scope::Pane, "pane.previous", "Previous pane", "cmd-["),
    (Scope::Pane, "pane.next", "Next pane", "cmd-]"),
    (Scope::Pane, "pane.focus_left", "Focus pane left", "cmd-alt-left"),
    (Scope::Pane, "pane.focus_right", "Focus pane right", "cmd-alt-right"),
    (Scope::Pane, "pane.focus_up", "Focus pane up", "cmd-alt-up"),
    (Scope::Pane, "pane.focus_down", "Focus pane down", "cmd-alt-down"),
    (Scope::Pane, "pane.resize_left", "Resize pane left", "cmd-ctrl-left"),
    (Scope::Pane, "pane.resize_right", "Resize pane right", "cmd-ctrl-right"),
    (Scope::Pane, "pane.resize_up", "Resize pane up", "cmd-ctrl-up"),
    (Scope::Pane, "pane.resize_down", "Resize pane down", "cmd-ctrl-down"),
    (Scope::Pane, "pane.zoom", "Zoom pane", "cmd-shift-enter"),
    (Scope::Text, "text.submit", "Send or confirm", "enter"),
    (Scope::Text, "text.new_line", "New line", "shift-enter"),
    (Scope::Text, "text.escape", "Close dialog or menu", "escape"),
];

static DEFAULT_KEYS: std::sync::LazyLock<Vec<Keystroke>> = std::sync::LazyLock::new(|| {
    SHORTCUTS.iter().map(|(_, _, _, key)| Keystroke::parse(key).expect("valid default shortcut")).collect()
});

pub(crate) struct Shortcuts {
    overrides: HashMap<String, (String, Keystroke)>,
    pub(super) error: bool,
}

impl Shortcuts {
    pub(crate) fn load() -> Self {
        let result = (|| {
            let path = std::env::var_os("LEKK_HOME").filter(|p| !p.is_empty()).map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join("Library/Application Support/lekk")));
            let Some(path) = path else { return Ok(HashMap::new()) };
            match std::fs::read_to_string(path.join("keys.json")) {
                Ok(text) => Self::parse(&text),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
                Err(_) => Err(()),
            }
        })();
        let error = result.is_err();
        Self { overrides: result.unwrap_or_default(), error }
    }

    fn parse(text: &str) -> Result<HashMap<String, (String, Keystroke)>, ()> {
        let values: HashMap<String, String> = serde_json::from_str(text).map_err(|_| ())?;
        let mut overrides = HashMap::new();
        for (command, value) in values {
            if !SHORTCUTS.iter().any(|(_, name, _, _)| *name == command) || value.contains(char::is_whitespace) {
                return Err(());
            }
            let key = value.to_lowercase().replace('+', "-");
            let k = Keystroke::parse_with_os(&key, OperatingSystem::Mac).map_err(|_| ())?;
            if !(k.key.chars().count() == 1 || matches!(k.key.as_str(),
                "left" | "right" | "up" | "down" | "space" | "enter" | "escape" | "tab" |
                "backspace" | "delete" | "home" | "end" | "pageup" | "pagedown")
                || k.key.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| (1..=24).contains(&n)))
            {
                return Err(());
            }
            overrides.insert(command, (key, k));
        }
        Ok(overrides)
    }

    pub(crate) fn label(&self, command: &str, default: &'static str) -> String {
        self.overrides.get(command).map_or_else(|| default.to_owned(), |(label, _)| label.clone())
    }

    fn resolve(&self, event: &Keystroke, scope: Scope) -> Option<(&'static str, Keystroke)> {
        for overridden in [true, false] {
            for (&(group, name, _, _), default) in SHORTCUTS.iter().zip(DEFAULT_KEYS.iter()) {
                if scope != group || overridden != self.overrides.contains_key(name) {
                    continue;
                }
                let active = self.overrides.get(name).map_or(default, |(_, k)| k);
                if event.key.eq_ignore_ascii_case(&active.key) && event.modifiers == active.modifiers {
                    return Some((name, default.clone()));
                }
            }
        }
        if scope == Scope::App && event.key == "j"
            && event.modifiers == (gpui::Modifiers { platform: true, ..Default::default() })
            && !self.overrides.contains_key("palette.open")
        {
            return Keystroke::parse("cmd-k").ok().map(|key| ("palette.open", key));
        }
        None
    }

    pub(super) fn is_overridden_default(&self, event: &Keystroke, scope: Scope) -> bool {
        SHORTCUTS.iter().zip(DEFAULT_KEYS.iter()).any(|(&(group, name, _, _), k)| {
            group == scope && self.overrides.contains_key(name)
                && event.key.eq_ignore_ascii_case(&k.key) && event.modifiers == k.modifiers
        })
    }
}

#[test]
fn keys_override_by_command_and_validate_as_a_file() {
    let overrides = Shortcuts::parse(r#"{"settings.open":"cmd+shift+o"}"#).unwrap();
    let keys = Shortcuts { overrides, error: false };
    assert!(keys.resolve(&Keystroke::parse("cmd-,").unwrap(), Scope::App).is_none());
    let (command, _) = keys.resolve(&Keystroke::parse("cmd-shift-o").unwrap(), Scope::App).unwrap();
    assert_eq!(command, "settings.open");
    assert!(Shortcuts::parse(r#"{"settings.open":"cmd-x","missing.command":"cmd-y"}"#).is_err());
    assert!(Shortcuts::parse(r#"{"settings.open":"cmd-typo"}"#).is_err());
}

impl Lekk {
    /// App shortcuts. They work from every field, the terminal included. True when handled.
    pub(super) fn on_shortcut(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.first_run() {
            return false;
        }
        if self.tab == Tab::Terminal && self.selected.is_some() {
            if let Some((_, keystroke)) = self.shortcuts.resolve(&ev.keystroke, Scope::Pane) {
                let mut mapped = ev.clone();
                mapped.keystroke = keystroke;
                if self.pane_key(&mapped, window, cx) {
                    cx.stop_propagation();
                    return true;
                }
            }
        }
        let Some((_, k)) = self.shortcuts.resolve(&ev.keystroke, Scope::App) else {
            return false;
        };
        match k.key.as_str() {
            "h" | "H" if k.modifiers.shift && self.selected_agent().is_some_and(|a| {
                matches!(a.status.as_str(), "running" | "idle" | "waiting") && !matches!(a.kind.as_str(), "cmd" | "shell")
            }) => self.lifecycle("hibernate", cx),
            "f" | "F" if k.modifiers.shift => self.open_search(window, cx),
            "k" => self.open_palette(window, cx),
            "," => self.open_settings(window, cx),
            "/" => {
                self.help_open = !self.help_open;
                cx.notify();
            }
            "n" => self.open_new_agent(None, window, cx),
            "t" if !k.modifiers.shift => {
                if let Some(path) = self.selected_worktree_path() {
                    self.new_terminal(path, window, cx);
                }
            }
            "s" if self.tab == Tab::Files => self.save_file(cx),
            "1" | "2" | "3" | "4" | "5" => {
                let i = k.key.parse::<usize>().unwrap_or(1) - 1;
                self.set_tab(TABS[i].1, window, cx);
            }
            "up" | "down" => {
                let dir = if k.key == "up" { -1 } else { 1 };
                if let Some(id) = step(&self.agents, self.selected.as_deref(), dir) {
                    if self.selected.as_ref() != Some(&id) {
                        self.select(id, cx);
                        self.set_tab(self.tab, window, cx);
                    }
                }
            }
            _ => return false,
        }
        cx.stop_propagation();
        true
    }

    /// An open menu or shortcuts sheet takes every key; Escape closes it. True when one was open.
    pub(super) fn menu_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        if self.menu.is_none() && !self.help_open {
            return false;
        }
        if ev.keystroke.key == "escape" {
            self.menu = None;
            self.help_open = false;
            cx.notify();
        }
        true
    }

    /// Typing into the focused text field.
    pub(super) fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mut mapped;
        let ev = if let Some((_, keystroke)) = self.shortcuts.resolve(&ev.keystroke, Scope::Text) {
            mapped = ev.clone();
            mapped.keystroke = keystroke;
            &mapped
        } else if self.shortcuts.is_overridden_default(&ev.keystroke, Scope::Text) {
            return;
        } else {
            ev
        };
        if self.menu_key(ev, cx) {
            return;
        }
        if self.palette.is_some() {
            return self.palette_key(ev, window, cx);
        }
        if self.settings_open {
            if self.secret_key(ev, cx) {
                return;
            }
            if ev.keystroke.key == "escape" {
                self.settings_open = false;
                cx.notify();
            }
            return;
        }
        if self.search.is_some() {
            return self.search_key(ev, cx);
        }
        if let Some(management::Dialog::Issues { list, filter, .. }) = &mut self.dialog {
            let k = &ev.keystroke;
            match edit(filter, &k.key, k.key_char.as_deref(), k.modifiers.shift, k.modifiers.platform || k.modifiers.control, false) {
                Edit::Submit => {
                    if let Some((i, _)) = super::issues::matching(list, filter).first() {
                        let i = *i;
                        self.pick_issue(i, cx);
                    }
                }
                Edit::Changed => cx.notify(),
                Edit::Ignored if k.key == "escape" => {
                    self.dialog = None;
                    cx.notify();
                }
                Edit::Ignored => {}
            }
            return;
        }
        if let Some(management::Dialog::Automations(f)) = &mut self.dialog {
            let k = &ev.keystroke;
            if k.key == "tab" {
                f.on_prompt = !f.on_prompt;
                return cx.notify();
            }
            let on_prompt = f.on_prompt;
            let text = if on_prompt { &mut f.prompt } else { &mut f.name };
            if k.key == "v" && k.modifiers.platform {
                if let Some(value) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    text.push_str(&value);
                }
                return cx.notify();
            }
            match edit(text, &k.key, k.key_char.as_deref(), k.modifiers.shift,
                k.modifiers.platform || k.modifiers.control, on_prompt) {
                Edit::Submit => self.add_automation(cx),
                Edit::Changed => cx.notify(),
                Edit::Ignored if k.key == "escape" => {
                    self.dialog = None;
                    cx.notify();
                }
                Edit::Ignored => {}
            }
            return;
        }
        if let Some(management::Dialog::Quick { name, command, on_command, .. }) = &mut self.dialog {
            let k = &ev.keystroke;
            if k.key == "tab" {
                *on_command = !*on_command;
                return cx.notify();
            }
            let text = if *on_command { command } else { name };
            match edit(text, &k.key, k.key_char.as_deref(), k.modifiers.shift,
                k.modifiers.platform || k.modifiers.control, false) {
                Edit::Submit => self.add_quick(cx),
                Edit::Changed => cx.notify(),
                Edit::Ignored if k.key == "escape" => {
                    self.dialog = None;
                    cx.notify();
                }
                Edit::Ignored => {}
            }
            return;
        }
        if let Some(management::Dialog::Rename { text, .. } | management::Dialog::AddMachine { text, .. } | management::Dialog::ProjectAdd { text, .. } | management::Dialog::WorktreeCreate { text, .. } | management::Dialog::ProjectSetup { text, .. }) = &mut self.dialog {
            let k = &ev.keystroke;
            if k.key == "v" && k.modifiers.platform {
                if let Some(value) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    text.push_str(value.trim());
                    cx.notify();
                }
                return;
            }
            match edit(text, &k.key, k.key_char.as_deref(), k.modifiers.shift,
                k.modifiers.platform || k.modifiers.control, false) {
                Edit::Submit if matches!(self.dialog, Some(management::Dialog::AddMachine { .. })) => self.add_machine(cx),
                Edit::Submit if matches!(self.dialog, Some(management::Dialog::Rename { .. })) => self.rename(cx),
                Edit::Submit => self.submit_workspace_dialog(cx),
                Edit::Changed => cx.notify(),
                Edit::Ignored if k.key == "escape" => {
                    self.dialog = None;
                    cx.notify();
                }
                Edit::Ignored => {}
            }
            return;
        }
        if self.dialog.is_some() {
            if ev.keystroke.key == "escape" {
                self.dialog = None;
                cx.notify();
            }
            return;
        }
        if self.new_agent.is_some() {
            return self.new_agent_key(ev, window, cx);
        }
        if self.comment_key(ev, window, cx) { return; }
        if self.commit_focus.is_focused(window) {
            let k = &ev.keystroke;
            match edit(&mut self.commit_message, &k.key, k.key_char.as_deref(), k.modifiers.shift,
                k.modifiers.platform || k.modifiers.control, true) {
                Edit::Submit => self.git_action("commit", cx),
                Edit::Changed => cx.notify(),
                Edit::Ignored => {}
            }
            return;
        }
        if self.tab == Tab::Files && self.file_key(ev, window, cx) { return; }
        if self.prompt_focus.is_focused(window) {
            if self.mention_key(ev, cx) {
                cx.stop_propagation();
                return;
            }
            if ev.keystroke.key == "escape" && self.can_interrupt() {
                return self.interrupt(cx);
            }
        }
        let url = self.url_focus.is_focused(window);
        let text = if url {
            &mut self.url
        } else if self.prompt_focus.is_focused(window) {
            &mut self.prompt
        } else {
            return;
        };
        let k = &ev.keystroke;
        let command = k.modifiers.platform || k.modifiers.control;
        match edit(
            text,
            &k.key,
            k.key_char.as_deref(),
            k.modifiers.shift,
            command,
            !url,
        ) {
            Edit::Submit if url => self.load_url(cx),
            Edit::Submit => self.send_prompt(cx),
            Edit::Changed => {
                if !url {
                    self.update_mentions(cx);
                }
                // Handled here: the system input handler must not type the key a second time.
                cx.stop_propagation();
                cx.notify();
            }
            Edit::Ignored => {}
        }
    }
}
