use super::{
    chat::styled,
    management::{card, overlay},
    theme::{self, button, c, field, hint, title},
    Lekk, Tab,
};
use gpui::{div, prelude::*, Context, Div, KeyDownEvent, Window};
use serde_json::{json, Value};
use ui::{
    edit::{edit, Edit},
    markdown::Span,
};

#[derive(Default)]
pub(super) struct Search {
    query: String,
    hits: Vec<Value>,
    status: String,
}

fn highlight(text: &str, query: &str) -> Vec<Span> {
    let lower = query.to_lowercase();
    let mut spans = Vec::new();
    let mut rest = text;
    while !rest.is_empty() && !lower.is_empty() {
        let Some((start, _)) = rest
            .char_indices()
            .find(|(i, _)| rest[*i..].to_lowercase().starts_with(&lower))
        else {
            break;
        };
        let matched = &rest[start..];
        let mut length = 0;
        let mut bytes = 0;
        for ch in matched.chars() {
            length += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
            bytes += ch.len_utf8();
            if length >= lower.len() {
                break;
            }
        }
        if start > 0 {
            spans.push(Span {
                text: rest[..start].into(),
                ..Default::default()
            });
        }
        spans.push(Span {
            text: matched[..bytes].into(),
            bold: true,
            ..Default::default()
        });
        rest = &matched[bytes..];
    }
    if !rest.is_empty() {
        spans.push(Span {
            text: rest.into(),
            ..Default::default()
        });
    }
    spans
}

#[test]
fn marks_repeated_matches_at_character_boundaries() {
    let spans = highlight("Ü Écho éCHO!", "écho");
    assert_eq!(
        spans
            .iter()
            .filter(|s| s.bold)
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>(),
        ["Écho", "éCHO"]
    );
    assert_eq!(
        spans.into_iter().map(|s| s.text).collect::<String>(),
        "Ü Écho éCHO!"
    );
}

impl Lekk {
    pub(super) fn open_search(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dialog = None;
        self.new_agent = None;
        self.search = Some(Search::default());
        if let Some(wv) = &self.browser {
            let _ = wv.focus_parent();
        }
        w.focus(&self.focus, cx);
        cx.notify();
    }
    pub(super) fn search_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(s) = &mut self.search else { return };
        let k = &ev.keystroke;
        if k.key == "escape" {
            self.search = None;
            cx.notify();
            return;
        }
        match edit(
            &mut s.query,
            &k.key,
            k.key_char.as_deref(),
            k.modifiers.shift,
            k.modifiers.platform || k.modifiers.control,
            false,
        ) {
            Edit::Changed => {
                s.hits.clear();
                s.status.clear();
            }
            Edit::Submit if !s.query.trim().is_empty() => {
                let query = s.query.clone();
                s.status = "Searching…".into();
                self.call(
                    json!({"cmd":"search","query":query}),
                    cx,
                    move |v, r, cx| {
                        if let Some(s) = v.search.as_mut().filter(|s| s.query == query) {
                            match r {
                                Ok(r) => {
                                    s.hits = r["hits"].as_array().cloned().unwrap_or_default();
                                    s.status = if s.hits.is_empty() {
                                        "No results".into()
                                    } else {
                                        String::new()
                                    };
                                }
                                Err(e) => s.status = e,
                            }
                            cx.notify();
                        }
                    },
                );
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
    pub(super) fn search_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        let search = self.search.as_ref()?;
        let mut list = div()
            .id("search-results")
            .overflow_y_scroll()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_1();
        for (i, hit) in search.hits.iter().enumerate() {
            let Some(id) = hit["agent_id"].as_str() else {
                continue;
            };
            let Some(seq) = hit["seq"].as_u64() else {
                continue;
            };
            let title = self
                .agents
                .iter()
                .find(|a| a.id == id)
                .map_or(id, |a| a.label());
            let label = format!("{} · {}", title, hit["role"].as_str().unwrap_or(""));
            let id = id.to_owned();
            list = list.child(
                theme::item_row()
                    .id(("hit", i))
                    .child(div().text_xs().text_color(c(theme::MUTED)).child(label))
                    .child(styled(
                        &highlight(hit["snippet"].as_str().unwrap_or(""), &search.query),
                        false,
                    ))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.search = None;
                        v.select_chat(id.clone(), Some(seq), cx);
                        v.set_tab(Tab::Chat, w, cx);
                    })),
            );
        }
        Some(overlay(
            card()
                .child(title("Search chats"))
                .child(field(&search.query, "Enter a query and press Return", true))
                .when(!search.status.is_empty(), |d| d.child(hint(search.status.clone())))
                .when(search.status == "No results", |d| {
                    d.child(hint("Try fewer or different words. Search covers chat transcripts only."))
                })
                .child(list)
                .child(super::settings::footer(
                    String::new(),
                    button("Close")
                        .id("close-search")
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.search = None;
                            cx.notify();
                        })),
                )),
        ))
    }
}
