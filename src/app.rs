//! Window, hotkey and visibility management for the launcher

use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyWindowHandle, App, Bounds, Entity, Pixels, Result, Size, Task, Window, WindowBounds,
    WindowKind, WindowOptions, application, assets, init, open_window, point, px, size,
};

use std::sync::Arc;

use crate::error::AppError;
use crate::layout::{ROW_HEIGHT, WINDOW_WIDTH};
use crate::ui::launcher::Launcher;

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
    ClearCache,
    ClearFrecency,
    ClearLogs,
    Quit,
}

/// Starts the launcher application
pub fn run() {
    // A second launch only asks the running instance to show itself
    let Some(instance) = crate::single_instance::acquire() else {
        return;
    };
    crate::autostart::ensure_enabled();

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
            watched.store(Arc::new(loaded.config));
            if hotkey_changed {
                match watched.load().hotkey.show.parse::<HotKey>() {
                    Ok(hotkey) => watcher_hotkeys.send(hotkey),
                    Err(err) => tracing::error!(%err, "invalid hotkey in the reloaded config"),
                }
            }
            if watcher_signals
                .try_send(LauncherSignal::ConfigChanged)
                .is_err()
            {
                tracing::debug!("launcher is not accepting config updates");
            }
        });
    }

    let show_signals = signals.clone();
    instance.spawn_show_waiter(move || {
        let _ = show_signals.try_send(LauncherSignal::Show);
    });

    // The tray speaks its own command type; bridge it into the signal channel
    let (tray_commands, tray_rx) = async_channel::unbounded();
    crate::tray::spawn(tray_commands);
    let bridge_hotkeys = hotkey_updater.clone();
    std::thread::spawn(move || {
        while let Ok(command) = tray_rx.recv_blocking() {
            if command == crate::tray::TrayCommand::Resume {
                // Hotkeys can be lost across sleep, so register again
                bridge_hotkeys.re_register();
                continue;
            }
            let signal = match command {
                crate::tray::TrayCommand::Show => LauncherSignal::Show,
                crate::tray::TrayCommand::OpenConfig => LauncherSignal::OpenConfig,
                crate::tray::TrayCommand::OpenData => LauncherSignal::OpenData,
                crate::tray::TrayCommand::ViewLogs => LauncherSignal::ViewLogs,
                crate::tray::TrayCommand::RebuildIndex => LauncherSignal::RebuildIndex,
                crate::tray::TrayCommand::ClearCache => LauncherSignal::ClearCache,
                crate::tray::TrayCommand::ClearFrecency => LauncherSignal::ClearFrecency,
                crate::tray::TrayCommand::ClearLogs => LauncherSignal::ClearLogs,
                crate::tray::TrayCommand::Resume => continue,
                crate::tray::TrayCommand::Quit => LauncherSignal::Quit,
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

/// `WM_APP + 2`: posted to the hotkey thread when a new hotkey is queued
#[cfg(target_os = "windows")]
const WM_RELOAD_HOTKEY: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 2;

/// Work item for the hotkey thread
enum HotkeyUpdate {
    Set(HotKey),
    /// Register the current hotkey again (after sleep/resume)
    ReRegister,
}

/// Hands new hotkeys to the message-loop thread
#[derive(Clone)]
struct HotkeyUpdater {
    thread_id: Arc<std::sync::OnceLock<u32>>,
    updates: async_channel::Sender<HotkeyUpdate>,
}

impl HotkeyUpdater {
    fn send(&self, hotkey: HotKey) {
        self.post(HotkeyUpdate::Set(hotkey));
    }

    fn re_register(&self) {
        self.post(HotkeyUpdate::ReRegister);
    }

    fn post(&self, update: HotkeyUpdate) {
        // Blocking is fine from the background callers, and a dropped update
        // would silently lose a hotkey change
        if let Err(err) = self.updates.send_blocking(update) {
            tracing::debug!(?err, "hotkey thread is not accepting updates");
            return;
        }
        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::PostThreadMessageW;

            let Some(&thread_id) = self.thread_id.get() else {
                return;
            };
            // SAFETY: posts a message to a thread queue; no pointers are involved
            if unsafe { PostThreadMessageW(thread_id, WM_RELOAD_HOTKEY, 0, 0) } == 0 {
                tracing::warn!(
                    error = %std::io::Error::last_os_error(),
                    "failed to wake the hotkey thread"
                );
            }
        }
        #[cfg(not(target_os = "windows"))]
        let _ = &self.thread_id;
    }
}

fn spawn_hotkey_listener(
    hotkey: HotKey,
    signals: async_channel::Sender<LauncherSignal>,
    updates: async_channel::Receiver<HotkeyUpdate>,
    thread_id: Arc<std::sync::OnceLock<u32>>,
) {
    std::thread::spawn(move || {
        let manager = match GlobalHotKeyManager::new() {
            Ok(manager) => manager,
            Err(err) => {
                let err = AppError::Hotkey(err.to_string());
                tracing::error!(%err, "failed to initialize the global hotkey manager");
                return;
            }
        };

        if let Err(err) = manager.register(hotkey) {
            let err = AppError::Hotkey(err.to_string());
            tracing::error!(%err, "failed to register the configured hotkey");
            return;
        }

        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::System::Threading::GetCurrentThreadId;

            // SAFETY: returns the calling thread id; no pointers are involved
            let _ = thread_id.set(unsafe { GetCurrentThreadId() });
        }
        #[cfg(not(target_os = "windows"))]
        let _ = &thread_id;

        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state != HotKeyState::Pressed {
                return;
            }
            match signals.try_send(LauncherSignal::Toggle) {
                Ok(()) => {}
                // A pending press already covers this one
                Err(async_channel::TrySendError::Full(_)) => {}
                Err(async_channel::TrySendError::Closed(_)) => {
                    tracing::debug!("launcher closed the hotkey channel");
                }
            }
        }));

        // RegisterHotKey delivers WM_HOTKEY to this thread's queue, so a
        // blocking message loop is enough - no polling
        run_message_loop(manager, hotkey, updates);
    });
}

