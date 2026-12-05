//! lekk-ui: GPUI client. Pure IPC client of the daemon. Closing it leaves agents running.

mod app;

use gpui::{
    actions, point, prelude::*, px, size, App, Bounds, Context, KeyBinding, Menu, MenuItem, TitlebarOptions,
    WindowBounds, WindowOptions,
};
use gpui_platform::application;
use ui::proto::socket_path;

actions!(lekk, [Quit]);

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
    if std::os::unix::net::UnixStream::connect(&sock).is_err() {
        // The CLI launches its sibling daemon and waits for socket readiness.
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe.with_file_name("lekk"))
                .args(["agent", "list"])
                .stdout(std::process::Stdio::null())
                .status();
        }
    }
    let shortcuts = app::keys::Shortcuts::load();
    application().run(move |cx: &mut App| {
        cx.on_action(|_: &Quit, cx| cx.quit());
        let quit = KeyBinding::load(&shortcuts.label("app.quit", "cmd-q"), Box::new(Quit), None, false, None, cx)
            .unwrap_or_else(|_| KeyBinding::new("cmd-q", Quit, None));
        cx.bind_keys([quit]);
        cx.set_menus([Menu::new("Lekk").items([MenuItem::action("Quit Lekk", Quit)])]);
        let bounds = Bounds::centered(None, size(px(1100.), px(700.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                // The app draws the title bar strip, so it follows the Lekk theme, not the system one.
                titlebar: Some(TitlebarOptions {
                    title: Some("Lekk".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(12.), px(9.))),
                }),
                ..Default::default()
            },
            move |window, cx: &mut App| {
                let view = cx.new(|cx: &mut Context<app::Lekk>| {
                    cx.observe_window_appearance(window, |_, _, cx| cx.notify()).detach();
                    cx.observe_window_activation(window, |v: &mut app::Lekk, w, cx| {
                        if w.is_window_active() {
                            v.refresh(cx);
                            v.load_pr(cx);
                        }
                    })
                    .detach();
                    app::Lekk::new(sock, shortcuts, cx)
                });
                let focus = view.read(cx).focus.clone();
                window.focus(&focus, cx);
                view
            },
        )
        .unwrap();
        cx.activate(true);
    });
}
