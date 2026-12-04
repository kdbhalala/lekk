use std::collections::{HashMap, HashSet};

use gpui::{div, prelude::*, px, Context, Div, FocusHandle, KeyDownEvent, MouseButton, Window};
use serde_json::json;

use super::{
    theme::{self, button, c},
    Lekk,
};

pub(super) struct Files {
    focus: FocusHandle,
    children: HashMap<String, Vec<(String, bool)>>,
    expanded: HashSet<String>,
    file: Option<String>,
    text: String,
    cursor: usize,
    dirty: bool,
    request: u64,
    saving: bool,
    notice: String,
}

impl Files {
    pub(super) fn new(focus: FocusHandle) -> Self {
        Self {
            focus,
            children: HashMap::new(),
            expanded: HashSet::new(),
            file: None,
            text: String::new(),
            cursor: 0,
            dirty: false,
            request: 0,
            saving: false,
            notice: String::new(),
        }
    }

    pub(super) fn dirty(&self) -> bool {
        self.dirty || self.saving
    }

    pub(super) fn clear(&mut self) {
        *self = Self::new(self.focus.clone());
    }
}

fn vertical_cursor(text: &str, at: usize, down: bool) -> usize {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let column = text[start..at].chars().count();
    let next = if down {
        let Some(line_end) = text[at..].find('\n') else {
            return at;
        };
        at + line_end + 1
    } else {
        if start == 0 {
            return at;
        }
        text[..start - 1].rfind('\n').map_or(0, |i| i + 1)
    };
    let line = text[next..].split('\n').next().unwrap_or_default();
    next + line
        .char_indices()
        .nth(column)
        .map_or(line.len(), |(i, _)| i)
}

#[test]
fn editor_vertical_cursor_counts_characters_and_clamps_to_line() {
    let text = "αβγ\nx\nyz";
    assert_eq!(vertical_cursor(text, "αβ".len(), true), "αβγ\nx".len());
    assert_eq!(vertical_cursor(text, "αβγ\nx".len(), false), "α".len());
}

impl Lekk {
    pub(super) fn open_files(&mut self, cx: &mut Context<Self>) {
        if !self.files.children.contains_key("") {
            self.list_files(String::new(), cx);
        }
    }

    fn list_files(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        let generation = self.generation;
        self.call(
            json!({"cmd":"files_list", "id":id, "path":path}),
            cx,
            move |v, reply, cx| {
                if v.generation == generation {
                    match reply {
                        Ok(reply) => {
                            let rows = reply["entries"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|entry| {
                                    Some((
                                        entry["path"].as_str()?.into(),
                                        entry["directory"].as_bool()?,
                                    ))
                                })
                                .collect();
                            v.files.children.insert(path, rows);
                        }
                        Err(error) => v.files.notice = error,
                    }
                    cx.notify();
                }
            },
        );
    }

    fn file_click(
        &mut self,
        path: String,
        directory: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if directory {
            if !self.files.expanded.remove(&path) {
                self.files.expanded.insert(path.clone());
                self.list_files(path, cx);
            }
            cx.notify();
            return;
        }
        if self.files.file.as_ref() == Some(&path) {
            window.focus(&self.files.focus, cx);
            return;
        }
        if self.files.dirty() {
            self.files.notice = "Save or discard changes before opening another file".into();
            cx.notify();
            return;
        }
        let Some(id) = self.selected.clone() else {
            return;
        };
        self.files.request += 1;
        let request = self.files.request;
        let generation = self.generation;
        window.focus(&self.files.focus, cx);
        self.call(
            json!({"cmd":"file_read","id":id,"path":path}),
            cx,
            move |v, reply, cx| {
                if generation == v.generation && request == v.files.request {
                    match reply {
                        Ok(reply) => {
                            v.files.file = Some(path);
                            v.files.text = reply["text"].as_str().unwrap_or_default().into();
                            v.files.cursor = 0;
                            v.files.notice.clear();
                        }
                        Err(error) => v.files.notice = error,
                    }
                    cx.notify();
                }
            },
        );
    }

    pub(super) fn save_file(&mut self, cx: &mut Context<Self>) {
        let (Some(id), Some(path)) = (&self.selected, &self.files.file) else {
            return;
        };
        if !self.files.dirty || self.files.saving {
            return;
        }
        self.files.saving = true;
        let generation = self.generation;
        self.call(
            json!({"cmd":"file_write","id":id,"path":path,"text":self.files.text}),
            cx,
            move |v, reply, cx| {
                if v.generation == generation {
                    v.files.saving = false;
                    v.files.notice = match reply {
                        Ok(_) => {
                            v.files.dirty = false;
                            "Saved".into()
                        }
                        Err(error) => error,
                    };
                    cx.notify();
                }
            },
        );
        cx.notify();
    }

