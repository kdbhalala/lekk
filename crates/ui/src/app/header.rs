//! Agent header: title, branch, status, tabs and the lifecycle button. Also the waiting banner.

use gpui::{div, prelude::*, px, ClickEvent, Context, FontWeight};

use super::terminal::draggable;
use super::theme::{self, button, c, pill};
use super::{Lekk, Tab, BANNER_H, TABS};
use ui::layout::Pane;

impl Lekk {
    pub(super) fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(a) = self.selected_agent() else {
            return div();
        };
        // Hibernate a running, waiting or idle agent; resume a hibernated one.
        let action = match a.status.as_str() {
            "hibernated" => Some(("Resume", "resume")),
            "running" | "idle" | "waiting" => Some(("Hibernate", "hibernate")),
            _ => None,
        };
        let title =
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_4()
                .h(px(44.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(theme::TITLE_SIZE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(a.label().to_string()),
                )
                .when(!a.branch.is_empty(), |d| {
                    d.child(
                        div()
                            .flex_shrink_0()
                            .font_family(theme::MONO)
                            .text_xs()
                            .text_color(c(theme::MUTED))
                            .child(format!("⎇ {}", a.branch)),
                    )
                })
                .child(pill(&a.status))
                .children(a.ports.iter().copied().map(|port| {
                    button(&format!("localhost:{port}"))
                        .id(format!("port-{port}"))
                        .text_xs()
                        .when(self.offline_ports.contains(&port), |d| {
                            d.text_color(c(theme::MUTED))
                        })
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.set_tab(Tab::Browser, w, cx);
                            v.url = format!("http://localhost:{port}");
                            v.load_url(cx);
                            v.check_ports(cx);
                        }))
                }))
                .child(div().flex_1())
                .when_some(self.error.clone(), |d, e| {
                    d.child(
                        div()
                            .truncate()
                            .text_color(c(theme::RED))
                            .child(e),
                    )
                })
                .when_some(action, |d, (label, cmd)| {
                    d.child(button(label).id("lifecycle").flex_shrink_0().on_click(
                        cx.listener(move |v, _: &ClickEvent, _, cx| v.lifecycle(cmd, cx)),
                    ))
                })
                // The menu only removes a worktree; an agent in the repo itself has none.
                .when(a.has_worktree(), |d| {
                    d.child(
                        theme::tip(theme::icon_button("…").id("agent-menu"), "Agent actions")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.dialog = Some(super::management::Dialog::AgentMenu);
                                w.focus(&v.focus, cx);
                                cx.notify();
                            })),
                    )
                });
        let mut tabs = div()
            .flex()
            .items_end()
            .px_2()
            .h(px(40.))
            .border_b_1()
            .border_color(c(theme::BORDER));
        for (index, (label, tab)) in TABS.into_iter().enumerate() {
            // Kinds without a transcript have no Chat tab.
            if tab == Tab::Chat && !a.has_chat(&self.kinds) && self.chat.is_empty() {
                continue;
            }
            let active = self.tab == tab;
            let count = (tab == Tab::Diff && !self.diff.is_empty()).then_some(self.diff.len());
            tabs = tabs.child(
                {
                    let tab_div = div().id(label);
                    match tab {
                        Tab::Chat => draggable(tab_div, Pane::Chat, label),
                        Tab::Diff => draggable(tab_div, Pane::Diff, label),
                        Tab::Browser => draggable(tab_div, Pane::Browser, label),
                        Tab::Terminal | Tab::Files => tab_div,
                    }
                }
                .flex()
                .items_center()
                .gap_2()
                .h_full()
                .px_3()
                .border_b_2()
                .border_color(c(if active { theme::ACCENT } else { theme::BG }))
                .text_color(c(if active { theme::TEXT } else { theme::MUTED }))
                .cursor_pointer()
                .hover(|s| s.text_color(c(theme::TEXT)))
                .child(label)
                .when_some(count, |d, n| {
                    d.child(
                        div()
                            .px_1()
                            .rounded_md()
                            .bg(c(theme::ACCENT_DIM))
                            .text_color(c(theme::ACCENT))
                            .text_xs()
                            .child(n.to_string()),
                    )
                })
                .on_click(
                    cx.listener(move |v, _: &ClickEvent, window, cx| v.set_tab(tab, window, cx)),
                )
                .map(|d| theme::tip(d, format!("{label}  ⌘{}", index + 1))),
            );
        }
        div().flex().flex_col().child(title).child(tabs)
    }

    pub(super) fn waiting_banner(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .h(px(BANNER_H))
            .bg(c(theme::AMBER_DIM))
            .border_b_1()
            .border_color(c(theme::BORDER))
            .child(theme::dot("waiting"))
            .child(
                div()
                    .flex_1()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Claude needs your input"),
            )
            .when(self.tab != Tab::Terminal, |d| {
                d.child(
                    button("Open terminal")
                        .id("open-terminal")
                        .on_click(cx.listener(|v, _: &ClickEvent, window, cx| {
                            v.set_tab(Tab::Terminal, window, cx)
                        })),
                )
            })
    }
}
