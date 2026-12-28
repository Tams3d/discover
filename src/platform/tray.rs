//! System tray icon and menu
//!
//! The tray owns a hidden top-level window on its own thread. Left click shows
//! the launcher, right click opens a themed menu. Menu picks are forwarded as
//! [`TrayCommand`] values; the launcher decides what to do

/// Actions the tray offers
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrayCommand {
    Show,
    OpenConfig,
    OpenData,
    ViewLogs,
    RebuildIndex,
    ToggleAutostart,
    /// The machine resumed from sleep
    Resume,
    ClearCache,
    ClearFrecency,
    ClearLogs,
    Quit,
}

#[cfg(target_os = "windows")]
mod imp {
    use std::sync::OnceLock;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
        DispatchMessageW, GetCursorPos, GetMessageW, HMENU, IDI_APPLICATION, LoadIconW, MF_CHECKED,
        MF_SEPARATOR, MF_STRING, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PostMessageW,
        PostQuitMessage, RegisterClassW, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD,
        TrackPopupMenu, TranslateMessage, WM_APP, WM_DESTROY, WM_LBUTTONUP, WM_NULL,
        WM_POWERBROADCAST, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
    };

    use super::TrayCommand;

    const WM_TRAY: u32 = WM_APP + 1;
    const ICON_ID: u32 = 1;
    // Resource ID of the icon embedded by build.rs
    const APP_ICON: windows_sys::core::PCWSTR = 1 as _;

    /// Menu entries in display order. Development builds get extra tools
    fn menu_items() -> Vec<(&'static str, TrayCommand)> {
        let mut items = vec![
            ("Show launcher", TrayCommand::Show),
            ("Open config file", TrayCommand::OpenConfig),
            ("Open data folder", TrayCommand::OpenData),
            ("View logs", TrayCommand::ViewLogs),
            ("Rebuild index", TrayCommand::RebuildIndex),
            ("Start with Windows", TrayCommand::ToggleAutostart),
        ];
        if cfg!(debug_assertions) {
            items.push(("Clear index cache", TrayCommand::ClearCache));
            items.push(("Clear frecency", TrayCommand::ClearFrecency));
            items.push(("Clear old logs", TrayCommand::ClearLogs));
        }
        items.push(("Quit", TrayCommand::Quit));
        items
    }

    static COMMANDS: OnceLock<async_channel::Sender<TrayCommand>> = OnceLock::new();

    /// Starts the tray icon on its own message-loop thread
    pub fn spawn(commands: async_channel::Sender<TrayCommand>) {
        if COMMANDS.set(commands).is_err() {
            tracing::debug!("tray already running");
            return;
        }
        std::thread::spawn(run);
    }

    fn run() {
        let class_name = wide(&format!("{}TrayWindow", crate::identity::APP_NAME));
        let window_name = wide(crate::identity::APP_NAME);
        // SAFETY: a null request returns the handle of the running executable
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        let class = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        // SAFETY: class is fully initialised and the name outlives the call
        if unsafe { RegisterClassW(&class) } == 0 {
            tracing::error!(
                error = %std::io::Error::last_os_error(),
                "failed to register the tray window class"
            );
            return;
        }

        // SAFETY: the class is registered; the window is never shown
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                window_name.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            tracing::error!(
                error = %std::io::Error::last_os_error(),
                "failed to create the tray window"
            );
            return;
        }

        add_icon(hwnd);

        // SAFETY: zeroed MSG is valid for the Win32 message APIs
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        loop {
            // SAFETY: blocks on this thread's message queue and fills msg
            let result = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
            if result == -1 {
                tracing::error!(
                    error = %std::io::Error::last_os_error(),
                    "tray message loop failed"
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
        // WM_DESTROY may never arrive if GetMessageW fails; make sure the
        // icon does not linger as a ghost in the notification area
        remove_icon(hwnd);
    }

    fn add_icon(hwnd: HWND) {
        // SAFETY: a null request returns the handle of the running executable
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        // SAFETY: resource id 1 is the application icon embedded at build time
        let icon = unsafe { LoadIconW(instance, APP_ICON) };
        let icon = if icon.is_null() {
            // SAFETY: loads the shared system icon; a null instance is documented
            unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) }
        } else {
            icon
        };
        let data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: icon,
            szTip: tip(crate::identity::APP_NAME),
            ..Default::default()
        };
        // SAFETY: data is fully initialised and hwnd is a valid window
        if unsafe { Shell_NotifyIconW(NIM_ADD, &data) } == 0 {
            tracing::error!("failed to add the tray icon");
        }
    }

    fn remove_icon(hwnd: HWND) {
        let data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: ICON_ID,
            ..Default::default()
        };
        // SAFETY: data is fully initialised and hwnd is a valid window
        if unsafe { Shell_NotifyIconW(NIM_DELETE, &data) } == 0 {
            tracing::debug!("failed to remove the tray icon");
        }
    }

    struct MenuGuard(HMENU);

    impl Drop for MenuGuard {
        fn drop(&mut self) {
            if self.0.is_null() {
                return;
            }
            // SAFETY: the guard owns the non-null menu and destroys it exactly once
            unsafe {
                DestroyMenu(self.0);
            }
        }
    }

    fn forward(command: TrayCommand) {
        let Some(commands) = COMMANDS.get() else {
            return;
        };
        if commands.try_send(command).is_err() {
            tracing::debug!("launcher closed the tray channel");
        }
    }

    fn show_menu(hwnd: HWND) {
        // SAFETY: creates an empty popup menu owned by this thread
        let menu = MenuGuard(unsafe { CreatePopupMenu() });
        if menu.0.is_null() {
            tracing::error!("failed to create the tray menu");
            return;
        }
        let items = menu_items();
        for (position, (label, _)) in items.iter().enumerate() {
            let checked =
                *label == "Start with Windows" && crate::platform::autostart::is_enabled();
            // Separator before the last item (Quit)
            if position + 1 == items.len() {
                // SAFETY: menu is valid; a separator needs no text
                if unsafe { AppendMenuW(menu.0, MF_SEPARATOR, 0, std::ptr::null()) } == 0 {
                    tracing::error!("failed to add the tray menu separator");
                    return;
                }
            }
            let label = wide(label);
            let id = u32::try_from(position + 1).expect("menu id fits in u32");
            let flags = MF_STRING | if checked { MF_CHECKED } else { 0 };
            // SAFETY: menu is valid and label is NUL-terminated UTF-16
            if unsafe { AppendMenuW(menu.0, flags, id as usize, label.as_ptr()) } == 0 {
                tracing::error!("failed to add a tray menu entry");
                return;
            }
        }

        let mut point = POINT { x: 0, y: 0 };
        // SAFETY: point is a valid out pointer for the cursor position
        if unsafe { GetCursorPos(&mut point) } == 0 {
            return;
        }

        // SAFETY: menu is valid, hwnd is our tray window, and TPM_RETURNCMD
        // makes the call return the picked id instead of posting WM_COMMAND
        let picked = unsafe {
            // The menu only dismisses itself when the owner is foreground
            SetForegroundWindow(hwnd);
            let picked = TrackPopupMenu(
                menu.0,
                TPM_RETURNCMD | TPM_NONOTIFY,
                point.x,
                point.y,
                0,
                hwnd,
                std::ptr::null(),
            );
            PostMessageW(hwnd, WM_NULL, 0, 0);
            picked
        };
        drop(menu);

        // A failed or cancelled popup returns zero or a negative value
        let Some(index) = usize::try_from(picked)
            .ok()
            .and_then(|picked| picked.checked_sub(1))
        else {
            return;
        };
        if let Some((_, command)) = items.get(index) {
            forward(*command);
        }
    }

    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            WM_TRAY => {
                match lparam as u32 {
                    // Left click behaves like Discord's tray: show the app
                    WM_LBUTTONUP => forward(TrayCommand::Show),
                    WM_RBUTTONUP => show_menu(hwnd),
                    _ => {}
                }
                0
            }
            WM_POWERBROADCAST => {
                // Hotkeys can be lost across sleep; the launcher re-registers
                if wparam == PBT_APMRESUMEAUTOMATIC as usize
                    || wparam == PBT_APMRESUMESUSPEND as usize
                {
                    forward(TrayCommand::Resume);
                }
                1
            }
            WM_DESTROY => {
                remove_icon(hwnd);
                // SAFETY: ends this thread's message loop
                unsafe { PostQuitMessage(0) };
                0
            }
            // SAFETY: forwards unhandled messages to the default procedure
            _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        }
    }

    fn tip(text: &str) -> [u16; 128] {
        let mut tip = [0u16; 128];
        for (slot, unit) in tip.iter_mut().zip(text.encode_utf16()) {
            *slot = unit;
        }
        tip
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(Some(0)).collect()
    }
}

#[cfg(target_os = "windows")]
pub use imp::spawn;

#[cfg(not(target_os = "windows"))]
pub fn spawn(_commands: async_channel::Sender<TrayCommand>) {}
