//! Window, hotkey and visibility management for the launcher

mod hotkey;

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyWindowHandle, App, Bounds, Entity, Pixels, Result, Size, Task, Window, WindowBounds,
    WindowKind, WindowOptions, application, assets, init, open_window, point, px, size,
};
use hotkey::{HotkeyUpdater, spawn_hotkey_listener};

use std::sync::Arc;

use crate::error::AppError;
use crate::ui::launcher::Launcher;
use crate::ui::layout::{ROW_HEIGHT, WINDOW_WIDTH};

/// Events that drive the launcher window
#[derive(Clone, Copy, Debug)]
enum LauncherSignal {
    Toggle,
    Show,
    ConfigChanged,
    OpenConfig,
    OpenData,
    ViewLogs,
    RebuildIndex,
    ToggleAutostart,
    ClearCache,
    ClearFrecency,
    ClearLogs,
    Quit,
}

/// Starts the launcher application
pub fn run() {
    // A second launch only asks the running instance to show itself
    let Some(instance) = crate::platform::single_instance::acquire() else {
        return;
    };

    let loaded = crate::config::load();
    if let Some(problem) = &loaded.problem {
        tracing::error!("{problem}");
        show_message(problem);
    }
    let config = crate::config::shared(loaded.config);

    let hotkey = match config.load().hotkey.show.parse::<HotKey>() {
        Ok(hotkey) => hotkey,
        Err(err) => {
            tracing::error!(
                %err,
                hotkey = %config.load().hotkey.show,
                "invalid hotkey; using Ctrl+Space"
            );
            show_message(&format!(
                "Invalid hotkey \"{}\": {err}. Using Ctrl+Space.",
                config.load().hotkey.show
            ));
            HotKey::new(Some(Modifiers::CONTROL), Code::Space)
        }
    };

    let (signals, incoming) = async_channel::bounded(8);

    let thread_id = Arc::new(std::sync::OnceLock::new());
    let (hotkey_updates, hotkey_requests) = async_channel::bounded(4);
    let hotkey_updater = HotkeyUpdater {
        thread_id: Arc::clone(&thread_id),
        updates: hotkey_updates,
    };
    spawn_hotkey_listener(hotkey, signals.clone(), hotkey_requests, thread_id);

    // Reload config.json live: theme and search settings apply immediately,
    // an index change rebuilds the index and a hotkey change re-registers it
    if let Some(path) = crate::config::config_path() {
        let watched = Arc::clone(&config);
        let watcher_signals = signals.clone();
        let watcher_hotkeys = hotkey_updater.clone();
        crate::watcher::spawn_file(path, move || {
            let loaded = crate::config::load();
            if let Some(problem) = &loaded.problem {
                tracing::error!("{problem}");
                return;
            }
            let previous = watched.load_full();
            if previous.as_ref() == &loaded.config {
                return;
            }
            let hotkey_changed = previous.hotkey != loaded.config.hotkey;
            let parsed_hotkey = if hotkey_changed {
                match loaded.config.hotkey.show.parse::<HotKey>() {
                    Ok(hotkey) => Some(hotkey),
                    Err(err) => {
                        tracing::error!(
                            %err,
                            hotkey = %loaded.config.hotkey.show,
                            "invalid hotkey in the reloaded config; ignoring the reload"
                        );
                        return;
                    }
                }
            } else {
                None
            };
            watched.store(Arc::new(loaded.config));
            if let Some(hotkey) = parsed_hotkey {
                watcher_hotkeys.send(hotkey);
            }
            // Blocking is fine on the watcher thread; a dropped reload would
            // leave the running launcher on stale settings
            if watcher_signals
                .send_blocking(LauncherSignal::ConfigChanged)
                .is_err()
            {
                tracing::debug!("launcher closed the config signal channel");
            }
        });
    }

    let show_signals = signals.clone();
    instance.spawn_show_waiter(move || {
        let _ = show_signals.send_blocking(LauncherSignal::Show);
    });

    // The tray speaks its own command type; bridge it into the signal channel
    let (tray_commands, tray_rx) = async_channel::unbounded();
    crate::platform::tray::spawn(tray_commands);
    let bridge_hotkeys = hotkey_updater.clone();
    std::thread::spawn(move || {
        while let Ok(command) = tray_rx.recv_blocking() {
            if command == crate::platform::tray::TrayCommand::Resume {
                // Hotkeys can be lost across sleep, so register again
                bridge_hotkeys.re_register();
                continue;
            }
            let signal = match command {
                crate::platform::tray::TrayCommand::Show => LauncherSignal::Show,
                crate::platform::tray::TrayCommand::OpenConfig => LauncherSignal::OpenConfig,
                crate::platform::tray::TrayCommand::OpenData => LauncherSignal::OpenData,
                crate::platform::tray::TrayCommand::ViewLogs => LauncherSignal::ViewLogs,
                crate::platform::tray::TrayCommand::RebuildIndex => LauncherSignal::RebuildIndex,
                crate::platform::tray::TrayCommand::ToggleAutostart => {
                    LauncherSignal::ToggleAutostart
                }
                crate::platform::tray::TrayCommand::ClearCache => LauncherSignal::ClearCache,
                crate::platform::tray::TrayCommand::ClearFrecency => LauncherSignal::ClearFrecency,
                crate::platform::tray::TrayCommand::ClearLogs => LauncherSignal::ClearLogs,
                crate::platform::tray::TrayCommand::Resume => continue,
                crate::platform::tray::TrayCommand::Quit => LauncherSignal::Quit,
            };
            if signals.send_blocking(signal).is_err() {
                break;
            }
        }
    });

    application().with_assets(assets::Assets).run(move |cx| {
        init(cx);

        let opening = open_launcher_window(cx, Arc::clone(&config));
        spawn_toggle_listener(cx, opening, incoming, config);
    });
}

