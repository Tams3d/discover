use gpui_kit::component::ActiveTheme;
use gpui_kit::prelude::*;
use gpui_kit::{
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, ScrollHandle, Window, div, px,
};

use crate::providers::Item;
use crate::ui::layout::RESULT_HEIGHT;

/// Renders the scrollable result list. Rows are direct children of the scroll
/// container so `ScrollHandle::scroll_to_item` can target them by index
pub fn render_results<V: 'static>(
    results: &[Item],
    selected: usize,
    scroll_handle: &ScrollHandle,
    cx: &Context<V>,
    on_hover: impl Fn(&mut V, usize) + Clone + 'static,
    on_activate: impl Fn(&mut V, usize, &mut Window, &mut Context<V>) + Clone + 'static,
) -> impl IntoElement {
    let selection = cx.theme().selection;
    let foreground = cx.theme().foreground;
    let muted = cx.theme().muted_foreground;

    div()
        .id("results-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .children(results.iter().enumerate().map(move |(index, entry)| {
            let is_selected = index == selected;
            let hover = on_hover.clone();
            let activate = on_activate.clone();
            div()
                .h(px(RESULT_HEIGHT))
                .flex_none()
                .flex()
                .items_center()
                // Windows 11: in-page elements use a 4px radius, inset from
                // the window edge
                .mx(px(8.))
                .px(px(12.))
                .rounded_sm()
                .when(is_selected, |row| row.bg(selection))
                .on_mouse_move(cx.listener(move |view, _: &MouseMoveEvent, _, cx| {
                    if index != selected {
                        hover(view, index);
                        cx.notify();
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _: &MouseDownEvent, window, cx| {
                        activate(view, index, window, cx);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .child(
                            div()
                                .text_size(px(14.))
                                .text_color(foreground)
                                .whitespace_nowrap()
                                .truncate()
                                .child(entry.title.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(muted)
                                .whitespace_nowrap()
                                .truncate()
                                .child(entry.subtitle.clone().unwrap_or_default()),
                        ),
                )
        }))
}
