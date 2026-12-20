use gpui_kit::component::ActiveTheme;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, Focusable, IntoElement, Render, Window, div, px};

/// Search bar view for the launcher window
pub struct Launcher {
    input: Entity<InputState>,
}

impl Launcher {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search something..."));

        focus_input(&input, window, cx);

        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                focus_input(&this.input, window, cx);
            } else {
                window.blur(cx);
            }
        })
        .detach();

        Self { input }
    }
}

fn focus_input(input: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    let focus_handle = input.read(cx).focus_handle(cx);
    window.focus(&focus_handle, cx);
}

impl Render for Launcher {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();

        div()
            .size_full()
            .flex()
            .items_center()
            .px(px(20.))
            .bg(theme.background)
            .child(
                Input::new(&self.input)
                    .appearance(false)
                    .w_full()
                    .h_full()
                    .px(px(0.))
                    .py(px(0.))
                    .text_size(px(20.))
                    .line_height(px(28.))
                    .text_color(theme.foreground),
            )
    }
}