/// Surfaces a startup problem to the user (a modal box on Windows)
#[cfg(target_os = "windows")]
fn show_message(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MessageBoxW};

    let title: Vec<u16> = format!("{}\0", crate::identity::APP_NAME)
        .encode_utf16()
        .collect();
    let text: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    // SAFETY: both strings are NUL-terminated UTF-16 and a null owner is allowed
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONWARNING,
        );
    }
}

#[cfg(not(target_os = "windows"))]
fn show_message(text: &str) {
    tracing::error!("{text}");
}

fn open_launcher_window(
    cx: &mut App,
    config: crate::config::Shared,
) -> Task<Result<(AnyWindowHandle, Entity<Launcher>)>> {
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
            // Keep the launcher out of the taskbar and Alt+Tab, and give it
            // Windows 11's rounded top-level corners
            #[cfg(target_os = "windows")]
            {
                make_tool_window(window);
                round_window_corners(window);
            }

            crate::ui::theme::apply(window, cx, config.load().ui.theme);
            // Read the preference when the appearance changes, so a reloaded
            // config is honoured instead of the startup value
            let theme_config = std::sync::Arc::clone(&config);
            window
                .observe_window_appearance(move |window, cx| {
                    crate::ui::theme::apply(window, cx, theme_config.load().ui.theme);
                })
                .detach();

            cx.new(|cx| Launcher::new(window, cx, config))
        },
    )
}

fn spawn_toggle_listener(
    cx: &mut App,
    opening: Task<Result<(AnyWindowHandle, Entity<Launcher>)>>,
    rx: async_channel::Receiver<LauncherSignal>,
    config: crate::config::Shared,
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

        while let Ok(signal) = rx.recv().await {
            match signal {
                LauncherSignal::Toggle => {
                    cx.update(|cx| {
                        let visible = launcher.update(cx, |launcher, _| launcher.toggle_visible());
                        set_launcher_visible(cx, window_handle, &launcher, visible);
                    });
                }
                LauncherSignal::Show => {
                    cx.update(|cx| set_launcher_visible(cx, window_handle, &launcher, true));
                }
                LauncherSignal::ConfigChanged => {
                    cx.update(|cx| {
                        if let Err(err) = window_handle.update(cx, |_, window, cx| {
                            let preference = config.load().ui.theme;
                            crate::ui::theme::apply(window, cx, preference);
                            launcher.update(cx, |launcher, cx| launcher.on_config_changed(cx));
                        }) {
                            tracing::error!(?err, "failed to apply the reloaded config");
                        }
                    });
                }
                LauncherSignal::OpenConfig => match crate::config::config_path() {
                    Some(path) => crate::ui::launcher::open_path(path.as_os_str()),
                    None => tracing::error!("no configuration path available"),
                },
                LauncherSignal::OpenData => crate::ui::launcher::open_folder(&data_directory()),
                LauncherSignal::ViewLogs => {
                    crate::ui::launcher::open_folder(&crate::logging::log_directory())
                }
                LauncherSignal::RebuildIndex => {
                    cx.update(|cx| {
                        launcher.update(cx, |launcher, cx| launcher.request_rescan(cx));
                    });
                }
                LauncherSignal::ToggleAutostart => {
                    crate::platform::autostart::set(!crate::platform::autostart::is_enabled());
                }
                LauncherSignal::ClearCache => match crate::index::cache::clear() {
                    Ok(()) => tracing::info!("index cache cleared"),
                    Err(err) => tracing::error!(%err, "failed to clear the index cache"),
                },
                LauncherSignal::ClearLogs => clear_old_logs(),
                LauncherSignal::ClearFrecency => {
                    match crate::providers::frecency::clear_store() {
                        Ok(()) => tracing::info!("frecency store cleared"),
                        Err(err) => tracing::error!(%err, "failed to clear the frecency store"),
                    }
                    // The running launcher keeps using the old ranking otherwise
                    cx.update(|cx| {
                        launcher.update(cx, |launcher, cx| launcher.clear_frecency(cx));
                    });
                }
                LauncherSignal::Quit => {
                    cx.update(|cx| {
                        launcher.update(cx, |launcher, _| launcher.persist_index());
                        cx.quit();
                    });
                    break;
                }
            }
        }
    })
    .detach();
}

