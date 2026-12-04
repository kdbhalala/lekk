//! Colour tokens, fonts and small shared pieces.

use gpui::{canvas, div, point, prelude::*, px, rgb, Context, Div, PathBuilder, Rgba, SharedString, Window};

pub const BG: u32 = 0x161618;
pub const PANEL: u32 = 0x1d1d20;
pub const RAISED: u32 = 0x27272b;
pub const HOVER: u32 = 0x2c2c31;
pub const BORDER: u32 = 0x2f2f34;
pub const CODE_BG: u32 = 0x111113;
pub const TEXT: u32 = 0xe6e6e9;
pub const MUTED: u32 = 0x8d8d96;
pub const ACCENT: u32 = 0x7c9cff;
pub const ACCENT_DIM: u32 = 0x2b3558;
pub const GREEN: u32 = 0x4ccf7e;
pub const AMBER: u32 = 0xf2b33d;
pub const AMBER_DIM: u32 = 0x3a2f17;
pub const RED: u32 = 0xf06c6c;

pub const UI_FONT: &str = ".SystemUIFont";
pub const MONO: &str = "Menlo";
/// Type scale: 12 (text_xs) for hints and meta, 13 for body, 15 for titles.
/// Spacing uses gpui's 4/8/12/16 px steps (p_1 to p_4); every corner uses rounded_md.
pub const TEXT_SIZE: f32 = 13.;
pub const TITLE_SIZE: f32 = 15.;

thread_local! { static LIGHT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

pub fn set_light(light: bool) {
    LIGHT.set(light);
}

pub fn c(token: u32) -> Rgba {
    rgb(colour(token))
}

pub fn colour(token: u32) -> u32 {
    if LIGHT.get() {
        match token {
            BG => 0xf8f8fa,
            PANEL => 0xffffff,
            RAISED => 0xeaedf2,
            HOVER => 0xe0e5ef,
            BORDER => 0xc9ced8,
            CODE_BG => 0xf1f3f6,
            TEXT => 0x222530,
            MUTED => 0x555e6e,
            ACCENT => 0x294db0,
            ACCENT_DIM => 0xdce5ff,
            GREEN => 0x166739,
            AMBER => 0x825107,
            AMBER_DIM => 0xf8e9c9,
            RED => 0x9f2929,
            _ => token,
        }
    } else {
        token
    }
}

/// Dot colour and fill for an agent status. Hibernated is hollow.
pub fn status_colour(status: &str) -> (u32, bool) {
    match status {
        "running" => (GREEN, true),
        "waiting" => (AMBER, true),
        "failed" => (RED, true),
        "hibernated" => (MUTED, false),
        _ => (MUTED, true),
    }
}

pub fn dot(status: &str) -> Div {
    let (colour, filled) = status_colour(status);
    let d = div().size(px(8.)).flex_shrink_0().rounded_full();
    if filled {
        d.bg(c(colour))
    } else {
        d.border_1().border_color(c(colour))
    }
}

/// A small rounded label with the status colour.
pub fn pill(status: &str) -> Div {
    let (colour, _) = status_colour(status);
    div()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py(px(2.))
        .rounded_full()
        .border_1()
        .border_color(c(BORDER))
        .text_xs()
        .text_color(c(colour))
        .child(dot(status))
        .child(ui::agents::status_word(status).unwrap_or("Running"))
}

/// A secondary button: bordered, raised on hover.
pub fn button(label: &str) -> Div {
    div()
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(c(BORDER))
        .bg(c(PANEL))
        .cursor_pointer()
        .hover(|s| s.bg(c(HOVER)))
        .child(label.to_string())
}

/// The main action button.
pub fn primary(label: &str) -> Div {
    div()
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(c(ACCENT))
        .bg(c(ACCENT))
        .text_color(c(BG))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|s| s.opacity(0.9))
        .child(label.to_string())
}

/// A borderless list row, as in menus and pick lists: tinted on hover.
pub fn item_row() -> Div {
    div().px_2().py_1().rounded_md().cursor_pointer().hover(|s| s.bg(c(HOVER)))
}

