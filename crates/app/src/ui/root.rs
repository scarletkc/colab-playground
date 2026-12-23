//! The window's root view: the app's title strip over Ely's app shell (sidebar and page), the
//! toasts, and Ely's resize border for client-drawn windows.

use colab_playground_core::plugins::InputKind;
use ely_gpui_component::{
    feedback::ToastViewport,
    forms::TextInput,
    layout::{AppShell, ScrollArea},
    primitives::{FocusScope, raise},
    shell::ResizeBorder,
    theme::{ActiveTheme, Mode, TextSize, Theme},
};
use gpui::{
    App, AppContext, Context, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement,
    Render, Styled, Subscription, Window, div, prelude::FluentBuilder as _,
};

use crate::{
    i18n::keys,
    menu,
    platform::{self, Chrome},
    state::{AppState, InputSlot, WindowPlace},
    ui::{Inputs, dialogs, overlays, pages, sidebar, tagged, titlebar},
};

pub const PAGE_SELECTOR: &str = "page-area";

/// Draw order of the title strip: above Ely's dialog backdrops (priority 0).
const TITLE_STRIP_PRIORITY: usize = 1;
const PORT_DIGITS: usize = u16::MAX.ilog10() as usize + 1;

pub struct RootView {
    focus: FocusHandle,
    state: Entity<AppState>,
    inputs: Inputs,
    fields_plugin: Option<String>,
    /// The label and kind each run-form field was made with.
    field_specs: std::collections::BTreeMap<String, (String, InputKind)>,
    page_scroll: gpui::ScrollHandle,
    shown_route: crate::route::Route,
    _subscriptions: Vec<Subscription>,
}

/// The close check, for every close (system, drawn, Cmd+W): whether the window may close now.
/// While the tray icon shows, the window closes into the tray, keeping what the fields hold
/// (`texts`). Otherwise the app quits, asking first while runtimes still bill, and the close
/// itself never removes the window: quitting does.
fn may_close(
    state: &Entity<AppState>,
    texts: impl FnOnce(&App) -> Vec<(InputSlot, String)>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    if state.read(cx).closes_to_tray() {
        let place = WindowPlace {
            bounds: window.window_bounds(),
            display: window.display(cx).map(|display| display.id()),
        };
        let texts = texts(cx);
        state.update(cx, |state, cx| {
            state.window_closed_to_tray(place, texts, cx)
        });
        return true;
    }
    state.update(cx, |state, cx| state.request_quit(cx));
    false
}

