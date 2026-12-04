use super::{
    chat::{short_paths, styled},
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

/// A snippet as plain text: `[text](target)` keeps its text and code backticks go.
fn plain(snippet: &str) -> String {
    let mut out = String::with_capacity(snippet.len());
    let mut rest = snippet;
    while let Some(open) = rest.find('[') {
        let link = rest[open + 1..]
            .split_once("](")
            .and_then(|(text, tail)| Some((text, tail.split_once(')')?.1)))
            .filter(|(text, _)| !text.contains(['[', ']']));
        match link {
            Some((text, tail)) => {
                out.push_str(&rest[..open]);
                out.push_str(text);
                rest = tail;
            }
            None => {
                out.push_str(&rest[..=open]);
                rest = &rest[open + 1..];
            }
        }
    }
    out.push_str(rest);
    // One line: drop code fences and their language word, and fold whitespace.
    let words: Vec<&str> = out.lines()
        .filter(|l| !l.trim_start().starts_with("```"))
        .flat_map(str::split_whitespace)
        .collect();
    words.join(" ").replace('`', "")
}

#[test]
fn snippets_drop_link_targets_and_backticks() {
    assert_eq!(plain("Created [hello.txt](/h/demo/hello.txt) with `hi`."), "Created hello.txt with hi.");
    assert_eq!(plain("a [b] c [d](e"), "a [b] c [d](e");
    assert_eq!(plain("Created `a`. It printed:\n\n```text\nhi\n```"), "Created a. It printed: hi");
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
                                    s.status = match s.hits.len() {
                                        0 => "No results".into(),
                                        1 => "1 match".into(),
                                        n => format!("{n} matches"),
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
            let agent = self.agents.iter().find(|a| a.id == id);
            let title = agent.map_or(id, |a| a.label());
            let kind = agent.map_or("Agent", |a| a.kind_label());
            // "Fix login · Codex" for the agent's words, "Fix login · You" for the prompt.
            let speaker = if hit["role"] == "user" { "You" } else { kind };
            let label = if title == speaker { title.to_owned() } else { format!("{title} · {speaker}") };
            let dir = agent.map_or("", |a| if a.worktree.is_empty() { &a.repo } else { &a.worktree });
            let snippet = short_paths(&plain(hit["snippet"].as_str().unwrap_or("")), dir, &std::env::var("HOME").unwrap_or_default());
            let id = id.to_owned();
            list = list.child(
                theme::item_row()
                    .id(("hit", i))
                    .child(div().text_xs().text_color(c(theme::MUTED)).child(label))
                    .child(styled(
                        &highlight(&snippet, &search.query),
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
                .when(search.status.is_empty() && !search.query.trim().is_empty(), |d| {
                    d.child(hint("Press Return to search"))
                })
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
