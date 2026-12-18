use gpui_kit::*;

/// Launcher search bar UI
pub struct Launcher;

impl Render for Launcher {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .pl(px(20.))
            .bg(rgb(0xffffff))
            .text_color(rgb(0x9099a8))
            .text_size(px(20.))
            .child("Search something...")
    }
}
