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
        // Publish the thread id only after creating this thread's message
        // queue, so posted reload messages are never lost
        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::System::Threading::GetCurrentThreadId;
            use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW};

            // SAFETY: zeroed MSG is valid and a null window asks for this
            // thread's own message queue
            let mut msg: MSG = unsafe { std::mem::zeroed() };
            // SAFETY: forcing the queue into existence has no side effects
            let _ = unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) };
            // SAFETY: returns the calling thread id; no pointers are involved
            let _ = thread_id.set(unsafe { GetCurrentThreadId() });
        }
        #[cfg(not(target_os = "windows"))]
        let _ = &thread_id;

        let manager = match GlobalHotKeyManager::new() {
            Ok(manager) => manager,
            Err(err) => {
                let err = AppError::Hotkey(err.to_string());
                tracing::error!(%err, "failed to initialize the global hotkey manager");
                return;
            }
        };

        // A failed initial registration keeps the thread alive so later
        // config changes and periodic retries can register the hotkey
        let registered = match manager.register(hotkey) {
            Ok(()) => true,
            Err(err) => {
                let err = AppError::Hotkey(err.to_string());
                tracing::error!(%err, "failed to register the configured hotkey; will retry");
                false
            }
        };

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
        run_message_loop(manager, hotkey, registered, updates);
    });
}

#[cfg(target_os = "windows")]
fn run_message_loop(
    manager: GlobalHotKeyManager,
    mut hotkey: HotKey,
    mut registered: bool,
    updates: async_channel::Receiver<HotkeyUpdate>,
) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, KillTimer, MSG, SetTimer, TranslateMessage, WM_TIMER,
    };

    const HOTKEY_RETRY_MS: u32 = 30_000;

    let mut retry_timer = 0usize;
    let arm_retry = |timer: &mut usize| {
        if *timer == 0 {
            // SAFETY: a null window posts WM_TIMER to this thread's queue
            let id = unsafe { SetTimer(std::ptr::null_mut(), 0, HOTKEY_RETRY_MS, None) };
            if id != 0 {
                *timer = id;
            }
        }
    };
    let cancel_retry = |timer: &mut usize| {
        if *timer != 0 {
            // SAFETY: balances the SetTimer call that returned this id
            unsafe { KillTimer(std::ptr::null_mut(), *timer) };
            *timer = 0;
        }
    };

    process_updates(&manager, &mut hotkey, &mut registered, &updates);
    if !registered {
        arm_retry(&mut retry_timer);
    }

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
            process_updates(&manager, &mut hotkey, &mut registered, &updates);
            if registered {
                cancel_retry(&mut retry_timer);
            } else {
                arm_retry(&mut retry_timer);
            }
            continue;
        }
        if msg.hwnd.is_null() && msg.message == WM_TIMER {
            if !registered {
                match manager.register(hotkey) {
                    Ok(()) => {
                        registered = true;
                        cancel_retry(&mut retry_timer);
                    }
                    Err(err) => {
                        tracing::debug!(%err, "hotkey registration retry failed");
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
    cancel_retry(&mut retry_timer);
}

#[cfg(target_os = "windows")]
fn process_updates(
    manager: &GlobalHotKeyManager,
    hotkey: &mut HotKey,
    registered: &mut bool,
    updates: &async_channel::Receiver<HotkeyUpdate>,
) {
    while let Ok(update) = updates.try_recv() {
        match update {
            HotkeyUpdate::Set(next) => {
                if next == *hotkey {
                    if !*registered {
                        match manager.register(*hotkey) {
                            Ok(()) => *registered = true,
                            Err(err) => tracing::warn!(%err, "failed to register the hotkey"),
                        }
                    }
                    continue;
                }
                if *registered {
                    if let Err(err) = manager.unregister(*hotkey) {
                        tracing::warn!(%err, "failed to unregister the old hotkey");
                    }
                    *registered = false;
                }
                match manager.register(next) {
                    Ok(()) => {
                        *hotkey = next;
                        *registered = true;
                    }
                    Err(err) => {
                        tracing::error!(%err, "failed to register the new hotkey");
                        // Restore the previous binding, or keep retrying it
                        match manager.register(*hotkey) {
                            Ok(()) => *registered = true,
                            Err(err) => {
                                tracing::error!(%err, "failed to restore the old hotkey");
                                *registered = false;
                            }
                        }
                    }
                }
            }
            HotkeyUpdate::ReRegister => {
                // Registration can be lost across sleep/resume
                if *registered {
                    if let Err(err) = manager.unregister(*hotkey) {
                        tracing::warn!(%err, "failed to unregister the hotkey");
                    }
                    *registered = false;
                }
                match manager.register(*hotkey) {
                    Ok(()) => *registered = true,
                    Err(err) => tracing::error!(%err, "failed to re-register the hotkey"),
                }
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn run_message_loop(
    _manager: GlobalHotKeyManager,
    _hotkey: HotKey,
    _registered: bool,
    _updates: async_channel::Receiver<HotkeyUpdate>,
) {
}
