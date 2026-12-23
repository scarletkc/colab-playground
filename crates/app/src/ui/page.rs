//! A page's frame: Ely's `Page`, but with a header that wraps. Ely's keeps the title and the
//! actions on one line, so at a large interface size it pushes the actions out of the window.

use ely_gpui_component::theme::{ActiveTheme, TextSize};
use gpui::{
    AnyElement, App, FontWeight, IntoElement, ParentElement, RenderOnce, SharedString, Styled,
    Window, div, prelude::FluentBuilder as _,
};

#[derive(IntoElement)]
pub struct Page {
    title: SharedString,
    subtitle: Option<SharedString>,
    actions: Vec<AnyElement>,
    body: Vec<AnyElement>,
}

impl Page {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            actions: Vec::new(),
            body: Vec::new(),
        }
    }

    /// A note under the title.
    pub fn subtitle(mut self, text: impl Into<SharedString>) -> Self {
        self.subtitle = Some(text.into());
        self
    }

    /// Adds an action at the header's end, or under the title where both do not fit.
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }
}

impl ParentElement for Page {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.body.extend(elements);
    }
}

impl RenderOnce for Page {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let title = div()
            .flex()
            .flex_col()
            .gap_1()
            .max_w_full()
            .child(
                div()
                    .text_size(theme.text_size(TextSize::Xxl))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.title),
            )
            .when_some(self.subtitle, |block, text| {
                block.child(
                    div()
                        .text_size(theme.text_size(TextSize::Md))
                        .text_color(theme.colors.fg_muted)
                        .child(text),
                )
            });
        #[expect(
            clippy::disallowed_methods,
            reason = "Ely's horizontal `Divider` draws nothing under the header"
        )]
        let header = div()
            .flex()
            .flex_wrap()
            .items_end()
            .justify_between()
            .gap_x_6()
            .gap_y_4()
            .pb_6()
            .border_b_1()
            .border_color(theme.colors.border)
            .child(title)
            .when(!self.actions.is_empty(), |header| {
                header.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .max_w_full()
                        .items_center()
                        .gap_2()
                        .children(self.actions),
                )
            });
        div()
            .flex()
            .flex_col()
            .gap_8()
            .pl_10()
            // Ely's `ScrollArea` keeps its scrollbar's track free beside the page: with it, the
            // right margin is as wide as the left.
            .pr_7()
            .py_8()
            .child(header)
            .child(div().flex().flex_col().gap_6().children(self.body))
    }
}
