//! Keyboard shortcuts and the macOS menu bar (`menu`): each command does what the button it
//! stands for does, nothing while a dialog covers the window, and zooming redraws everything
//! larger or smaller and is kept for the next start.

use colab_playground::{
    i18n::keys,
    menu,
    route::Route,
    state::{Overlay, TrayStatus},
    ui::pages::settings::ZOOM_SELECTOR,
};
use gpui::{Action, TestAppContext};

use crate::support::{Options, TestApp};

/// `key` with the command key: Cmd on macOS, Ctrl elsewhere.
fn command(key: &str) -> String {
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    format!("{modifier}-{key}")
}

fn run(app: &mut TestApp<'_>, action: impl Action) {
    app.cx
        .update(|window, cx| window.dispatch_action(Box::new(action), cx));
    app.settle();
}

fn rem(app: &mut TestApp<'_>) -> f32 {
    app.cx.update(|window, _| f32::from(window.rem_size()))
}

#[gpui::test]
fn the_number_keys_open_the_pages_in_sidebar_order(cx: &mut TestAppContext) {
    let mut app = TestApp::new(cx);
    for (n, route) in Route::ALL.into_iter().enumerate().rev() {
        app.press(&command(&(n + 1).to_string()));
        assert_eq!(app.route(), route, "key {}", n + 1);
    }
    app.press(&command(","));
    assert_eq!(app.route(), Route::Settings);
}

#[gpui::test]
fn new_session_opens_the_form_on_the_sessions_page(cx: &mut TestAppContext) {
    let mut app = TestApp::new(cx);
    app.press(&command("n"));
    assert_eq!(app.route(), Route::Sessions);
    assert!(matches!(app.overlay(), Some(Overlay::NewSession)));
}

#[gpui::test]
fn a_shortcut_does_nothing_behind_a_dialog(cx: &mut TestAppContext) {
    let mut app = TestApp::new(cx);
    run(&mut app, menu::NewSession);
    assert!(matches!(app.overlay(), Some(Overlay::NewSession)));
    run(&mut app, menu::ShowPlugins);
    run(&mut app, menu::NewSession);
    assert_eq!(
        app.route(),
        Route::Sessions,
        "the page stays behind the form"
    );
    assert!(matches!(app.overlay(), Some(Overlay::NewSession)));
}

#[gpui::test]
fn zooming_redraws_everything_and_is_kept(cx: &mut TestAppContext) {
    let mut app = TestApp::with(cx, Options::default());
    let normal = rem(&mut app);
    app.press(&command("="));
    assert!(rem(&mut app) > normal, "one step larger");
    assert_eq!(
        app.saved_settings().map(|s| s.zoom.percent()),
        Some(110),
        "kept for the next start"
    );
    app.press(&command("-"));
    app.press(&command("-"));
    assert!(rem(&mut app) < normal, "one step smaller than normal");
    app.press(&command("0"));
    assert_eq!(rem(&mut app), normal);
    assert_eq!(app.saved_settings().map(|s| s.zoom.percent()), Some(100));
}

#[gpui::test]
fn zooming_works_with_a_dialog_open(cx: &mut TestAppContext) {
    let mut app = TestApp::new(cx);
    run(&mut app, menu::NewSession);
    let normal = rem(&mut app);
    run(&mut app, menu::ZoomIn);
    assert!(rem(&mut app) > normal);
}

#[gpui::test]
fn settings_shows_the_interface_size(cx: &mut TestAppContext) {
    let mut app = TestApp::new(cx);
    app.go(Route::Settings);
    app.reveal(ZOOM_SELECTOR);
    assert!(app.shown(ZOOM_SELECTOR));
    run(&mut app, menu::ZoomOut);
    assert_eq!(app.read(|state, _| state.zoom().percent()), 90);
}

#[gpui::test]
fn close_window_closes_like_the_close_button(cx: &mut TestAppContext) {
    let mut app = TestApp::new(cx);
    app.update(|state, cx| state.set_close_to_tray(false, cx));
    run(&mut app, menu::CloseWindow);
    assert!(
        matches!(app.overlay(), Some(Overlay::Quit(_))),
        "runtimes bill, so it asks first"
    );
}

#[gpui::test]
fn close_window_closes_into_the_tray_while_its_icon_shows(cx: &mut TestAppContext) {
    let mut app = TestApp::new(cx);
    app.update(|state, cx| state.set_tray_status(TrayStatus::Shown, cx));
    let state = app.state.clone();
    app.cx
        .update(|window, cx| window.dispatch_action(Box::new(menu::CloseWindow), cx));
    app.cx.cx.run_until_parked();
    let (hidden, asked, windows) = app.cx.cx.update(|cx| {
        let state = state.read(cx);
        (
            state.window_hidden(),
            state.overlay().is_some(),
            cx.windows().len(),
        )
    });
    assert!(hidden, "the app keeps running in the tray");
    assert!(!asked, "nothing asks");
    assert_eq!(windows, 0, "the window is gone");
}

#[gpui::test]
fn the_menu_bar_lists_every_command_in_the_shown_language(cx: &mut TestAppContext) {
    let mut app = TestApp::new(cx);
    let menus = app.cx.update(|_, cx| menu::menus(cx));
    let names: Vec<String> = menus.iter().map(|m| m.name.to_string()).collect();
    let expected = [
        keys::APP_NAME,
        keys::MENU_FILE,
        keys::MENU_EDIT,
        keys::MENU_VIEW,
        keys::MENU_WINDOW,
    ]
    .map(|key| app.text(key).to_string());
    assert_eq!(names, expected);
    let view = &menus[3];
    for route in Route::ALL {
        let title = app.text(route.title_key()).to_string();
        assert!(
            view.items.iter().any(|item| matches!(
                item,
                gpui::MenuItem::Action { name, .. } if *name == title
            )),
            "View lists {route:?}"
        );
    }
}