    pub(super) fn file_key(
        &mut self,
        ev: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let f = &mut self.files;
        if !f.focus.is_focused(window) || f.file.is_none() || f.saving {
            return false;
        }
        let key = &ev.keystroke;
        let previous = f.text[..f.cursor]
            .char_indices()
            .next_back()
            .map_or(f.cursor, |(i, _)| i);
        let next = f.text[f.cursor..]
            .chars()
            .next()
            .map_or(f.cursor, |ch| f.cursor + ch.len_utf8());
        let insert = match key.key.as_str() {
            "left" => {
                f.cursor = previous;
                None
            }
            "right" => {
                f.cursor = next;
                None
            }
            "up" | "down" => {
                f.cursor = vertical_cursor(&f.text, f.cursor, key.key == "down");
                None
            }
            "home" => {
                f.cursor = f.text[..f.cursor].rfind('\n').map_or(0, |i| i + 1);
                None
            }
            "end" => {
                f.cursor += f.text[f.cursor..]
                    .find('\n')
                    .unwrap_or(f.text.len() - f.cursor);
                None
            }
            "backspace" => {
                f.text.replace_range(previous..f.cursor, "");
                f.dirty |= previous != f.cursor;
                f.cursor = previous;
                None
            }
            "delete" => {
                f.text.replace_range(f.cursor..next, "");
                f.dirty |= next != f.cursor;
                None
            }
            "enter" => Some("\n".into()),
            "tab" => Some("\t".into()),
            "v" if key.modifiers.platform => cx.read_from_clipboard().and_then(|item| item.text()),
            _ if key.modifiers.platform || key.modifiers.control => return false,
            _ => key
                .key_char
                .clone()
                .filter(|ch| !ch.chars().any(char::is_control)),
        };
        if let Some(text) = insert.filter(|text| !text.is_empty()) {
            if f.text.len() + text.len() <= 1024 * 1024 {
                f.text.insert_str(f.cursor, &text);
                f.cursor += text.len();
                f.dirty = true;
            } else {
                f.notice = "File exceeds 1 MiB".into();
            }
        }
        cx.stop_propagation();
        cx.notify();
        true
    }

    fn file_nodes(&self, path: &str, depth: f32, cx: &mut Context<Self>) -> Div {
        let mut list = div().flex().flex_col();
        for (path, directory) in self.files.children.get(path).into_iter().flatten() {
            let expanded = self.files.expanded.contains(path);
            let marker = if *directory {
                if expanded {
                    "▾ "
                } else {
                    "▸ "
                }
            } else {
                ""
            };
            let name = path.rsplit('/').next().unwrap_or(path);
            let label = format!("{marker}{name}");
            let action_path = path.clone();
            let directory = *directory;
            list = list.child(
                div()
                    .id(path.clone())
                    .pl(px(8. + depth * 12.))
                    .py_1()
                    .truncate()
                    .cursor_pointer()
                    .hover(|s| s.bg(c(theme::HOVER)))
                    .when(self.files.file.as_ref() == Some(path), |d| {
                        d.bg(c(theme::ACCENT_DIM))
                    })
                    .child(label)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.file_click(action_path.clone(), directory, w, cx)
                    })),
            );
            if expanded {
                list = list.child(self.file_nodes(path, depth + 1., cx));
            }
        }
        list
    }

    pub(super) fn files_tab(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tree = div()
            .id("file-tree")
            .w(px(240.))
            .flex_shrink_0()
            .border_r_1()
            .border_color(c(theme::BORDER))
            .overflow_y_scroll()
            .child(self.file_nodes("", 0., cx));
        let mut editor = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p_2()
            .when(!self.files.notice.is_empty(), |d| {
                d.child(self.files.notice.clone())
            });
        if let Some(path) = &self.files.file {
            let selected = path.clone();
            let mut content = self.files.text.clone();
            if self.files.focus.is_focused(window) {
                content.insert(self.files.cursor, '▏');
            }
            editor = editor
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(if self.files.dirty {
                            format!("{path} •")
                        } else {
                            path.clone()
                        })
                        .child(
                            button("Save")
                                .id("save-file")
                                .on_click(cx.listener(|v, _, _, cx| v.save_file(cx))),
                        )
                        .when(self.files.dirty, |d| {
                            d.child(button("Discard").id("discard-file").on_click(cx.listener(
                                move |v, _, w, cx| {
                                    if !v.files.saving {
                                        v.files.dirty = false;
                                        v.files.file = None;
                                        v.file_click(selected.clone(), false, w, cx);
                                    }
                                },
                            )))
                        }),
                )
                .child(
                    div()
                        .id("file-editor")
                        .track_focus(&self.files.focus)
                        .flex_1()
                        .min_h_0()
                        .overflow_scroll()
                        .p_2()
                        .font_family(theme::MONO)
                        .whitespace_nowrap()
                        .bg(c(theme::CODE_BG))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|v, _, w, cx| {
                                w.focus(&v.files.focus, cx);
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        .child(content),
                );
        } else {
            editor = editor.child(super::sidebar::centered(
                "No file open",
                "Pick a file on the left to view and edit it. ⌘S saves.",
            ));
        }
        div().flex().flex_1().min_h_0().child(tree).child(editor)
    }
}
