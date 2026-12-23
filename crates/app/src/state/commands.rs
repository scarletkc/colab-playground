//! What the keyboard shortcuts and the macOS menu bar do (`crate::menu`), beyond what a button
//! already does: each acts like the button it stands for, and does nothing where that button is
//! out of reach. While a dialog is open the window behind it takes no clicks, so it takes no
//! shortcut either; zooming is the exception, as it changes how everything is drawn, the dialog
//! included. A page command from the menu bar still brings back a window closed into the menu
//! bar, showing the dialog where it was left.

use gpui::Context;

use super::{AppState, Op};
use crate::{route::Route, settings::Zoom};

impl AppState {
    /// Whether a dialog covers the window (an account dialog or any other).
    pub fn dialog_open(&self) -> bool {
        self.dialog().is_some() || self.overlay().is_some()
    }

    /// Shows `route`, as its sidebar entry does. From the macOS menu bar this works with the
    /// window closed into the menu bar too: it opens again, and if a dialog was open there, it
    /// shows the dialog, which still holds the page where it was.
    pub fn show_page(&mut self, route: Route, cx: &mut Context<Self>) {
        self.show_window(cx);
        if !self.dialog_open() {
            self.navigate(route, cx);
        }
    }

    /// Opens the new-session form on the Sessions page. Until the CLI is installed and an account
    /// is saved, the page shows what to set up first instead, as its disabled New session button
    /// does.
    pub fn new_session_from_shortcut(&mut self, cx: &mut Context<Self>) {
        self.show_window(cx);
        if self.dialog_open() {
            return;
        }
        self.navigate(Route::Sessions, cx);
        if self.cli_installed() && self.has_saved_accounts() {
            self.open_new_session(cx);
        }
    }

    /// Loads again what the shown page lists, as its refresh button does, and only where that
    /// button shows and is live. Plugins reads its folder again, as each failed plugin's Check
    /// again does, so a plugin copied in by hand shows up. Settings lists nothing that changes on
    /// its own.
    pub fn refresh_page(&mut self, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let usage_shown = match self.route() {
            Route::Sessions => {
                if self.cli_installed() && self.has_saved_accounts() && !self.is_busy(Op::Runtimes)
                {
                    self.after_runtime_change(cx);
                }
                return;
            }
            Route::Overview => self.backend_error().is_none() && self.checklist().complete(),
            Route::Accounts => self.has_saved_accounts(),
            Route::Plugins => {
                self.refresh_plugins(cx);
                return;
            }
            Route::Settings => return,
        };
        if usage_shown && !self.is_busy(Op::Usage) {
            self.refresh_usage(true, cx);
        }
    }

    /// How large the window draws text and controls.
    pub fn zoom(&self) -> Zoom {
        self.settings.zoom
    }

    /// Draws everything at `zoom` and keeps it for the next start.
    pub fn set_zoom(&mut self, zoom: Zoom, cx: &mut Context<Self>) {
        if self.settings.zoom.percent() == zoom.percent() {
            return;
        }
        log::info!("app: zoom -> {}%", zoom.percent());
        self.settings.zoom = zoom;
        self.persist_settings(cx);
        cx.notify();
    }

    /// One step larger; nothing at the largest.
    pub fn zoom_in(&mut self, cx: &mut Context<Self>) {
        if let Some(zoom) = self.settings.zoom.larger() {
            self.set_zoom(zoom, cx);
        }
    }

    /// One step smaller; nothing at the smallest.
    pub fn zoom_out(&mut self, cx: &mut Context<Self>) {
        if let Some(zoom) = self.settings.zoom.smaller() {
            self.set_zoom(zoom, cx);
        }
    }

    /// Back to the size the app starts at.
    pub fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(Zoom::default(), cx);
    }
}
