//! Chat tab: the transcript with markdown, tool rows and the prompt box.

use gpui::{
    div, font, prelude::*, px, AnyElement, ClickEvent, Context, FontStyle, FontWeight, Hsla,
    MouseButton, MouseDownEvent, StyledText, TextRun, Window,
};
use serde_json::json;
use ui::markdown::{parse, Block, Span};
use ui::proto::MessageKind;

use super::theme::{self, c, field};
use super::{sidebar, Lekk};

/// Spans as one styled text. Code spans use the mono font on a dark background.
pub(super) fn styled(spans: &[Span], size_bold: bool) -> StyledText {
    let mut text = String::new();
    let runs = spans
        .iter()
        .map(|s| {
            text.push_str(&s.text);
            let mut f = font(if s.code { theme::MONO } else { theme::UI_FONT });
            if s.bold || size_bold {
                f.weight = FontWeight::SEMIBOLD;
            }
            if s.italic {
                f.style = FontStyle::Italic;
            }
            TextRun {
                len: s.text.len(),
                font: f,
                color: Hsla::from(c(if s.code { theme::AMBER } else { theme::TEXT })),
                background_color: s.code.then(|| Hsla::from(c(theme::CODE_BG))),
                underline: None,
                strikethrough: None,
            }
        })
        .collect();
    StyledText::new(text).with_runs(runs)
}

fn markdown(text: &str) -> impl IntoElement {
    // ponytail: parsed on every render; cache per message if long chats get slow.
    let mut out = div().flex().flex_col().gap_2().min_w_0();
    for block in parse(text) {
        out = out.child(match block {
            Block::Heading(level, spans) => div()
                .pt_1()
                .text_size(px(match level {
                    1 => 19.,
                    2 => 16.,
                    _ => 14.,
                }))
                .child(styled(&spans, true)),
            Block::Para(spans) => div().child(styled(&spans, false)),
            Block::Item {
                marker,
                depth,
                spans,
            } => div()
                .flex()
                .gap_2()
                .pl(px(4. + 16. * depth as f32))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(c(theme::MUTED))
                        .child(marker),
                )
                .child(div().min_w_0().child(styled(&spans, false))),
            Block::Code(code) => div()
                .p_3()
                .rounded_md()
                .bg(c(theme::CODE_BG))
                .border_1()
                .border_color(c(theme::BORDER))
                .font_family(theme::MONO)
                .text_xs()
                .child(code),
        });
    }
    out
}

/// Give equivalent tools the same label and glyph across transcript formats.
fn tool_display(name: &str) -> (String, &'static str) {
    if let Some((server, tool)) = name.strip_prefix("mcp__").and_then(|rest| rest.split_once("__")) {
        return (format!("{server} · {}", tool_title(tool)), "◆");
    }
    let name = name.strip_prefix("functions.").unwrap_or(name);
    let (label, glyph) = match name.to_ascii_lowercase().as_str() {
        "bash" | "shell" | "terminal" | "exec_command" | "run_terminal_cmd" | "run_shell_command" => ("Bash", "❯"),
        "edit" | "write" | "multiedit" | "notebookedit" | "create" | "apply_patch"
        | "write_file" | "edit_file" | "replace" | "str_replace" | "replace_content" => ("Edit", "✎"),
        "read" | "view" | "read_file" | "view_file" | "read_many_files" => ("Read", "⌕"),
        "grep" | "glob" | "search" | "find" | "grep_search" | "search_file_content" | "search_files" => ("Search", "⌕"),
        "ls" | "list" | "list_files" | "list_directory" | "list_dir" => ("List", "⌕"),
        "webfetch" | "websearch" | "web_fetch" | "web_search" | "google_web_search" => ("Web", "◎"),
        "task" | "agent" | "spawn_agent" | "subagent" => ("Agent", "◈"),
        "todo" | "todowrite" | "update_plan" | "write_todos" => ("Plan", "◆"),
        "question" | "request_user_input" | "askuserquestion" => ("Ask", "◆"),
        _ => return (tool_title(name), "◆"),
    };
    (label.to_owned(), glyph)
}

fn tool_title(name: &str) -> String {
    name.split(['_', '-', ' ']).filter(|word| !word.is_empty()).map(|word| {
        let mut chars = word.chars();
        chars.next().into_iter().flat_map(char::to_uppercase).chain(chars).collect::<String>()
    }).collect::<Vec<_>>().join(" ")
}

