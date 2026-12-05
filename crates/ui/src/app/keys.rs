//! Keyboard: app shortcuts, menu keys, and keys for the focused field or terminal.

use super::*;

impl Lekk {
    /// App shortcuts. They work from every field, the terminal included. True when handled.
    pub(super) fn on_shortcut(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let k = &ev.keystroke;
        if self.first_run() || !k.modifiers.platform {
            return false;
        }
        if self.tab == Tab::Terminal && self.selected.is_some() && self.pane_key(ev, window, cx) {
            cx.stop_propagation();
            return true;
        }
        match k.key.as_str() {
            "h" | "H" if k.modifiers.shift && self.selected_agent().is_some_and(|a| {
                matches!(a.status.as_str(), "running" | "idle" | "waiting") && !matches!(a.kind.as_str(), "cmd" | "shell")
            }) => self.lifecycle("hibernate", cx),
            "f" | "F" if k.modifiers.shift => self.open_search(window, cx),
            "j" | "k" => self.open_palette(window, cx),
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
        if self.menu_key(ev, cx) {
            return;
        }
        if self.palette.is_some() {
            return self.palette_key(ev, window, cx);
        }
        if self.settings_open {
            if ev.keystroke.key == "escape" {
                self.settings_open = false;
                cx.notify();
            }
            return;
        }
        if self.search.is_some() {
            return self.search_key(ev, cx);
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
                cx.notify();
            }
            Edit::Ignored => {}
        }
    }
}
