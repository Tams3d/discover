//! Window, hotkey and visibility management for the launcher

use crate::config::{ROW_HEIGHT, WINDOW_WIDTH};
use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyWindowHandle, App, Bounds, Entity, Pixels, Result, Size, Task, Window, WindowBounds,
    WindowKind, WindowOptions, application, assets, init, open_window, point, px, size,
};

use crate::error::AppError;
use crate::ui::launcher::Launcher;

/// Starts the launcher application
pub fn run() {
    crate::autostart::ensure_enabled();
    let rx = spawn_hotkey_listener();

    application().with_assets(assets::Assets).run(move |cx| {
        init(cx);

        let opening = open_launcher_window(cx);
        spawn_toggle_listener(cx, opening, rx);
    });
}

fn spawn_hotkey_listener() -> async_channel::Receiver<()> {
    let (tx, rx) = async_channel::bounded(1);

    std::thread::spawn(move || {
        let manager = match GlobalHotKeyManager::new() {
            Ok(manager) => manager,
            Err(err) => {
                let err = AppError::Hotkey(err.to_string());
                tracing::error!(%err, "failed to initialize the global hotkey manager");
                return;
            }
        };

        let hotkey = HotKey::new(Some(Modifiers::CONTROL), Code::Space);
        if let Err(err) = manager.register(hotkey) {
            let err = AppError::Hotkey(err.to_string());
            tracing::error!(%err, "failed to register the Ctrl+Space hotkey");
            return;
        }

        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state != HotKeyState::Pressed {
                return;
            }
            match tx.try_send(()) {
                Ok(()) => {}
                // A pending press already covers this one
                Err(async_channel::TrySendError::Full(())) => {}
                Err(async_channel::TrySendError::Closed(())) => {
                    tracing::debug!("launcher closed the hotkey channel");
                }
            }
        }));

        // RegisterHotKey delivers WM_HOTKEY to this thread's queue, so a
        // blocking message loop is enough - no polling
        run_message_loop();
    });

    rx
}

#[cfg(target_os = "windows")]
fn run_message_loop() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, MSG, TranslateMessage,
    };

    // SAFETY: zeroed MSG is valid for Win32 message APIs
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        // SAFETY: reads and dispatches queued messages on this thread's queue
        let result = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
        if result == -1 {
            tracing::error!(
                error = %std::io::Error::last_os_error(),
                "hotkey message loop failed"
            );
            break;
        }
        if result == 0 {
            break;
        }
        // SAFETY: msg was filled by GetMessageW
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn run_message_loop() {}

fn open_launcher_window(cx: &mut App) -> Task<Result<(AnyWindowHandle, Entity<Launcher>)>> {
    let window_size = size(px(WINDOW_WIDTH), px(ROW_HEIGHT));

    open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(window_bounds(window_size, cx))),
            titlebar: None,
            // Background launcher: the hotkey shows the window, nothing else does
            show: false,
            focus: false,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            ..Default::default()
        },
        cx,
        |window, cx| {
            crate::theme::apply(window, cx);
            window
                .observe_window_appearance(|window, cx| {
                    crate::theme::apply(window, cx);
                })
                .detach();

            cx.new(|cx| Launcher::new(window, cx))
        },
    )
}

fn spawn_toggle_listener(
    cx: &mut App,
    opening: Task<Result<(AnyWindowHandle, Entity<Launcher>)>>,
    rx: async_channel::Receiver<()>,
) {
    cx.spawn(async move |cx| {
        let (window_handle, launcher) = match opening.await {
            Ok(opened) => opened,
            Err(err) => {
                tracing::error!(?err, "failed to open the launcher window");
                return;
            }
        };

        cx.update(|cx| {
            set_launcher_visible(cx, window_handle, &launcher, false);
        });

        while rx.recv().await.is_ok() {
            cx.update(|cx| {
                let visible = launcher.update(cx, |launcher, _| launcher.toggle_visible());
                set_launcher_visible(cx, window_handle, &launcher, visible);
            });
        }
    })
    .detach();
}

fn set_launcher_visible(
    cx: &mut App,
    window_handle: AnyWindowHandle,
    launcher: &Entity<Launcher>,
    visible: bool,
) {
    launcher.update(cx, |launcher, _| launcher.set_visible(visible));

    if visible {
        cx.activate(true);
    } else {
        #[cfg(not(target_os = "windows"))]
        cx.hide();
    }

    if let Err(err) = window_handle.update(cx, |_, window, cx| {
        #[cfg(target_os = "windows")]
        set_window_visibility(window, visible);

        if visible {
            window.activate_window();
            launcher.update(cx, |launcher, cx| {
                launcher.focus_input(window, cx);
            });
        }
    }) {
        tracing::error!(?err, "failed to update the launcher window");
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn hide_window(window: &Window) {
    set_window_visibility(window, false);
}

#[cfg(target_os = "windows")]
fn set_window_visibility(window: &Window, visible: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOW, ShowWindowAsync};

    let hwnd = match HasWindowHandle::window_handle(window) {
        Ok(handle) => match handle.as_raw() {
            RawWindowHandle::Win32(win32) => Some(win32.hwnd.get() as _),
            _ => None,
        },
        Err(err) => {
            tracing::error!(?err, "failed to get the window handle");
            None
        }
    };

    let Some(hwnd) = hwnd else {
        tracing::error!(err = %AppError::WindowHandle, "cannot change window visibility");
        return;
    };

    // SAFETY: hwnd comes from the live GPUI window
    unsafe {
        ShowWindowAsync(hwnd, if visible { SW_SHOW } else { SW_HIDE });
    }
}

/// Places the launcher centred horizontally and 1/3 from the top of the screen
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