/// Deletes rotated logs, keeping the file the appender is writing to
fn clear_old_logs() {
    let directory = crate::logging::log_directory();
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::error!(%err, path = %directory.display(), "failed to read the log directory");
            return;
        }
    };
    // Only rotated daily logs are candidates; panic.log and unrelated files
    // in the directory are left alone
    let mut files = entries
        .flatten()
        .filter(|entry| entry.path().is_file())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(crate::identity::LOG_PREFIX)
        })
        .collect::<Vec<_>>();
    // The newest file is the one currently held open
    files.sort_by_key(|entry| entry.metadata().and_then(|meta| meta.modified()).ok());

    let mut removed = 0usize;
    for entry in files.iter().rev().skip(1) {
        match std::fs::remove_file(entry.path()) {
            Ok(()) => removed += 1,
            Err(err) => {
                tracing::error!(%err, path = %entry.path().display(), "failed to remove a log file");
            }
        }
    }
    tracing::info!(removed, "cleared old log files");
}

/// Application data directory (`%LOCALAPPDATA%\Discover`)
fn data_directory() -> std::path::PathBuf {
    crate::identity::local_data_dir().unwrap_or_else(std::env::temp_dir)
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
        if visible {
            #[cfg(target_os = "windows")]
            position_under_cursor(window, cx);
        }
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

/// Raw window handle of a GPUI window
#[cfg(target_os = "windows")]
fn window_hwnd(window: &Window) -> Option<windows_sys::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    match HasWindowHandle::window_handle(window) {
        Ok(handle) => match handle.as_raw() {
            RawWindowHandle::Win32(win32) => Some(win32.hwnd.get() as _),
            _ => None,
        },
        Err(err) => {
            tracing::error!(?err, "failed to get the window handle");
            None
        }
    }
}

#[cfg(target_os = "windows")]
fn make_tool_window(window: &Window) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, SetWindowLongPtrW, WS_EX_TOOLWINDOW,
    };

    let Some(hwnd) = window_hwnd(window) else {
        tracing::error!(err = %AppError::WindowHandle, "cannot set the tool window style");
        return;
    };

    // SAFETY: hwnd is the live GPUI window and this runs on the UI thread
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_TOOLWINDOW as isize);
    }
}

/// Gives the borderless launcher Windows 11's 8px top-level rounding
#[cfg(target_os = "windows")]
fn round_window_corners(window: &Window) {
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };

    let Some(hwnd) = window_hwnd(window) else {
        tracing::error!(err = %AppError::WindowHandle, "cannot round the window");
        return;
    };
    let preference: i32 = DWMWCP_ROUND;
    // SAFETY: hwnd is the live GPUI window and the buffer is a valid i32
    let result = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &preference as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        )
    };
    if result != 0 {
        tracing::debug!(result, "DWM rounded corners unavailable");
    }
}

#[cfg(target_os = "windows")]
fn set_window_visibility(window: &Window, visible: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOW, ShowWindowAsync};

    let Some(hwnd) = window_hwnd(window) else {
        tracing::error!(err = %AppError::WindowHandle, "cannot change window visibility");
        return;
    };

    // SAFETY: hwnd comes from the live GPUI window
    unsafe {
        ShowWindowAsync(hwnd, if visible { SW_SHOW } else { SW_HIDE });
    }
}

/// Fraction of spare width used to centre the launcher horizontally
const LAUNCHER_HORIZONTAL_FRACTION: f32 = 0.5;
/// Fraction of spare height used to place the launcher from the top
const LAUNCHER_VERTICAL_FRACTION: f32 = 1.0 / 3.0;
/// Scale used when GPUI has no display matching the cursor monitor
const FALLBACK_DISPLAY_SCALE: f32 = 1.0;

