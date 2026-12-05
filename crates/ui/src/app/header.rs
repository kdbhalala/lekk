//! Agent header: title, branch, status, tabs and the lifecycle button. Also the waiting banner.

use gpui::{div, prelude::*, px, ClickEvent, Context, FontWeight, MouseButton, MouseDownEvent};

use super::terminal::draggable;
use super::theme::{self, button, c, pill};
use super::{Lekk, Tab, BANNER_H, TABS};
use ui::layout::Pane;

impl Lekk {
    pub(super) fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(a) = self.selected_agent() else {
            return self.selected_worktree().map_or_else(div, |tree| {
                let mut header = div().flex().items_center().gap_3().px_4().h(px(44.))
                    .border_b_1().border_color(c(theme::BORDER)).child(theme::title(tree.label()));
                let mut tabs = [("Diff", Tab::Diff), ("Files", Tab::Files)];
                tabs.sort_by_key(|(label, _)| !self.tab_pinned(label));
                for (label, tab) in tabs {
                    header = header.child(theme::ghost(label).id(label).flex().items_center().gap_1()
                        .when(self.tab == tab, |d| d.bg(c(theme::RAISED)).text_color(c(theme::TEXT)))
                        .when(self.tab_pinned(label) || self.tab_color(label).is_some(), |d| {
                            d.child(div().text_xs()
                                .text_color(c(self.tab_color(label).unwrap_or(theme::MUTED)))
                                .child(if self.tab_pinned(label) { "◆" } else { "●" }))
                        })
                        .on_mouse_down(MouseButton::Right, cx.listener(move |v, event: &MouseDownEvent, _, cx| {
                            v.open_menu(super::menu::MenuKind::Tab(label), event.position, cx);
                            cx.stop_propagation();
                        }))
                        .on_click(cx.listener(move |v, _, w, cx| v.set_tab(tab, w, cx))));
                }
                header
            });
        };
        let action = match a.status.as_str() {
            "hibernated" => Some(("Wake", "resume", "Resume the saved session")),
            "done" | "failed" if a.kind != "cmd" => Some(("Restart", "restart", "Start the agent again")),
            "running" | "idle" | "waiting" => Some(("Stop", "kill", "Stop the agent process")),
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
                    // A managed worktree's folder is named after its branch; show that name once.
                    let text = match a.branch.as_str() {
                        "" => folder,
                        b if b == folder => format!("⎇ {b}"),
                        b => format!("⎇ {b} · {folder}"),
                    };
                    d.child(theme::ghost(&text).id("path-menu").flex_shrink_0().font_family(theme::MONO)
                        .when(self.menu.is_none(), |d| theme::tip(d, path.clone()))
                        .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |v, ev: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            // Open below the chip so it stays visible.
                            v.open_menu(super::menu::MenuKind::Path(path.clone()), ev.position + gpui::point(px(0.), px(16.)), cx);
                        })))
                })
                .child(pill(&a.status))
                .when_some(self.pr.as_ref().and_then(pr_chip), |d, (text, colour, url)| {
                    d.child(theme::tip(button(&text).id("pr-chip").flex_shrink_0().rounded_full().px_2().py(px(2.)).text_xs().text_color(c(colour)),
                        "Open the pull request in the Browser tab")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.set_tab(Tab::Browser, w, cx);
                            v.url = url.clone();
                            v.load_url(cx);
                        })))
                })
                // A remote agent's port listens on its machine, not on this Mac's localhost.
                // ponytail: no chip there; forward the port with ssh -L if remote previews are needed.
                .children(a.ports.iter().copied().filter(|_| ui::machines::host_of(&a.id).is_none()).map(|port| {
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
                .when_some(action, |d, (label, cmd, tip)| {
                    d.child(theme::tip(button(label).id(format!("lifecycle-{cmd}")), tip).flex_shrink_0()
                        .when(cmd == "kill", |d| d.text_color(c(theme::RED))).on_click(
                        cx.listener(move |v, _: &ClickEvent, _, cx| v.lifecycle(cmd, cx)),
                    ))
                })
                .child(
                    theme::icon_button("…").id("agent-menu").when(self.menu.is_none(), |d| theme::tip(d, "Agent actions"))
                        .on_mouse_down(gpui::MouseButton::Left, {
                            let id = a.id.clone();
                            cx.listener(move |v, ev: &gpui::MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                v.open_menu(super::menu::MenuKind::Agent(id.clone()), ev.position + gpui::point(px(0.), px(19.)), cx);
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
        let mut ordered = TABS;
        ordered.sort_by_key(|(label, _)| !self.tab_pinned(label));
        for (label, tab) in ordered {
            let index = TABS.iter().position(|(_, t)| *t == tab).unwrap_or_default();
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
                .when(self.tab_pinned(label) || self.tab_color(label).is_some(), |d| {
                    d.child(div().text_xs()
                        .text_color(c(self.tab_color(label).unwrap_or(theme::MUTED)))
                        .child(if self.tab_pinned(label) { "◆" } else { "●" }))
                })
                .child(label)
                .on_mouse_down(MouseButton::Right, cx.listener(move |v, event: &MouseDownEvent, _, cx| {
                            v.open_menu(super::menu::MenuKind::Tab(label), event.position, cx);
                            cx.stop_propagation();
                        }))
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
                    .child(format!("{} needs your input", self.selected_agent().map_or("The agent", |a| a.kind_label()))),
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

/// Chip text, colour and link for a pull request reply, such as "PR #12 · Open · Checks pass".
fn pr_chip(pr: &serde_json::Value) -> Option<(String, u32, String)> {
    let number = pr["number"].as_u64()?;
    let url = pr["url"].as_str()?.to_owned();
    let state = match pr["state"].as_str() {
        Some("MERGED") => "Merged",
        Some("CLOSED") => "Closed",
        _ => "Open",
    };
    let (checks, colour) = match pr["checks"].as_str() {
        Some("fail") => (" · Checks failed", theme::RED),
        Some("pending") => (" · Checks running", theme::AMBER),
        Some("pass") => (" · Checks passed", theme::GREEN),
        _ => ("", theme::MUTED),
    };
    Some((format!("PR #{number} · {state}{checks}"), colour, url))
}

#[test]
fn pr_chip_names_state_and_checks() {
    let pr = serde_json::json!({"number": 12, "state": "OPEN", "url": "https://x/pr/12", "checks": "fail"});
    assert_eq!(pr_chip(&pr), Some(("PR #12 · Open · Checks failed".into(), theme::RED, "https://x/pr/12".into())));
    assert_eq!(pr_chip(&serde_json::json!({"number": 3, "state": "MERGED", "url": "u", "checks": ""})).unwrap().0, "PR #3 · Merged");
    assert!(pr_chip(&serde_json::Value::Null).is_none());
}
