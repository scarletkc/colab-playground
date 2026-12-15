//! The app's commands with keyboard shortcuts, and the macOS menu bar that lists them.
//!
//! Each command is a gpui action handled once for the whole app, so its shortcut, its menu
//! item and the tests reach the same code. The page, new-session, refresh, settings and zoom
//! shortcuts work on every OS, with Cmd on macOS and Ctrl elsewhere. Closing, minimising and
//! hiding the window and quitting come with the menu bar, which only macOS has
//! (`platform::install_menu_bar`): Windows and Linux close and minimise from the title strip and
//! quit from the tray icon's menu.
//!
//! The Edit menu lists the text fields' own commands (Ely's), so it acts on the field that has
//! focus and is greyed out when none has; the fields bind their keys themselves.

use ely_gpui_component::forms::{Copy as CopyText, Cut, Paste, Redo, SelectAll, Undo};
use gpui::{App, Context, Entity, KeyBinding, Menu, MenuItem, OsAction};

use crate::{
    i18n::{Language, keys, tr},
    platform::{self, command_key},
    route::Route,
    state::AppState,
};

gpui::actions!(
    colab_playground,
    [
        /// Quits, asking first while runtimes still bill, as closing the window does.
        Quit,
        /// Shows Settings (the app menu's Settings…).
        OpenSettings,
        /// Opens the new-session form.
        NewSession,
        /// Loads again what the shown page lists.
        Refresh,
        ShowOverview,
        ShowSessions,
        ShowPlugins,
        ShowAccounts,
        ShowSettings,
        /// Draws text and controls one step larger.
        ZoomIn,
        /// Draws text and controls one step smaller.
        ZoomOut,
        /// Draws text and controls at their normal size.
        ResetZoom,
        /// Closes the window as its close button does.
        CloseWindow,
        Minimize,
        /// Fills the screen or goes back (the Window menu's Zoom on macOS).
        FillWindow,
        Hide,
        HideOthers,
        ShowAll,
    ]
);

/// The command that shows `route`.
fn show(route: Route) -> Box<dyn gpui::Action> {
    match route {
        Route::Overview => Box::new(ShowOverview),
        Route::Sessions => Box::new(ShowSessions),
        Route::Plugins => Box::new(ShowPlugins),
        Route::Accounts => Box::new(ShowAccounts),
        Route::Settings => Box::new(ShowSettings),
    }
}

/// The shortcuts every OS has, with Cmd on macOS and Ctrl elsewhere.
pub fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new(command_key!(","), OpenSettings, None),
        KeyBinding::new(command_key!("n"), NewSession, None),
        KeyBinding::new(command_key!("r"), Refresh, None),
        KeyBinding::new(command_key!("1"), ShowOverview, None),
        KeyBinding::new(command_key!("2"), ShowSessions, None),
        KeyBinding::new(command_key!("3"), ShowPlugins, None),
        KeyBinding::new(command_key!("4"), ShowAccounts, None),
        KeyBinding::new(command_key!("5"), ShowSettings, None),
        // `=` is the key `+` is on, so zooming in needs no Shift; with Shift it works too.
        KeyBinding::new(command_key!("="), ZoomIn, None),
        KeyBinding::new(command_key!("+"), ZoomIn, None),
        KeyBinding::new(command_key!("-"), ZoomOut, None),
        KeyBinding::new(command_key!("0"), ResetZoom, None),
    ]
}

/// The shortcuts that come with the macOS menu bar.
pub fn menu_bar_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
    ]
}

