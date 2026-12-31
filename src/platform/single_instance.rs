//! Single-instance guard
//!
//! The first process creates a named mutex and a named event. Later launches
//! set the event (so the running launcher shows itself) and exit

#[cfg(target_os = "windows")]
mod imp {
    use std::sync::Arc;

    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, INFINITE, SetEvent, WaitForSingleObject,
    };

    use crate::platform::win::OwnedHandle;

    /// Keeps the first instance alive for the process lifetime
    pub struct InstanceGuard {
        _mutex: Option<OwnedHandle>,
        show: Option<Arc<OwnedHandle>>,
    }

    impl std::fmt::Debug for InstanceGuard {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("InstanceGuard")
                .field("has_mutex", &self._mutex.is_some())
                .field("has_show_event", &self.show.is_some())
                .finish()
        }
    }

    /// Returns a guard for the first instance, or `None` after signalling the
    /// running instance to show itself
    pub fn acquire() -> Option<InstanceGuard> {
        // Create the show event before the mutex, so a second launch can
        // never signal an event the first launch has not created yet
        let show_name = crate::platform::win::wide(crate::identity::SHOW_EVENT);
        // SAFETY: the name is NUL-terminated UTF-16, attributes are null and
        // the event starts unsignalled
        let show =
            OwnedHandle::new(unsafe { CreateEventW(std::ptr::null(), 0, 0, show_name.as_ptr()) });
        if show.is_none() {
            tracing::error!(
                error = %std::io::Error::last_os_error(),
                "failed to create the launcher show event"
            );
        }

        let mutex_name = crate::platform::win::wide(crate::identity::INSTANCE_MUTEX);
        // SAFETY: the name is NUL-terminated UTF-16, attributes are null and
        // the mutex starts unowned
        let mutex_raw = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr()) };
        // SAFETY: no pointers; reads the calling thread's last error state
        let last_error = unsafe { GetLastError() };
        let Some(mutex) = OwnedHandle::new(mutex_raw) else {
            tracing::error!(
                error = %std::io::Error::from_raw_os_error(last_error as i32),
                "failed to create the launcher mutex; continuing without a single-instance guard"
            );
            return Some(InstanceGuard {
                _mutex: None,
                show: show.map(Arc::new),
            });
        };

        if last_error == ERROR_ALREADY_EXISTS {
            if let Some(show) = &show {
                // SAFETY: show is a valid event handle owned by this process
                unsafe {
                    SetEvent(show.raw());
                }
            }
            drop(show);
            drop(mutex);
            return None;
        }

        Some(InstanceGuard {
            _mutex: Some(mutex),
            show: show.map(Arc::new),
        })
    }

    impl InstanceGuard {
        /// Blocks until another launch asks this instance to show, then calls
        /// `on_show`. Runs forever on its own thread
        pub fn spawn_show_waiter(&self, on_show: impl Fn() + Send + 'static) {
            let Some(show) = self.show.as_ref().map(Arc::clone) else {
                return;
            };
            std::thread::spawn(move || {
                loop {
                    // SAFETY: the Arc keeps the event handle owned and open
                    let result = unsafe { WaitForSingleObject(show.raw(), INFINITE) };
                    if result != 0 {
                        tracing::debug!(result, "show-event wait ended");
                        break;
                    }
                    on_show();
                }
            });
        }
    }
}

#[cfg(target_os = "windows")]
pub use imp::acquire;

#[cfg(not(target_os = "windows"))]
#[derive(Debug)]
pub struct InstanceGuard;

#[cfg(not(target_os = "windows"))]
pub fn acquire() -> Option<InstanceGuard> {
    Some(InstanceGuard)
}

#[cfg(not(target_os = "windows"))]
impl InstanceGuard {
    pub fn spawn_show_waiter(&self, _on_show: impl Fn() + Send + 'static) {}
}
