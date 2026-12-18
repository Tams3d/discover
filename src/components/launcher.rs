use gpui_kit::component::Sizable;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::*;

/// Launcher search bar UI
pub struct Launcher {
    input: Entity<InputState>,
}

impl Launcher {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search something..."));

        let focus_handle = input.read(cx).focus_handle(cx);
        window.focus(&focus_handle, cx);

        Self { input }
    }
}

impl Render for Launcher {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .px(px(20.))
            .bg(rgb(0xffffff))
            .child(
                Input::new(&self.input)
                    .appearance(false)
                    .w_full()
                    .h_full()
                    .px(px(0.))
                    .py(px(0.))
                    .text_size(px(20.))
                    .line_height(px(20.))
                    .text_color(rgb(0x0a0a0a)),
            )
    }
}
