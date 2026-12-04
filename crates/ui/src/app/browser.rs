//! Browser tab: a wry webview built on first open, placed over a GPUI canvas.

use std::rc::Rc;

use gpui::{canvas, div, prelude::*, ClickEvent, Context, MouseButton, MouseDownEvent, Window};
use ui::browser::normalize_url;

use super::theme::{self, button, c, field};
use super::Lekk;

impl Lekk {
    /// Build the webview on the first open only. It starts blank; the URL field takes the keys.
    pub(super) fn open_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.build_browser(window);
        self.focus_url(window, cx);
    }

    /// Build the webview once. A browser pane builds it without taking the keyboard.
    pub(super) fn build_browser(&mut self, window: &mut Window) {
        if self.browser.is_none() {
            match wry::WebViewBuilder::new()
                .with_focused(false)
                .build_as_child(window)
            {
                Ok(wv) => self.browser = Some(Rc::new(wv)),
                Err(e) => self.error = Some(format!("Browser failed: {e}")),
            }
        }
    }

    /// Give the keyboard back to GPUI (the webview may hold it after a click) and focus the URL field.
    fn focus_url(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(wv) = &self.browser {
            let _ = wv.focus_parent();
        }
        window.focus(&self.url_focus, cx);
    }

    pub(super) fn load_url(&mut self, cx: &mut Context<Self>) {
        let Some(wv) = &self.browser else {
            return;
        };
        match normalize_url(&self.url) {
            Ok(url) => {
                self.url_error = wv.load_url(&url).err().map(|e| e.to_string());
                self.url = url;
            }
            Err(e) => self.url_error = Some(e),
        }
        cx.notify();
    }

    pub(super) fn browser_panel(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut bar = div().flex().gap_2().p_2().items_center();
        for label in ["Back", "Reload"] {
            bar = bar.child(button(label).id(label).on_click(cx.listener(
                move |v, _: &ClickEvent, _, cx| {
                    if let Some(wv) = &v.browser {
                        let res = if label == "Back" {
                            wv.go_back()
                        } else {
                            wv.reload()
                        };
                        v.error = res.err().map(|e| e.to_string());
                        cx.notify();
                    }
                },
            )));
        }
        let focused = self.url_focus.is_focused(window);
        bar = bar.child(
            field(&self.url, "Type a URL and press Enter", focused)
                .id("url")
                .flex_1()
                .py_1()
                .truncate()
                .track_focus(&self.url_focus)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|v, _: &MouseDownEvent, window, cx| {
                        v.focus_url(window, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ),
        );
        // The webview is a native child view: move it onto this area on every layout.
        let wv = self.browser.clone();
        let area = canvas(
            move |bounds, _, _| {
                if let Some(wv) = wv {
                    let o = bounds.origin;
                    let _ = wv.set_bounds(wry::Rect {
                        position: wry::dpi::LogicalPosition::new(f32::from(o.x), f32::from(o.y))
                            .into(),
                        size: wry::dpi::LogicalSize::new(
                            f32::from(bounds.size.width),
                            f32::from(bounds.size.height),
                        )
                        .into(),
                    });
                }
            },
            |_, _, _, _| {},
        )
        .flex_1()
        .w_full();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(bar)
            .when_some(self.url_error.clone(), |d, e| {
                d.child(
                    div()
                        .px_3()
                        .pb_1()
                        .text_sm()
                        .text_color(c(theme::RED))
                        .child(e),
                )
            })
            .child(area)
    }
}