impl RootView {
    /// The root over `state`; follows the window's light or dark appearance into the state.
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let (colab_path, colab_python) = {
            let settings = state.read(cx).settings();
            (
                settings.colab_path.clone().unwrap_or_default(),
                settings.colab_python.clone().unwrap_or_default(),
            )
        };
        let plain = |label: &'static str,
                     placeholder: &'static str,
                     masked: bool,
                     window: &mut Window,
                     cx: &mut Context<Self>| {
            cx.new(|cx| {
                let input = TextInput::new(window, cx)
                    .label_key(label)
                    .placeholder_key(placeholder);
                if masked { input.masked() } else { input }
            })
        };
        let port = |label: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                TextInput::new(window, cx)
                    .label_key(label)
                    .filter(|c| c.is_ascii_digit())
                    .max_len(PORT_DIGITS)
            })
        };
        let field =
            |text: String, label: &'static str, window: &mut Window, cx: &mut Context<Self>| {
                cx.new(|cx| {
                    let mut input = TextInput::new(window, cx)
                        .label_key(label)
                        .placeholder_key(keys::HOST_PATH_PLACEHOLDER);
                    input.set_text(text, cx);
                    input
                })
            };
        let inputs = Inputs {
            code: cx.new(|cx| {
                TextInput::new(window, cx)
                    .label_key(keys::ADD_CODE_LABEL)
                    .placeholder_key(keys::ADD_CODE_PLACEHOLDER)
            }),
            colab_path: field(colab_path, keys::HOST_COLAB_PATH, window, cx),
            colab_python: field(colab_python, keys::HOST_PYTHON_PATH, window, cx),
            session_name: plain(
                keys::NEW_NAME,
                keys::NEW_NAME_PLACEHOLDER,
                false,
                window,
                cx,
            ),
            run_session_name: plain(
                keys::NEW_NAME,
                keys::NEW_NAME_PLACEHOLDER,
                false,
                window,
                cx,
            ),
            health: plain(
                keys::FORWARD_HEALTH,
                keys::FORWARD_HEALTH_PLACEHOLDER,
                false,
                window,
                cx,
            ),
            forward_remote: port(keys::FORWARD_REMOTE, window, cx),
            forward_local: port(keys::FORWARD_LOCAL, window, cx),
            plugin_source: plain(
                keys::PLUGIN_SOURCE,
                keys::PLUGIN_SOURCE_PLACEHOLDER,
                false,
                window,
                cx,
            ),
            hf_query: plain(
                keys::HF_SEARCH,
                keys::HF_SEARCH_PLACEHOLDER,
                false,
                window,
                cx,
            ),
            hf_token: plain(
                keys::HF_TOKEN_FIELD,
                keys::HF_TOKEN_PLACEHOLDER,
                true,
                window,
                cx,
            ),
            fields: Default::default(),
        };
        // Ely keeps the close check in a global, so it holds the state and this view weakly.
        let guard = state.downgrade();
        let root = cx.weak_entity();
        ely_gpui_component::shell::guard_close(window, cx, move |window, cx| {
            let Some(state) = guard.upgrade() else {
                return false;
            };
            let root = root.clone();
            let texts = move |cx: &App| {
                root.upgrade()
                    .map(|root| root.read(cx).inputs.texts(cx))
                    .unwrap_or_default()
            };
            may_close(&state, texts, window, cx)
        });
        let subscriptions = vec![
            cx.observe(&state, |_, _, cx| cx.notify()),
            cx.observe_window_appearance(window, |this, window, cx| {
                let mode = Mode::from(window.appearance());
                this.state
                    .update(cx, |state, cx| state.system_appearance_changed(mode, cx));
            }),
        ];
        let mode = Mode::from(window.appearance());
        state.update(cx, |state, cx| state.system_appearance_changed(mode, cx));
        // A spinner redraws the whole window on every frame. Without a GPU that takes several
        // CPU cores for as long as something is under way, and waiting for a free machine can
        // take an hour.
        let still = platform::draws_on_cpu(window.gpu_specs().as_ref());
        if still {
            log::info!("app: no GPU draws the window, so animations are off");
        }
        Theme::update(cx, |theme| theme.reduced_motion = still);
        Self {
            focus,
            state,
            inputs,
            fields_plugin: None,
            field_specs: Default::default(),
            page_scroll: gpui::ScrollHandle::new(),
            shown_route: crate::route::Route::default(),
            _subscriptions: subscriptions,
        }
    }

    pub fn inputs(&self) -> &Inputs {
        &self.inputs
    }

    pub fn state(&self) -> &Entity<AppState> {
        &self.state
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// Closes the window as its close button does (Close Window in the macOS menu bar, Cmd+W).
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let texts = self.inputs.texts(cx);
        if may_close(&self.state, move |_| texts, window, cx) {
            window.remove_window();
        }
    }

    /// Makes the open run form's text, secret and model fields, then applies the text
    /// state asked for (`AppState::set_input`).
    fn sync_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (plugin_changed, updates, has_pending) = {
            let state = self.state.read(cx);
            // A window that closed into the tray can still draw before it is gone (tests draw it
            // at once): the texts wait for the next window.
            let has_pending = !state.window_hidden() && state.has_pending_inputs();
            let info = state.run_form().and_then(|form| state.plugin(&form.plugin));
            if let Some(info) = info {
                let tag = state.language().tag();
                let changed = self.fields_plugin.as_deref() != Some(info.manifest.id.as_str());
                let mut updates = Vec::new();
                for input in &info.manifest.inputs {
                    if !matches!(
                        input.kind,
                        InputKind::Text
                            | InputKind::Secret
                            | InputKind::HfModel
                            | InputKind::Number
                    ) {
                        continue;
                    }
                    let label = input.label.get(tag).unwrap_or(&input.id);
                    if !changed
                        && self
                            .field_specs
                            .get(&input.id)
                            .is_some_and(|(old_label, old_kind)| {
                                old_label == label && *old_kind == input.kind
                            })
                    {
                        continue;
                    }
                    updates.push((input.id.clone(), label.to_owned(), input.kind));
                }
                let plugin_changed = changed.then(|| info.manifest.id.clone());
                (plugin_changed, updates, has_pending)
            } else {
                (None, Vec::new(), has_pending)
            }
        };
        if let Some(plugin) = plugin_changed {
            self.inputs.fields.clear();
            self.field_specs.clear();
            self.fields_plugin = Some(plugin);
        }
        for (id, label, kind) in updates {
            // New, or made for another label or kind (the language changed, or the plugin was
            // installed again under its id): made again, keeping what was typed into the
            // same kind of field.
            let typed = self
                .inputs
                .fields
                .get(&id)
                .filter(|_| self.field_specs.get(&id).is_some_and(|old| old.1 == kind))
                .map(|old| old.read(cx).text().to_owned());
            self.field_specs.insert(id.clone(), (label.clone(), kind));
            let field = cx.new(|cx| {
                let input = TextInput::new(window, cx).label(label);
                let mut input = match kind {
                    InputKind::Secret => input.masked(),
                    // Numbers are typed as text: Ely's number field groups digits, and
                    // a port must never read "8,000".
                    InputKind::Number => {
                        input.filter(|c| c.is_ascii_digit() || c == '.' || c == '-')
                    }
                    _ => input,
                };
                if let Some(typed) = typed {
                    input.set_text(typed, cx);
                }
                input
            });
            self.inputs.fields.insert(id, field);
        }
        if has_pending {
            let pending = self
                .state
                .update(cx, |state, _| state.take_pending_inputs());
            for pending in pending {
                if let Some(input) = self.inputs.slot(&pending.slot) {
                    input.update(cx, |input, cx| {
                        let shown = input.text().trim();
                        let typed = pending
                            .replaces
                            .is_some_and(|replaces| !shown.is_empty() && shown != replaces);
                        if !typed {
                            input.set_text(pending.text, cx);
                        }
                    });
                }
            }
        }
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_inputs(window, cx);
        // A new page starts at its top, not at the previous page's scroll offset.
        let route = self.state.read(cx).route();
        if route != self.shown_route {
            self.shown_route = route;
            self.page_scroll.set_offset(gpui::Point::default());
        }
        // Every size is in rems (Ely's and the app's alike), so the window's rem size zooms
        // text, controls and the room they take together.
        let rem = cx.theme().base_rem() * self.state.read(cx).zoom().scale();
        if window.rem_size() != rem {
            window.set_rem_size(rem);
        }
        let chrome = platform::chrome(window.window_decorations());
        let title_bar = titlebar::render(chrome, window, cx);
        let handle = self.state.clone();
        let state = self.state.read(cx);
        let theme = cx.theme();
        #[expect(
            clippy::disallowed_methods,
            reason = "the title strip sits outside Ely's `AppShell`, which grounds only itself, so the window grounds the strip"
        )]
        let mut root = FocusScope::new(&self.focus)
            .root()
            .size_full()
            .flex()
            .flex_col()
            // Client-drawn on Linux, Ely's resize border grounds a rounded pane instead.
            .when(chrome != Chrome::LinuxClient, |root| {
                root.bg(theme.colors.bg)
            })
            .text_color(theme.colors.fg)
            .font_family(theme.font_family.clone())
            .text_size(theme.text_size(TextSize::Base));
        // Han characters come from the platform's CJK faces; see `platform`.
        root.text_style().font_fallbacks = state.font_fallbacks().cloned();
        let root = root
            // Raised over dialog backdrops (Ely draws them at priority 0, full window), so the
            // title strip stays live while any dialog is open: one click on close runs the
            // close check, and minimise, maximise and dragging keep working. It keeps its place
            // in the layout; menus and toasts (also priority 1, raised later) still draw above it.
            .child(raise("title-strip", title_bar).with_priority(TITLE_STRIP_PRIORITY))
            .child(
                div().flex_1().min_h_0().w_full().child(
                    AppShell::new()
                        .sidebar(sidebar::render(state, &handle, cx))
                        .child(
                            tagged(
                                PAGE_SELECTOR,
                                ScrollArea::new(PAGE_SELECTOR)
                                    .vertical()
                                    .track_scroll(&self.page_scroll)
                                    .size_full()
                                    .child(pages::render(state, &handle, &self.inputs, cx)),
                            )
                            .flex_1()
                            .min_h_0()
                            .w_full(),
                        ),
                ),
            )
            .children(dialogs::render(state, &handle, &self.inputs, cx))
            .children(overlays::render(state, &handle, &self.inputs, cx))
            .child(ToastViewport::new("toasts", state.toaster()));
        // The window's own menu commands act on the window they are typed in.
        let commands = div()
            .size_full()
            .on_action(
                cx.listener(|this, _: &menu::CloseWindow, window, cx| this.close(window, cx)),
            )
            .on_action(|_: &menu::Minimize, window, _| window.minimize_window())
            .on_action(|_: &menu::FillWindow, window, _| window.zoom_window())
            .child(root);
        ResizeBorder::new().child(commands)
    }
}
