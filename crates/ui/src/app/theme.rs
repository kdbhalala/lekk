//! Colour tokens, fonts and small shared pieces.

use gpui::{div, prelude::*, px, rgb, Div, Rgba};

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
pub const TEXT_SIZE: f32 = 13.;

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
        .child(status.to_string())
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
        .text_sm()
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
        .bg(c(ACCENT))
        .text_color(c(BG))
        .text_sm()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|s| s.opacity(0.9))
        .child(label.to_string())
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
