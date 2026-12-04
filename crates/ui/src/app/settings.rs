use gpui::{div, prelude::*, Context, Div, PathPromptOptions, Window, WindowAppearance};
use serde_json::{json, Value};

use super::{
    management::{card, overlay},
    theme::{self, button, c},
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

    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = true;
        self.settings_error.clear();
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
        let mut themes = div().flex().gap_2();
        for (name, id) in [("Dark", "dark"), ("Light", "light"), ("System", "system")] {
            themes = themes.child(
                button(name)
                    .id(id)
                    .when(theme == id, |d| d.bg(c(theme::ACCENT_DIM)))
                    .on_click(
                        cx.listener(move |v, _, _, cx| v.save_preferences(json!({"theme":id}), cx)),
                    ),
            );
        }
        let mut kinds = div()
            .id("default-kinds")
            .flex()
            .flex_wrap()
            .gap_2()
            .overflow_y_scroll()
            .max_h(gpui::px(100.));
        for entry in self.kinds.iter().filter(|k| k.installed || k.id == kind) {
            let id = entry.id.clone();
            kinds = kinds.child(
                button(&entry.label)
                    .id(format!("default-kind-{id}"))
                    .when(entry.id == kind, |d| d.bg(c(theme::ACCENT_DIM)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.save_preferences(json!({"default_kind":id}), cx)
                    })),
            );
        }
        Some(overlay(
            card()
                .child("Settings")
                .child("Theme")
                .child(themes)
                .child("Default agent")
                .child(kinds)
                .child("Default repository")
                .child(
                    div()
                        .truncate()
                        .child(repo.unwrap_or("No folder selected").to_owned()),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(button("Choose folder").id("select-default-repo").on_click(
                            cx.listener(|_, _, _, cx| {
                                Self::choose_repo(cx, |v, path, cx| {
                                    v.save_preferences(json!({"default_repo":path}), cx);
                                });
                            }),
                        ))
                        .when(repo.is_some(), |d| {
                            d.child(button("Clear folder").id("clear-default-repo").on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.save_preferences(json!({"default_repo":""}), cx)
                                }),
                            ))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(format!("Terminal font size · {size}"))
                        .child(button("−").id("font-smaller").on_click(cx.listener(
                            move |v, _, _, cx| {
                                if size > 8 {
                                    v.save_preferences(json!({"terminal_font_size":size-1}), cx);
                                }
                            },
                        )))
                        .child(button("+").id("font-larger").on_click(cx.listener(
                            move |v, _, _, cx| {
                                if size < 28 {
                                    v.save_preferences(json!({"terminal_font_size":size+1}), cx);
                                }
                            },
                        ))),
                )
                .child(
                    button(if sound {
                        "Alert sound on"
                    } else {
                        "Alert sound off"
                    })
                    .id("alert-sound")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.save_preferences(json!({"alert_sound":!sound}), cx)
                    })),
                )
                .when(!self.settings_error.is_empty(), |d| {
                    d.child(self.settings_error.clone())
                })
                .child(button("Close").id("close-settings").on_click(cx.listener(
                    |v, _, _, cx| {
                        v.settings_open = false;
                        cx.notify();
                    },
                ))),
        ))
    }
}
