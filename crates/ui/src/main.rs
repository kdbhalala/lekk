//! lekk-ui: GPUI client. Pure IPC client of the daemon. Closing it leaves agents running.

mod app;

use gpui::{prelude::*, px, size, App, Bounds, Context, WindowBounds, WindowOptions};
use gpui_platform::application;
use ui::proto::socket_path;

fn main() {
    let Some(sock) = socket_path(
        std::env::var_os("LEKK_SOCKET"),
        std::env::var_os("LEKK_HOME"),
        std::env::var_os("XDG_RUNTIME_DIR"),
        std::env::var_os("HOME"),
    ) else {
        eprintln!("lekk-ui: HOME is not set");
        std::process::exit(1);
    };
    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1100.), px(700.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx: &mut App| {
                let view = cx.new(|cx: &mut Context<app::Lekk>| app::Lekk::new(sock, cx));
                let focus = view.read(cx).focus.clone();
                window.focus(&focus, cx);
                view
            },
        )
        .unwrap();
        cx.activate(true);
    });
}
