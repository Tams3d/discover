//! Global hotkey thread
//!
//! Owns the hotkey manager on a dedicated thread with a blocking message
//! loop, and forwards presses and re-registration requests as signals

use std::sync::Arc;

use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};

use super::LauncherSignal;
use crate::error::AppError;

/// `WM_APP + 2`: posted to the hotkey thread when a new hotkey is queued
#[cfg(target_os = "windows")]
const WM_RELOAD_HOTKEY: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 2;

/// Work item for the hotkey thread
pub(super) enum HotkeyUpdate {
    Set(HotKey),
    /// Register the current hotkey again (after sleep/resume)
    ReRegister,
}

/// Hands new hotkeys to the message-loop thread
#[derive(Clone)]
pub(super) struct HotkeyUpdater {
    pub(super) thread_id: Arc<std::sync::OnceLock<u32>>,
    pub(super) updates: async_channel::Sender<HotkeyUpdate>,
}

impl HotkeyUpdater {
    pub(super) fn send(&self, hotkey: HotKey) {
        self.post(HotkeyUpdate::Set(hotkey));
    }

    pub(super) fn re_register(&self) {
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

pub(super) fn spawn_hotkey_listener(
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
