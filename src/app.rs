use gpui_kit::*;

use crate::components::launcher::Launcher;

const WINDOW_WIDTH: f32 = 620.0;
const WINDOW_HEIGHT: f32 = 60.0;

pub fn run() {
    application().with_assets(assets::Assets).run(|cx| {
        init(cx);

        let window_size = size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT));
        let bounds = window_bounds(window_size, cx);

        open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                ..Default::default()
            },
            cx,
            |window, cx| {
                let view = cx.new(|cx| Launcher::new(window, cx));
                cx.activate(true);
                view
            },
        )
        .detach_and_log_err(cx);
    });
}

/// Places the launcher centered horizontally and 1/3 from the top of the screen
fn window_bounds(window_size: Size<Pixels>, cx: &App) -> Bounds<Pixels> {
    cx.primary_display()
        .map(|display| {
            let visible = display.visible_bounds();
            let origin = point(
                visible.origin.x + (visible.size.width - window_size.width) * 0.5,
                visible.origin.y + (visible.size.height - window_size.height) * (1.0 / 3.0),
            );
            Bounds::new(origin, window_size)
        })
        // Fallback: place window at top-left when display info is unavailable
        .unwrap_or_else(|| Bounds::new(point(px(0.), px(0.)), window_size))
}
