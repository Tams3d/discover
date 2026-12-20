use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use gpui_kit::component::Theme;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyWindowHandle, App, Bounds, Entity, Pixels, Result, Size, Task, Window, WindowBounds,
    WindowKind, WindowOptions, application, assets, init, open_window, point, px, rgb, size,
};
use std::{sync::mpsc, time::Duration};

use crate::components::launcher::Launcher;

const WINDOW_WIDTH: f32 = 620.0;
const WINDOW_HEIGHT: f32 = 60.0;
const POLL_INTERVAL: Duration = Duration::from_millis(30);

pub fn run() {
    let rx = spawn_hotkey_listener();

    application().with_assets(assets::Assets).run(move |cx| {
        init(cx);

        let opening = open_launcher_window(cx);
        spawn_toggle_listener(cx, opening, rx);
    });
}

fn spawn_hotkey_listener() -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel();

    std::thread::spawn(move || {
        let Ok(manager) = GlobalHotKeyManager::new() else {
            return;
        };

        let hotkey = HotKey::new(Some(Modifiers::CONTROL), Code::Space);
        if manager.register(hotkey).is_err() {
            return;
        }

        loop {
            pump_messages();

            while let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
                if event.state == HotKeyState::Pressed {
                    let _ = tx.send(());
                }
            }

            std::thread::sleep(POLL_INTERVAL);
        }
    });

    rx
}

#[cfg(target_os = "windows")]
fn pump_messages() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };

    // SAFETY: zeroed MSG is valid for Win32 message APIs
    let mut msg: MSG = unsafe { std::mem::zeroed() };

    // SAFETY: reads and dispatches queued messages on this thread's message queue
    unsafe {
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn pump_messages() {}

fn open_launcher_window(cx: &mut App) -> Task<Result<(AnyWindowHandle, Entity<Launcher>)>> {
    let window_size = size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT));

    open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(window_bounds(window_size, cx))),
            titlebar: None,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            ..Default::default()
        },
        cx,
        |window, cx| {
            sync_theme(window, cx);
            window
                .observe_window_appearance(|window, cx| {
                    sync_theme(window, cx);
                })
                .detach();

            let view = cx.new(|cx| Launcher::new(window, cx));
            cx.activate(true);
            view
        },
    )
}

fn sync_theme(window: &mut Window, cx: &mut App) {
    Theme::sync_system_appearance(Some(window), cx);
    let dark = Theme::global(cx).mode.is_dark();

    Theme::update(cx, |theme| {
        if dark {
            theme.background = rgb(0x20201f).into();
            theme.foreground = rgb(0xeceae6).into();
            theme.muted_foreground = rgb(0x85817a).into();
            theme.caret = rgb(0xeceae6).into();
        } else {
            theme.background = rgb(0xffffff).into();
            theme.foreground = rgb(0x202633).into();
            theme.muted_foreground = rgb(0x9099a8).into();
            theme.caret = rgb(0x202633).into();
        }
    });
}

fn spawn_toggle_listener(
    cx: &mut App,
    opening: Task<Result<(AnyWindowHandle, Entity<Launcher>)>>,
    rx: mpsc::Receiver<()>,
) {
    cx.spawn(async move |cx| {
        let Ok((window_handle, _launcher)) = opening.await else {
            return;
        };

        let mut visible = true;

        loop {
            let mut pending_toggle = false;

            while rx.try_recv().is_ok() {
                pending_toggle = true;
            }

            if pending_toggle {
                visible = !visible;
                cx.update(|cx| {
                    set_launcher_visible(cx, window_handle, visible);
                });
            }

            cx.background_executor().timer(POLL_INTERVAL).await;
        }
    })
    .detach();
}

fn set_launcher_visible(cx: &mut App, window_handle: AnyWindowHandle, visible: bool) {
    #[cfg(not(target_os = "windows"))]
    if visible {
        cx.activate(true);
    } else {
        cx.hide();
    }

    let _ = window_handle.update(cx, |_, window, _| {
        #[cfg(target_os = "windows")]
        set_window_visibility(window, visible);

        if visible {
            window.activate_window();
        }
    });
}

#[cfg(target_os = "windows")]
fn set_window_visibility(window: &Window, visible: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOW, ShowWindowAsync};

    let hwnd = HasWindowHandle::window_handle(window)
        .ok()
        .and_then(|handle| match handle.as_raw() {
            RawWindowHandle::Win32(win32) => Some(win32.hwnd.get() as _),
            _ => None,
        });

    if let Some(hwnd) = hwnd {
        // SAFETY: hwnd comes from the live GPUI window
        unsafe {
            ShowWindowAsync(hwnd, if visible { SW_SHOW } else { SW_HIDE });
        }
    }
}

/// Places the launcher centered horizontally and 1/3 from the top of the screen
fn window_bounds(window_size: Size<Pixels>, cx: &App) -> Bounds<Pixels> {
    cx.primary_display()
        .map(|display| {
            let visible = display.visible_bounds();
            let origin = point(
                visible.origin.x + (visible.size.width - window_size.width) * 0.5,
                visible.origin.y + (visible.size.height - window_size.height) / 3.0,
            );

            Bounds::new(origin, window_size)
        })
        // Fallback: place window at top-left when display info is unavailable
        .unwrap_or_else(|| Bounds::new(point(px(0.), px(0.)), window_size))
}
