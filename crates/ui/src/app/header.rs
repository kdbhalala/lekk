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
                .when(!a.worktree.is_empty(), |d| {
                    let path = a.worktree.clone();
                    let folder = std::path::Path::new(&path).file_name()
                        .map_or(path.clone(), |f| f.to_string_lossy().into_owned());
                    let text = if a.branch.is_empty() { folder } else { format!("⎇ {} · {folder}", a.branch) };
                    d.child(theme::ghost(&text).id("path-menu").flex_shrink_0().font_family(theme::MONO)
                        .when(self.menu.is_none(), |d| theme::tip(d, path.clone()))
                        .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |v, ev: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            // Open below the chip so it stays visible.
                            v.open_menu(super::menu::MenuKind::Path(path.clone()), ev.position + gpui::point(px(0.), px(16.)), cx);
                        })))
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
                .child(
                    theme::icon_button("…").id("agent-menu").when(self.menu.is_none(), |d| theme::tip(d, "Agent actions"))
                        .on_mouse_down(gpui::MouseButton::Left, {
                            let id = a.id.clone();
                            cx.listener(move |v, ev: &gpui::MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                v.open_menu(super::menu::MenuKind::Agent(id.clone()), ev.position, cx);
                            })
                        }),
                );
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