/// Paths inside the agent's folder read relative; other paths under home start with "~/".
pub(super) fn short_paths(text: &str, dir: &str, home: &str) -> String {
    let mut out = text.to_owned();
    for (prefix, with) in [(dir, ""), (home, "~/")] {
        let prefix = prefix.trim_end_matches('/');
        if !prefix.is_empty() {
            out = out.replace(&format!("{prefix}/"), with);
        }
    }
    out
}

#[test]
fn tool_lines_read_short() {
    assert_eq!(tool_display("mcp__example__plan_steps").0, "example · Plan Steps");
    for shell in ["Bash", "bash", "shell", "functions.exec_command", "run_shell_command"] {
        assert_eq!(tool_display(shell), ("Bash".into(), "❯"));
    }
    assert_eq!(tool_display("apply_patch"), tool_display("Edit"));
    assert_eq!(tool_display("view"), tool_display("Read"));
    assert_eq!(tool_display("grep_search"), tool_display("Search"));
    assert_eq!(
        short_paths("cat /h/u/demo/a.txt /h/u/b /etc/c", "/h/u/demo/", "/h/u"),
        "cat a.txt ~/b /etc/c"
    );
    assert_eq!(short_paths("ls /x/y", "", "/"), "ls /x/y");
}

impl Lekk {
    pub(super) fn follow_chat(&self) {
        if self.scroll.max_offset().y + self.scroll.offset().y <= px(1.) {
            self.scroll.scroll_to_bottom();
        }
    }

    pub(super) fn can_interrupt(&self) -> bool {
        self.selected_agent().is_some_and(|a| a.status == "running" && !matches!(a.kind.as_str(), "cmd" | "shell"))
    }

    pub(super) fn interrupt(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected.as_ref().filter(|_| self.can_interrupt()) {
            self.call(json!({"cmd":"interrupt","id":id}), cx, Self::report);
        }
    }