/// The macOS menu bar, in the shown language. Built on every OS, so tests check it.
pub fn menus(cx: &App) -> Vec<Menu> {
    let item = |key: &str, action: Box<dyn gpui::Action>| MenuItem::Action {
        name: tr(cx, key),
        action,
        os_action: None,
        checked: false,
        disabled: false,
    };
    let edit = |key: &str, action: Box<dyn gpui::Action>, os_action: OsAction| MenuItem::Action {
        name: tr(cx, key),
        action,
        os_action: Some(os_action),
        checked: false,
        disabled: false,
    };
    let pages = Route::ALL.map(|route| item(route.title_key(), show(route)));
    vec![
        Menu::new(tr(cx, keys::APP_NAME)).items([
            item(keys::MENU_SETTINGS, Box::new(OpenSettings)),
            MenuItem::separator(),
            item(keys::MENU_HIDE, Box::new(Hide)),
            item(keys::MENU_HIDE_OTHERS, Box::new(HideOthers)),
            item(keys::MENU_SHOW_ALL, Box::new(ShowAll)),
            MenuItem::separator(),
            item(keys::MENU_QUIT, Box::new(Quit)),
        ]),
        Menu::new(tr(cx, keys::MENU_FILE)).items([
            item(keys::MENU_NEW_SESSION, Box::new(NewSession)),
            item(keys::MENU_REFRESH, Box::new(Refresh)),
            MenuItem::separator(),
            item(keys::MENU_CLOSE_WINDOW, Box::new(CloseWindow)),
        ]),
        Menu::new(tr(cx, keys::MENU_EDIT)).items([
            edit(keys::MENU_UNDO, Box::new(Undo), OsAction::Undo),
            edit(keys::MENU_REDO, Box::new(Redo), OsAction::Redo),
            MenuItem::separator(),
            edit(keys::MENU_CUT, Box::new(Cut), OsAction::Cut),
            edit(keys::MENU_COPY, Box::new(CopyText), OsAction::Copy),
            edit(keys::MENU_PASTE, Box::new(Paste), OsAction::Paste),
            edit(
                keys::MENU_SELECT_ALL,
                Box::new(SelectAll),
                OsAction::SelectAll,
            ),
        ]),
        Menu::new(tr(cx, keys::MENU_VIEW)).items(pages.into_iter().chain([
            MenuItem::separator(),
            item(keys::MENU_ZOOM_IN, Box::new(ZoomIn)),
            item(keys::MENU_ZOOM_OUT, Box::new(ZoomOut)),
            item(keys::MENU_ACTUAL_SIZE, Box::new(ResetZoom)),
        ])),
        Menu::new(tr(cx, keys::MENU_WINDOW)).items([
            item(keys::MENU_MINIMIZE, Box::new(Minimize)),
            item(keys::MENU_FILL_WINDOW, Box::new(FillWindow)),
        ]),
    ]
}

/// Binds the shortcuts, puts the menu bar up where there is one, and handles every command but
/// the window's own (close, minimise, fill), which the window handles (`ui::root`).
/// The menu bar follows the shown language.
pub fn install(state: &Entity<AppState>, cx: &mut App) {
    cx.bind_keys(bindings());
    platform::install_menu_bar(menus, menu_bar_bindings(), cx);
    let mut shown: Language = state.read(cx).language();
    cx.observe(state, move |state, cx| {
        let language = state.read(cx).language();
        if language != shown {
            shown = language;
            platform::refresh_menu_bar(menus, cx);
        }
    })
    .detach();

    on_state(cx, |_: &Quit, state, cx| state.request_quit(cx));
    on_state(cx, |_: &OpenSettings, state, cx| {
        state.show_page(Route::Settings, cx)
    });
    on_state(cx, |_: &NewSession, state, cx| {
        state.new_session_from_shortcut(cx)
    });
    on_state(cx, |_: &Refresh, state, cx| state.refresh_page(cx));
    on_state(cx, |_: &ShowOverview, s, cx| {
        s.show_page(Route::Overview, cx)
    });
    on_state(cx, |_: &ShowSessions, s, cx| {
        s.show_page(Route::Sessions, cx)
    });
    on_state(cx, |_: &ShowPlugins, s, cx| s.show_page(Route::Plugins, cx));
    on_state(cx, |_: &ShowAccounts, s, cx| {
        s.show_page(Route::Accounts, cx)
    });
    on_state(cx, |_: &ShowSettings, s, cx| {
        s.show_page(Route::Settings, cx)
    });
    on_state(cx, |_: &ZoomIn, state, cx| state.zoom_in(cx));
    on_state(cx, |_: &ZoomOut, state, cx| state.zoom_out(cx));
    on_state(cx, |_: &ResetZoom, state, cx| state.reset_zoom(cx));

    cx.on_action(|_: &Hide, cx: &mut App| cx.hide());
    cx.on_action(|_: &HideOthers, cx: &mut App| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx: &mut App| cx.unhide_other_apps());
}

/// Handles `A` on the app state.
fn on_state<A: gpui::Action>(
    cx: &mut App,
    handle: impl Fn(&A, &mut AppState, &mut Context<AppState>) + 'static,
) {
    cx.on_action(move |action: &A, cx: &mut App| {
        if let Some(state) = AppState::try_global(cx) {
            state.update(cx, |state, cx| handle(action, state, cx));
        }
    });
}
