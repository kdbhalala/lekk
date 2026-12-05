use gpui::{div, prelude::*, px, Context, Div, KeyDownEvent, MouseButton, MouseDownEvent};
use serde_json::json;

use super::{theme::{self, c}, Lekk};

const LIMIT: usize = 6;

#[derive(Default)]
pub(super) struct Mentions {
    start: Option<usize>,
    dismissed: bool,
    selected: usize,
    paths: Option<Result<Vec<String>, String>>,
    loading: bool,
}

impl Mentions {
    pub(super) fn close(&mut self) {
        self.start = None;
        self.dismissed = false;
        self.selected = 0;
    }

    fn query<'a>(&self, prompt: &'a str) -> Option<&'a str> {
        self.start.filter(|_| !self.dismissed).and_then(|start| prompt.get(start + 1..))
    }

    fn matches<'a>(&'a self, query: &str) -> Vec<&'a str> {
        self.paths.as_ref().and_then(|p| p.as_ref().ok())
            .map_or_else(Vec::new, |paths| filter(paths, query))
    }
}

fn token_start(prompt: &str) -> Option<usize> {
    let word = prompt.split_whitespace().next_back()?;
    (!prompt.ends_with(char::is_whitespace) && word.starts_with('@')).then_some(prompt.len() - word.len())
}

fn filter<'a>(paths: &'a [String], query: &str) -> Vec<&'a str> {
    let query = query.to_lowercase();
    paths.iter().filter(|path| path.to_lowercase().contains(&query))
        .take(LIMIT).map(String::as_str).collect()
}

impl Lekk {
    pub(super) fn update_mentions(&mut self, cx: &mut Context<Self>) {
        let start = token_start(&self.prompt);
        if start != self.mentions.start {
            self.mentions.dismissed = false;
        }
        self.mentions.start = start;
        self.mentions.selected = 0;
        if self.mentions.query(&self.prompt).is_none() || self.mentions.paths.is_some() || self.mentions.loading {
            return;
        }
        let Some(id) = self.selected.clone() else { return };
        self.mentions.loading = true;
        let generation = self.generation;
        self.call(json!({"cmd":"files_list","id":id,"path":"","recursive":true}), cx, move |v, reply, cx| {
            if v.generation != generation {
                return;
            }
            v.mentions.loading = false;
            v.mentions.paths = Some(reply.map(|reply| reply["entries"].as_array().into_iter().flatten()
                .filter(|entry| entry["directory"] == false)
                .filter_map(|entry| entry["path"].as_str().map(str::to_owned)).collect()));
            cx.notify();
        });
    }

    fn insert_mention(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Some(start) = self.mentions.start {
            self.prompt.truncate(start + 1);
            self.prompt.push_str(path);
            self.prompt.push(' ');
            self.mentions.close();
            cx.notify();
        }
    }

    pub(super) fn mention_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let Some(query) = self.mentions.query(&self.prompt) else { return false };
        let matches = self.mentions.matches(query);
        match ev.keystroke.key.as_str() {
            "escape" => self.mentions.dismissed = true,
            "down" if !matches.is_empty() => self.mentions.selected = (self.mentions.selected + 1) % matches.len(),
            "up" if !matches.is_empty() => self.mentions.selected = (self.mentions.selected + matches.len() - 1) % matches.len(),
            "enter" if !ev.keystroke.modifiers.shift => {
                if let Some(path) = matches.get(self.mentions.selected).map(|p| p.to_string()) {
                    self.insert_mention(&path, cx);
                }
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    pub(super) fn mention_menu(&self, focused: bool, cx: &mut Context<Self>) -> Option<Div> {
        let query = self.mentions.query(&self.prompt).filter(|_| focused)?;
        let matches = self.mentions.matches(query);
        let mut menu = div().absolute().bottom_full().left(px(16.)).w(px(350.)).max_w_full()
            .p_1().rounded_md().border_1().border_color(c(theme::BORDER)).bg(c(theme::RAISED))
            .flex().flex_col();
        if matches.is_empty() {
            let message = match &self.mentions.paths {
                None => "Loading files…",
                Some(Err(_)) => "Could not load project files",
                Some(Ok(_)) => "No matching files",
            };
            return Some(menu.child(div().px_2().py_1().child(theme::hint(message))));
        }
        for (i, path) in matches.into_iter().enumerate() {
            let path = path.to_owned();
            menu = menu.child(div().id(("mention", i)).px_2().py_1().rounded_md().truncate()
                .font_family(theme::MONO).text_xs().cursor_pointer()
                .when(i == self.mentions.selected, |d| d.bg(c(theme::ACCENT_DIM)))
                .hover(|d| d.bg(c(theme::ACCENT_DIM)))
                .child(path.clone())
                .on_mouse_down(MouseButton::Left, cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    v.insert_mention(&path, cx);
                })));
        }
        Some(menu)
    }
}

#[test]
fn mention_filter_matches_relative_paths_and_caps_results() {
    let paths = ["README.md", "src/one.rs", "src/two.rs", "tests/one.rs"].map(str::to_owned);
    assert_eq!(filter(&paths, "ONE"), ["src/one.rs", "tests/one.rs"]);
    assert_eq!(filter(&paths, "src/"), ["src/one.rs", "src/two.rs"]);
    assert!(filter(&paths, "missing").is_empty());
    assert_eq!(filter(&[paths.clone(), paths].concat(), "").len(), LIMIT);
    assert_eq!(token_start("look at @src/"), Some(8));
    assert_eq!(token_start("look at @src/ "), None);
    assert_eq!(token_start("name@example.invalid"), None);
}