    pub(super) fn send_prompt(&mut self, cx: &mut Context<Self>) {
        if self.selected.is_none() || self.prompt.trim().is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.prompt);
        self.mentions.close();
        self.submit_prompt(text, cx);
    }

    pub(super) fn submit_prompt(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else { return };
        self.scroll.scroll_to_bottom();
        self.call(
            json!({"cmd": "prompt", "id": id, "text": text}),
            cx,
            Self::report,
        );
        cx.notify();
    }

    fn message(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let m = &self.chat[i];
        let seq = m.seq;
        match &m.kind {
            MessageKind::Model => div().into_any_element(),
            MessageKind::Text if m.user => user_bubble(&m.text).into_any_element(),
            MessageKind::Text => markdown(&m.text).into_any_element(),
            MessageKind::Tool(name) => {
                let (label, glyph) = tool_display(name);
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(c(theme::BORDER))
                    .child(div().text_color(c(theme::ACCENT)).child(glyph))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(label))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .font_family(theme::MONO)
                            .text_xs()
                            .text_color(c(theme::MUTED))
                            .child(short_paths(
                                m.text.lines().next().unwrap_or_default(),
                                self.selected_agent().map_or("", |a| {
                                    ui::machines::untagged(if a.worktree.is_empty() { &a.repo } else { &a.worktree })
                                }),
                                &std::env::var("HOME").unwrap_or_default(),
                            )),
                    )
                    .into_any_element()
            }
            MessageKind::Result => {
                let expanded = self.expanded.contains(&seq);
                let lines = m.text.lines().count();
                div()
                    .id(("result", seq))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pl_2()
                    .text_color(c(theme::MUTED))
                    .cursor_pointer()
                    .child(format!(
                        "{} Output · {lines} line{}",
                        if expanded { "▾" } else { "▸" },
                        if lines == 1 { "" } else { "s" }
                    ))
                    .when(expanded, |d| {
                        d.child(
                            div()
                                .p_2()
                                .rounded_md()
                                .bg(c(theme::CODE_BG))
                                .font_family(theme::MONO)
                                .text_xs()
                                .text_color(c(theme::TEXT))
                                .child(m.text.clone()),
                        )
                    })
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        if !v.expanded.remove(&seq) {
                            v.expanded.insert(seq);
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            }
        }
    }

    pub(super) fn model_choices(&self) -> &[String] {
        self.selected_agent().and_then(|agent| self.kinds.iter().find(|kind| kind.id == agent.kind))
            .map_or(&[], |kind| &kind.models)
    }

    fn model_chip(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let count = self.model_choices().len().min(7);
        if count == 0 {
            return None;
        }
        let model = self.chat.iter().rev().find(|message| message.kind == MessageKind::Model)
            .map_or("Model", |message| message.text.as_str());
        let label = format!("{model} ▾");
        Some(theme::button(&label).id("model-picker").flex_shrink_0().max_w(px(190.))
            .truncate().text_xs()
            .when(self.menu.is_none(), |d| theme::tip(d, "Choose model"))
            .on_mouse_down(MouseButton::Left, cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let at = ev.position - gpui::point(px(0.), px(26. * count as f32 + 38.));
                v.open_menu(super::menu::MenuKind::Models, at, cx);
            })))
    }

    pub(super) fn chat_tab(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let queued = self.selected_agent().map_or(&[][..], |a| a.queued.as_slice());
        let list = if self.chat.iter().all(|m| m.kind == MessageKind::Model) && queued.is_empty() {
            sidebar::centered("No messages yet", "Send this agent a task below.").into_any_element()
        } else {
            let mut list = div()
                .id("chat-list")
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap_3()
                .px_6()
                .py_4()
                .overflow_y_scroll()
                .track_scroll(&self.scroll);
            for (i, message) in self.chat.iter().enumerate() {
                if message.kind != MessageKind::Model {
                    list = list.child(self.message(i, cx));
                }
            }
            // Held by the daemon until the agent can read them.
            for text in queued {
                list = list.child(
                    div().flex().flex_col().gap_1()
                        .child(div().flex().justify_end().child(theme::hint("Queued · sends when the agent is ready")))
                        .child(user_bubble(text).opacity(0.6)),
                );
            }
            list.into_any_element()
        };
        let focused = self.prompt_focus.is_focused(window);
        let hint = format!(
            "Message {}. Enter sends, Shift+Enter adds a line.",
            self.selected_agent().map_or("the agent", |a| a.kind_label())
        );
        let prompt = field(&self.prompt, &hint, focused)
        .id("prompt")
        .min_h(px(56.))
        .max_h(px(200.))
        .overflow_y_scroll()
        .rounded_md()
        .track_focus(&self.prompt_focus)
        .flex_1()
        .min_w_0()
        .relative()
        .child({
            // Dictation and input methods type through this handler while the prompt has focus.
            let (focus, view) = (self.prompt_focus.clone(), cx.entity());
            gpui::canvas(|_, _, _| {}, move |bounds, _, window, cx| {
                window.handle_input(&focus, gpui::ElementInputHandler::new(bounds, view), cx);
            }).absolute().size_full()
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|v, _: &MouseDownEvent, window, cx| {
                window.focus(&v.prompt_focus, cx);
                cx.stop_propagation();
                cx.notify();
            }),
        );
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(list)
            .child(div().px_4().pb_4().pt_2().relative().child(
                div().flex().items_end().gap_2().child(prompt)
                .child(theme::tip(theme::button("Dictate").id("dictate"), "Start macOS dictation · Fn Fn")
                    .flex_shrink_0()
                    .on_click(cx.listener(|v, _, window, cx| v.dictate(window, cx))))
                .when_some(self.model_chip(cx), |d, chip| d.child(chip))
                .when(self.can_interrupt(), |d| d.child(
                    theme::tip(theme::button("Stop").id("interrupt"), "Interrupt this turn · Esc")
                        .flex_shrink_0()
                        .on_click(cx.listener(|v, _, _, cx| v.interrupt(cx))),
                ))
            ).when_some(self.mention_menu(focused, cx), |d, menu| d.child(menu)))
    }
}

/// A prompt the user sent, on the right.
fn user_bubble(text: &str) -> gpui::Div {
    div().flex().justify_end().child(
        div()
            .max_w(gpui::relative(0.8))
            .px_3()
            .py_2()
            .rounded_md()
            .bg(c(theme::RAISED))
            .child(text.to_string()),
    )
}
