use gpui_kit::component::ActiveTheme;
use gpui_kit::prelude::*;
use gpui_kit::{App, IntoElement, div, px};

use crate::config::RESULT_HEIGHT;

use crate::providers::Item;

pub fn render_results(results: &[Item], selected: usize, cx: &App) -> impl IntoElement {
    let theme = cx.theme();

    div()
        .flex()
        .flex_col()
        .w_full()
        .children(results.iter().enumerate().map(|(index, entry)| {
            let is_selected = index == selected;
            div()
                .h(px(RESULT_HEIGHT))
                .flex()
                .items_center()
                .px(px(20.))
                .when(is_selected, |d| d.bg(theme.selection))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(
                            div()
                                .text_size(px(14.))
                                .text_color(theme.foreground)
                                .child(entry.title.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(theme.muted_foreground)
                                .child(entry.subtitle.clone().unwrap_or_default()),
                        ),
                )
        }))
}