#[cfg(target_os = "windows")]
fn run_message_loop(
    manager: GlobalHotKeyManager,
    mut hotkey: HotKey,
    updates: async_channel::Receiver<HotkeyUpdate>,
) {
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
        if msg.hwnd.is_null() && msg.message == WM_RELOAD_HOTKEY {
            while let Ok(update) = updates.try_recv() {
                match update {
                    HotkeyUpdate::Set(next) => {
                        if next == hotkey {
                            continue;
                        }
                        if let Err(err) = manager.unregister(hotkey) {
                            tracing::warn!(%err, "failed to unregister the old hotkey");
                        }
                        match manager.register(next) {
                            Ok(()) => hotkey = next,
                            Err(err) => {
                                tracing::error!(%err, "failed to register the new hotkey");
                                if let Err(err) = manager.register(hotkey) {
                                    tracing::error!(%err, "failed to restore the old hotkey");
                                }
                            }
                        }
                    }
                    HotkeyUpdate::ReRegister => {
                        // Registration can be lost across sleep/resume
                        if let Err(err) = manager.unregister(hotkey) {
                            tracing::warn!(%err, "failed to unregister the hotkey");
                        }
                        if let Err(err) = manager.register(hotkey) {
                            tracing::error!(%err, "failed to re-register the hotkey");
                        }
                    }
                }
            }
            continue;
        }
        // SAFETY: msg was filled by GetMessageW
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn run_message_loop(
    _manager: GlobalHotKeyManager,
    _hotkey: HotKey,
    _updates: async_channel::Receiver<HotkeyUpdate>,
) {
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
            // Keep the launcher out of the taskbar and Alt+Tab
            #[cfg(target_os = "windows")]
            make_tool_window(window);

            let preference = config.load().ui.theme;
            crate::theme::apply(window, cx, preference);
            window
                .observe_window_appearance(move |window, cx| {
                    crate::theme::apply(window, cx, preference);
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
                            crate::theme::apply(window, cx, preference);
                            launcher.update(cx, |launcher, cx| launcher.on_config_changed(cx));
                        }) {
                            tracing::error!(?err, "failed to apply the reloaded config");
                        }
                    });
                }
                LauncherSignal::OpenConfig => match crate::config::config_path() {
                    Some(path) => crate::ui::launcher::open_path(&path.to_string_lossy()),
                    None => tracing::error!("no configuration path available"),
                },
                LauncherSignal::OpenData => open_folder(&data_directory()),
                LauncherSignal::ViewLogs => open_folder(&crate::logging::log_directory()),
                LauncherSignal::RebuildIndex => {
                    cx.update(|cx| {
                        launcher.update(cx, |launcher, cx| launcher.request_rescan(cx));
                    });
                }
                LauncherSignal::ClearCache => match crate::cache::clear() {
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
                    cx.update(|cx| cx.quit());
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
    let mut files = entries
        .flatten()
        .filter(|entry| entry.path().is_file())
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

/// Application data directory (`%LOCALAPPDATA%\discover`)
fn data_directory() -> std::path::PathBuf {
    crate::identity::local_data_dir().unwrap_or_else(std::env::temp_dir)
}

fn open_folder(directory: &std::path::Path) {
    let command = if cfg!(target_os = "windows") {
        std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
            .join("explorer.exe")
    } else {
        std::path::PathBuf::from("xdg-open")
    };
    if let Err(err) = std::process::Command::new(command).arg(directory).spawn() {
        tracing::error!(%err, path = %directory.display(), "failed to open the folder");
    }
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
fn make_tool_window(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, SetWindowLongPtrW, WS_EX_TOOLWINDOW,
    };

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
        tracing::error!(err = %AppError::WindowHandle, "cannot set the tool window style");
        return;
    };

    // SAFETY: hwnd is the live GPUI window and this runs on the UI thread
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_TOOLWINDOW as isize);
    }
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

/// Places the launcher centred horizontally and 1/3 from the top of the
/// monitor under the cursor, falling back to the primary display
fn window_bounds(window_size: Size<Pixels>, cx: &App) -> Bounds<Pixels> {
    display_under_cursor(cx)
        .or_else(|| cx.primary_display())
        .map_or_else(
            // Fallback: place window at top-left when display info is unavailable
            || Bounds::new(point(px(0.), px(0.)), window_size),
            |display| {
                let visible = display.visible_bounds();
                let origin = point(
                    visible.origin.x + (visible.size.width - window_size.width) * 0.5,
                    visible.origin.y + (visible.size.height - window_size.height) / 3.0,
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