/// A text field box. The caret shows only when focused; the placeholder only when empty.
pub fn field(text: &str, placeholder: &str, focused: bool) -> Div {
    let body = if text.is_empty() && !focused {
        div().text_color(c(MUTED)).child(placeholder.to_string())
    } else if text.is_empty() {
        div().child(div().text_color(c(MUTED)).child(format!("▏{placeholder}")))
    } else {
        div().child(if focused {
            format!("{text}▏")
        } else {
            text.to_string()
        })
    };
    div()
        .px_3()
        .py_2()
        .rounded_md()
        .border_1()
        .border_color(c(if focused { ACCENT } else { BORDER }))
        .bg(c(CODE_BG))
        .child(body)
}

/// A quiet button for toolbars: no border until hovered, muted text.
pub fn ghost(label: &str) -> Div {
    div()
        .px_2()
        .py_1()
        .rounded_md()
        .text_xs()
        .text_color(c(MUTED))
        .cursor_pointer()
        .hover(|s| s.bg(c(HOVER)).text_color(c(TEXT)))
        .child(label.to_string())
}

/// A square, icon-sized button. Pair it with `tip` so the glyph has a name.
pub fn icon_button(glyph: &str) -> Div {
    div()
        .size(px(24.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .text_size(px(TITLE_SIZE))
        .text_color(c(MUTED))
        .cursor_pointer()
        .hover(|s| s.bg(c(HOVER)).text_color(c(TEXT)))
        .child(glyph.to_string())
}

/// A 14 px magnifier drawn as paths, so it needs no icon font or image.
pub fn magnifier() -> impl IntoElement {
    let colour = c(MUTED);
    canvas(|_, _, _| (), move |bounds, _, window, _| {
        let o = bounds.origin;
        let (centre, r) = (o + point(px(5.5), px(5.5)), px(4.5));
        let mut path = PathBuilder::stroke(px(1.6));
        path.move_to(centre + point(r, px(0.)));
        path.arc_to(point(r, r), px(0.), false, true, centre - point(r, px(0.)));
        path.arc_to(point(r, r), px(0.), false, true, centre + point(r, px(0.)));
        path.move_to(centre + point(r * 0.72, r * 0.72));
        path.line_to(o + point(px(13.), px(13.)));
        if let Ok(path) = path.build() {
            window.paint_path(path, colour);
        }
    })
    .size(px(14.))
}

struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(c(BORDER))
            .bg(c(RAISED))
            .text_color(c(TEXT))
            .font_family(UI_FONT)
            .text_xs()
            .child(self.0.clone())
    }
}

/// A hover tooltip with one line of text, such as a name and its shortcut.
pub fn tip<E: StatefulInteractiveElement>(el: E, text: impl Into<SharedString>) -> E {
    let text = text.into();
    el.tooltip(move |_, cx| cx.new(|_| Tip(text.clone())).into())
}

/// A bordered strip that holds `segment`s, as for Theme.
pub fn segments() -> Div {
    div()
        .flex()
        .flex_shrink_0()
        .p(px(2.))
        .rounded_md()
        .border_1()
        .border_color(c(BORDER))
        .bg(c(CODE_BG))
}

/// One choice in `segments` or a chip list. The chosen one is tinted.
pub fn segment(label: &str, active: bool) -> Div {
    div()
        .px_3()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .when(active, |d| d.bg(c(ACCENT_DIM)).text_color(c(ACCENT)))
        .when(!active, |d| {
            d.text_color(c(MUTED))
                .hover(|s| s.bg(c(HOVER)).text_color(c(TEXT)))
        })
        .child(label.to_string())
}

/// An on/off switch.
pub fn toggle(on: bool) -> Div {
    div()
        .w(px(32.))
        .h(px(20.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .p(px(2.))
        .rounded_full()
        .cursor_pointer()
        .bg(c(if on { ACCENT } else { RAISED }))
        .border_1()
        .border_color(c(if on { ACCENT } else { BORDER }))
        .when(on, |d| d.justify_end())
        .child(div().size(px(14.)).rounded_full().bg(c(if on { BG } else { MUTED })))
}

/// A settings row: label on the left, control on the right.
pub fn row(label: &str, control: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .py_2()
        .border_b_1()
        .border_color(c(BORDER))
        .child(div().flex_shrink_0().child(label.to_string()))
        .child(control)
}

/// A dialog title.
pub fn title(text: &str) -> Div {
    div()
        .text_size(px(TITLE_SIZE))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text.to_string())
}

/// One muted line of help text.
pub fn hint(text: impl Into<SharedString>) -> Div {
    div().text_xs().text_color(c(MUTED)).child(text.into())
}
