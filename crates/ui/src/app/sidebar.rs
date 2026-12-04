//! Sidebar: agents grouped by project, and the empty states.

use gpui::{div, prelude::*, px, ClickEvent, Context, Div, FontWeight};
use ui::agents::projects;
use ui::layout::Pane;

use super::theme::{self, c, dot, primary};
use super::Lekk;

impl Lekk {
    pub(super) fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div()
            .id("agent-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_2()
            .pb_2()
            .gap_1();
        for project in projects(&self.agents) {
            let repo = project.repo.to_string();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .pt_3()
                    .pb_1()
                    .child(badge(project.name))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(project.name.to_string()),
                    )
                    .child(
                        theme::button("…")
                            .id(format!("project-menu-{repo}"))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.dialog = Some(super::management::Dialog::ProjectMenu);
                                w.focus(&v.focus, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id(format!("new-in-{repo}"))
                            .px_1()
                            .rounded_sm()
                            .text_color(c(theme::MUTED))
                            .cursor_pointer()
                            .hover(|s| s.bg(c(theme::HOVER)).text_color(c(theme::TEXT)))
                            .child("+")
                            .on_click(cx.listener(move |v, _: &ClickEvent, window, cx| {
                                v.open_new_agent(Some(repo.clone()), window, cx)
                            })),
                    ),
            );
            for a in project.agents {
                let id = a.id.clone();
                let active = self.selected.as_deref() == Some(a.id.as_str());
                let waiting = a.status == "waiting";
                let row = div().id(format!("agent-{}", a.id));
                list = list.child(
                    super::terminal::draggable(row, Pane::Term(a.id.clone()), a.label())
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(c(if active { theme::BORDER } else { theme::PANEL }))
                        .cursor_pointer()
                        .when(waiting, |d| d.bg(c(theme::AMBER_DIM)))
                        .when(active && !waiting, |d| d.bg(c(theme::RAISED)))
                        .when(!active && !waiting, |d| d.hover(|s| s.bg(c(theme::HOVER))))
                        .child(dot(&a.status))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .child(div().truncate().child(a.label().to_string()))
                                .child(
                                    div()
                                        .truncate()
                                        .font_family(theme::MONO)
                                        .text_xs()
                                        .text_color(c(theme::MUTED))
                                        .child(match a.branch.as_str() {
                                            "" => a.kind_label().to_string(),
                                            b => format!("{} · {b}", a.kind_label()),
                                        }),
                                ),
                        )
                        .on_click(cx.listener(move |v, _: &ClickEvent, window, cx| {
                            v.select(id.clone(), cx);
                            v.set_tab(v.tab, window, cx);
                        })),
                );
            }
        }
        div()
            .flex()
            .flex_col()
            .w(px(super::SIDEBAR_W))
            .flex_shrink_0()
            .h_full()
            .bg(c(theme::PANEL))
            .border_r_1()
            .border_color(c(theme::BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .h(px(44.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(theme::MUTED))
                            .child("PROJECTS"),
                    )
                    .child(
                        theme::button("⌕")
                            .id("search")
                            .on_click(cx.listener(|v, _, w, cx| v.open_search(w, cx))),
                    )
                    .child(
                        div()
                            .id("new-agent")
                            .px_2()
                            .py(px(2.))
                            .rounded_md()
                            .text_sm()
                            .text_color(c(theme::MUTED))
                            .cursor_pointer()
                            .hover(|s| s.bg(c(theme::HOVER)).text_color(c(theme::TEXT)))
                            .child("+ New agent")
                            .on_click(cx.listener(|v, _: &ClickEvent, window, cx| {
                                v.open_new_agent(None, window, cx)
                            })),
                    ),
            )
            .child(list)
    }
}

/// Two letters of the project name on a tinted square.
fn badge(name: &str) -> Div {
    let letters: String = name
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .collect();
    div()
        .size(px(20.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .bg(c(theme::ACCENT_DIM))
        .text_color(c(theme::ACCENT))
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .child(letters.to_uppercase())
}

/// A title and one muted line in the middle of the main area.
pub(super) fn centered(title: &str, line: &str) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .h_full()
        .items_center()
        .justify_center()
        .gap_2()
        .child(
            div()
                .text_size(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.to_string()),
        )
        .child(div().text_color(c(theme::MUTED)).child(line.to_string()))
}

pub(super) fn empty_state(cx: &mut Context<Lekk>) -> impl IntoElement {
    centered(
        "Start your first agent",
        "An agent is a Claude Code session that works on a task in one of your repos.",
    )
    .child(div().pt_2().child(
        primary("New agent  ⌘N").id("empty-new-agent").on_click(
            cx.listener(|v, _: &ClickEvent, window, cx| v.open_new_agent(None, window, cx)),
        ),
    ))
}
