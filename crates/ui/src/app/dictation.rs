//! System text input for the chat composer: macOS dictation (Fn Fn, Edit > Start Dictation, the mic
//! button) and input methods type through this handler. Lekk bundles no speech engine.

use std::ops::Range;

use gpui::{Bounds, Context, EntityInputHandler, Pixels, Point, UTF16Selection, Window};

use super::Lekk;

extern "C" {
    fn lekk_start_dictation();
}

/// The byte offset of UTF-16 offset `at` in `s`, clamped to its end.
fn byte_at(s: &str, at: usize) -> usize {
    let mut units = 0;
    for (i, c) in s.char_indices() {
        if units >= at {
            return i;
        }
        units += c.len_utf16();
    }
    s.len()
}

fn len16(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Replace UTF-16 `range` of `text` with `new`; returns the UTF-16 range `new` now covers.
fn splice(text: &mut String, range: Range<usize>, new: &str) -> Range<usize> {
    let (start, end) = (byte_at(text, range.start), byte_at(text, range.end));
    text.replace_range(start..end.max(start), new);
    let at = len16(&text[..start]);
    at..at + len16(new)
}

impl Lekk {
    /// Focus the composer and start system dictation in it.
    pub(super) fn dictate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.prompt_focus, cx);
        // SAFETY: a plain AppKit call on the main thread, where GPUI runs event handlers.
        unsafe { lekk_start_dictation() };
    }

    /// The range new text replaces: the given one, else the marked text, else the end.
    fn target(&self, range: Option<Range<usize>>) -> Range<usize> {
        let end = len16(&self.prompt);
        range.or_else(|| self.prompt_marked.clone().filter(|m| m.end <= end)).unwrap_or(end..end)
    }
}

impl EntityInputHandler for Lekk {
    fn text_for_range(&mut self, range: Range<usize>, adjusted: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let (start, end) = (byte_at(&self.prompt, range.start), byte_at(&self.prompt, range.end));
        *adjusted = Some(len16(&self.prompt[..start])..len16(&self.prompt[..end]));
        Some(self.prompt[start..end].to_owned())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let end = len16(&self.prompt);
        Some(UTF16Selection { range: end..end, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.prompt_marked.clone()
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.prompt_marked = None;
    }

    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        let range = self.target(range);
        splice(&mut self.prompt, range, text);
        self.prompt_marked = None;
        self.update_mentions(cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, _: Option<Range<usize>>, _: &mut Window, cx: &mut Context<Self>) {
        let range = self.target(range);
        let marked = splice(&mut self.prompt, range, text);
        self.prompt_marked = (!marked.is_empty()).then_some(marked);
        cx.notify();
    }

    fn bounds_for_range(&mut self, _: Range<usize>, element: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        Some(element)
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictated_text_replaces_utf16_ranges() {
        let mut t = String::from("héllo 👋");
        assert_eq!(byte_at(&t, 2), 3);
        assert_eq!(splice(&mut t, 6..8, "wave"), 6..10);
        assert_eq!(t, "héllo wave");
        let end = len16(&t);
        assert_eq!(splice(&mut t, end..end, " now"), 10..14);
        assert_eq!(t, "héllo wave now");
        assert_eq!(splice(&mut t, 0..99, ""), 0..0);
        assert!(t.is_empty());
    }
}