/// Moves the launcher to the monitor under the cursor before showing it
///
/// GPUI has no window-position API, so this uses the raw Win32 handle to keep
/// the initial placement and every later show on the same monitor rules. The
/// search bar is the anchor: it is centred horizontally and its centre sits one
/// third down the available screen height, so results grow downwards without
/// shifting it between shows
#[cfg(target_os = "windows")]
fn position_under_cursor(window: &Window, cx: &App) {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetWindowRect, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    };

    let Some(hwnd) = window_hwnd(window) else {
        return;
    };
    let mut cursor = POINT { x: 0, y: 0 };
    // SAFETY: cursor is a valid out pointer for the cursor position
    if unsafe { GetCursorPos(&mut cursor) } == 0 {
        return;
    }
    // SAFETY: pure lookup of the monitor containing the point
    let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return;
    }
    // SAFETY: MONITORINFO is a plain C struct that accepts zeroed memory
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    // SAFETY: info is a valid MONITORINFO buffer with cbSize initialised
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return;
    }

    // The borderless GPUI window still has an invisible non-client frame, so
    // convert the search bar anchor from client coordinates to outer bounds
    let mut window_rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: window_rect is a valid out pointer for the window bounds
    if unsafe { GetWindowRect(hwnd, &mut window_rect) } == 0 {
        return;
    }
    let mut client_origin = POINT { x: 0, y: 0 };
    // SAFETY: client_origin is a valid point that receives the client origin
    if unsafe { ClientToScreen(hwnd, &mut client_origin) } == 0 {
        return;
    }

    let display = cx
        .displays()
        .into_iter()
        .find(|display| display.id() == gpui_kit::DisplayId::new(monitor as usize as u64));
    let scale = display
        .map(|display| {
            let logical_width = display.bounds().size.width.as_f32();
            if logical_width > 0.0 {
                (info.rcMonitor.right - info.rcMonitor.left) as f32 / logical_width
            } else {
                FALLBACK_DISPLAY_SCALE
            }
        })
        .unwrap_or(FALLBACK_DISPLAY_SCALE);
    // Anchor placement to the search bar, not the expanded window, so result
    // resizing only grows the window downwards without shifting its top edge
    let anchor_width = WINDOW_WIDTH * scale;
    let work = info.rcWork;
    let work_width = (work.right - work.left) as f32;
    let work_height = (work.bottom - work.top) as f32;

    // The measured border is in the current monitor's pixels; scale it to the
    // target monitor so moving across mixed-DPI displays keeps the client anchor
    let current_scale = window.scale_factor();
    let offset_scale = if current_scale > 0.0 {
        scale / current_scale
    } else {
        FALLBACK_DISPLAY_SCALE
    };
    let border_left = ((client_origin.x - window_rect.left) as f32 * offset_scale).round() as i32;
    let border_top = ((client_origin.y - window_rect.top) as f32 * offset_scale).round() as i32;

    // Center the search bar horizontally on its client area, not the outer frame
    let content_x =
        work.left + ((work_width - anchor_width) * LAUNCHER_HORIZONTAL_FRACTION).round() as i32;
    // Centre the search bar itself one third down the available screen height
    let anchor_height = ROW_HEIGHT * scale;
    let content_y = (work.top as f32 + work_height * LAUNCHER_VERTICAL_FRACTION
        - anchor_height * 0.5)
        .round() as i32;
    let x = content_x - border_left;
    let y = content_y - border_top;

    // SAFETY: hwnd is the live GPUI window and only its position changes
    unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Initial bounds for the search bar, centred horizontally with its centre one
/// third down the available screen height on the monitor under the cursor,
/// falling back to the primary display
fn window_bounds(window_size: Size<Pixels>, cx: &App) -> Bounds<Pixels> {
    display_under_cursor(cx)
        .or_else(|| cx.primary_display())
        .map_or_else(
            // Fallback: place window at top-left when display info is unavailable
            || Bounds::new(point(px(0.), px(0.)), window_size),
            |display| {
                let visible = display.visible_bounds();
                let origin = point(
                    visible.origin.x
                        + (visible.size.width - window_size.width) * LAUNCHER_HORIZONTAL_FRACTION,
                    visible.origin.y + visible.size.height * LAUNCHER_VERTICAL_FRACTION
                        - window_size.height * 0.5,
                );

                Bounds::new(origin, window_size)
            },
        )
}

/// Finds the GPUI display whose monitor contains the mouse cursor
#[cfg(target_os = "windows")]
fn display_under_cursor(cx: &App) -> Option<std::rc::Rc<dyn gpui_kit::PlatformDisplay>> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let mut cursor = POINT { x: 0, y: 0 };
    // SAFETY: cursor is a valid out pointer for the cursor position
    if unsafe { GetCursorPos(&mut cursor) } == 0 {
        return None;
    }
    // SAFETY: pure lookup of the monitor containing the point
    let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return None;
    }
    // GPUI identifies displays by their monitor handle
    let id = gpui_kit::DisplayId::new(monitor as usize as u64);
    cx.displays().into_iter().find(|display| display.id() == id)
}

#[cfg(not(target_os = "windows"))]
fn display_under_cursor(cx: &App) -> Option<std::rc::Rc<dyn gpui_kit::PlatformDisplay>> {
    cx.primary_display()
}
