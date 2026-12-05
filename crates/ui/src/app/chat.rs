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

/// A glyph per tool family. Unknown tools get a plain diamond.
fn tool_glyph(name: &str) -> &'static str {
    // Claude names tools "Bash"; Codex and Copilot use "bash", "shell", "create", "view".
    match name.to_ascii_lowercase().as_str() {
        "bash" | "shell" | "exec_command" => "❯",
        "edit" | "write" | "multiedit" | "notebookedit" | "create" | "apply_patch" => "✎",
        "read" | "grep" | "glob" | "ls" | "view" | "read_file" => "⌕",
        "webfetch" | "websearch" | "web_fetch" => "◎",
        "task" | "agent" => "◈",
        _ => "◆",
    }
}

/// "mcp__server__tool" reads as "server · tool".
fn tool_name(name: &str) -> String {
    match name.strip_prefix("mcp__").and_then(|r| r.split_once("__")) {
        Some((server, tool)) => format!("{server} · {tool}"),
        None => name.to_owned(),
    }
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
    assert_eq!(tool_name("mcp__clean-view__plan_steps"), "clean-view · plan_steps");
    assert_eq!(tool_name("Bash"), "Bash");
    assert_eq!(tool_glyph("bash"), tool_glyph("Bash"));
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
        let Some(id) = self.selected.clone() else {
            return;
        };
        if self.prompt.trim().is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.prompt);
        self.mentions.close();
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
            MessageKind::Text if m.user => user_bubble(&m.text).into_any_element(),
            MessageKind::Text => markdown(&m.text).into_any_element(),
            MessageKind::Tool(name) => div()
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(c(theme::BORDER))
                .child(div().text_color(c(theme::ACCENT)).child(tool_glyph(name)))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(tool_name(name)))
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
                .into_any_element(),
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

    pub(super) fn chat_tab(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let queued = self.selected_agent().map_or(&[][..], |a| a.queued.as_slice());
        let list = if self.chat.is_empty() && queued.is_empty() {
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
            for i in 0..self.chat.len() {
                list = list.child(self.message(i, cx));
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
