use gpui::{div, prelude::*, px, Context, Div, PathPromptOptions, Window, WindowAppearance};
use serde_json::{json, Value};

use super::{
    management::{card, overlay},
    theme::{self, button, c, hint, icon_button, row, segment, title, toggle},
    Lekk,
};

impl Lekk {
    pub(super) fn light_mode(&self, window: &Window) -> bool {
        match self.preferences["theme"].as_str() {
            Some("light") => true,
            Some("system") => matches!(
                window.appearance(),
                WindowAppearance::Light | WindowAppearance::VibrantLight
            ),
            _ => false,
        }
    }

    pub(super) fn terminal_font_size(&self) -> f32 {
        self.preferences["terminal_font_size"]
            .as_u64()
            .unwrap_or(13) as f32
    }

    /// Terminal line height in percent of the default.
    pub(super) fn terminal_line_height(&self) -> u64 {
        self.preferences["terminal_line_height"].as_u64().unwrap_or(100)
    }

    /// Lines one wheel notch scrolls in a terminal.
    pub(super) fn scroll_lines(&self) -> u64 {
        self.preferences["terminal_scroll_lines"].as_u64().unwrap_or(3)
    }

    /// Terminal cell width and height in pixels, from the font size and line height.
    pub(super) fn cell(&self) -> (f32, f32) {
        let scale = self.terminal_font_size() / theme::TEXT_SIZE;
        (super::CELL_W * scale, super::CELL_H * scale * self.terminal_line_height() as f32 / 100.)
    }

    /// A − value + control that saves `key` within `min..=max`.
    fn stepper(&self, key: &'static str, value: u64, (min, max, step): (u64, u64, u64), label: String, cx: &mut Context<Self>) -> Div {
        theme::segments()
            .items_center()
            .child(segment("−", false).id(format!("{key}-down")).on_click(cx.listener(move |v, _, _, cx| {
                if value > min {
                    v.save_preferences(json!({key: value.saturating_sub(step).max(min)}), cx);
                }
            })))
            .child(div().w(px(44.)).flex().justify_center().child(label))
            .child(segment("+", false).id(format!("{key}-up")).on_click(cx.listener(move |v, _, _, cx| {
                if value < max {
                    v.save_preferences(json!({key: (value + step).min(max)}), cx);
                }
            })))
    }

    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = true;
        self.settings_error.clear();
        self.secret_edit = None;
        self.load_secrets(cx);
        self.palette = None;
        self.search = None;
        self.dialog = None;
        self.new_agent = None;
        if let Some(browser) = &self.browser {
            let _ = browser.focus_parent();
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn save_preferences(&mut self, patch: Value, cx: &mut Context<Self>) {
        self.settings_error.clear();
        self.call(
            json!({"cmd":"settings_set","patch":patch}),
            cx,
            |v, result, cx| {
                if let Err(error) = result {
                    v.settings_error = error;
                    cx.notify();
                }
            },
        );
    }

    pub(super) fn choose_repo(
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, String, &mut Context<Self>) + 'static,
    ) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |view, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                if let Some(path) = paths.first() {
                    let path = path.to_string_lossy().into_owned();
                    let _ = view.update(cx, |v, cx| done(v, path, cx));
                }
            }
        })
        .detach();
    }

    pub(super) fn settings_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.settings_open {
            return None;
        }
        let theme = self.preferences["theme"].as_str().unwrap_or("dark");
        let kind = self.preferences["default_kind"]
            .as_str()
            .unwrap_or("claude");
        let size = self.terminal_font_size() as u64;
        let sound = self.preferences["alert_sound"].as_bool().unwrap_or(false);
        let repo = self.preferences["default_repo"]
            .as_str()
            .filter(|p| !p.is_empty());
        let mut themes = theme::segments();
        for (name, id) in [("Dark", "dark"), ("Light", "light"), ("System", "system")] {
            themes = themes.child(segment(name, theme == id).id(id).on_click(
                cx.listener(move |v, _, _, cx| v.save_preferences(json!({"theme":id}), cx)),
            ));
        }
        let mut kinds = div()
            .id("default-kinds")
            .flex()
            .flex_wrap()
            .justify_end()
            .gap_1()
            .max_w(px(320.))
            .overflow_y_scroll()
            .max_h(px(100.));
        for entry in self.kinds.iter().filter(|k| k.installed || k.id == kind) {
            let id = entry.id.clone();
            kinds = kinds.child(
                segment(&entry.label, entry.id == kind)
                    .id(format!("default-kind-{id}"))
                    .text_xs()
                    .border_1()
                    .border_color(c(theme::BORDER))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.save_preferences(json!({"default_kind":id}), cx)
                    })),
            );
        }
        let folder = div()
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(
                hint(repo.unwrap_or("No folder selected").to_owned())
                    .truncate()
                    .min_w_0(),
            )
            .when(repo.is_some(), |d| {
                d.child(
                    theme::tip(icon_button("×").id("clear-default-repo"), "Clear folder")
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.save_preferences(json!({"default_repo":""}), cx)
                        })),
                )
            })
            .child(
                button("Choose…")
                    .id("select-default-repo")
                    .flex_shrink_0()
                    .on_click(cx.listener(|_, _, _, cx| {
                        Self::choose_repo(cx, |v, path, cx| {
                            v.save_preferences(json!({"default_repo":path}), cx);
                        });
                    })),
            );
        let font = self.stepper("terminal_font_size", size, (8, 28, 1), size.to_string(), cx);
        let line = self.terminal_line_height();
        let line = self.stepper("terminal_line_height", line, (100, 200, 10), format!("{:.1}", line as f64 / 100.), cx);
        let speed = self.scroll_lines();
        let speed = self.stepper("terminal_scroll_lines", speed, (1, 20, 1), speed.to_string(), cx);
        Some(overlay(
            card()
                .gap_0()
                .child(title("Settings").pb_2())
                .child(div().id("settings-rows").flex().flex_col().min_h_0().flex_1().overflow_y_scroll()
                .child(row("Theme", themes))
                .child(row("Default agent", kinds))
                .child(row("Default repository", folder))
                .child(row("Terminal font size", font))
                .child(row("Terminal line height", line))
                .child(row("Scroll speed (lines)", speed))
                .child(row(
                    "Alert sound",
                    toggle(sound).id("alert-sound").on_click(cx.listener(move |v, _, _, cx| {
                        v.save_preferences(json!({"alert_sound":!sound}), cx)
                    })),
                ))
                .child(row("Slack webhook", self.secret_control("slack_webhook", "https://hooks.slack.com/…", cx)))
                .child(hint("Posts when an agent needs input or finishes. Stored in the Keychain.".to_owned()).pb_2())
                .child(row("Linear API key", self.secret_control("linear_token", "lin_api_…", cx)))
                .child(row("Jira site", self.secret_control("jira_site", "acme.atlassian.net", cx)))
                .child(row("Jira email and API token", self.secret_control("jira_token", "you@acme.com:token", cx)))
                .child(hint("With these set, New worktree from issue also lists your open Linear and Jira issues.".to_owned()).pb_2()))
                .child(footer(
                    self.settings_error.clone(),
                    button("Close").id("close-settings").on_click(cx.listener(|v, _, _, cx| {
                        v.settings_open = false;
                        cx.notify();
                    })),
                )),
        ))
    }
}

/// A dialog footer: an error or hint on the left, actions on the right.
pub(super) fn footer(note: String, actions: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .pt_3()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(c(theme::RED))
                .child(note),
        )
        .child(actions)
}
