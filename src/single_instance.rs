//! Single-instance guard
//!
//! The first process creates a named mutex and a named event. Later launches
//! set the event (so the running launcher shows itself) and exit

#[cfg(target_os = "windows")]
mod imp {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, INFINITE, SetEvent, WaitForSingleObject,
    };

    const MUTEX_NAME: &str = "Local\\Discover.Launcher";
    const SHOW_EVENT_NAME: &str = "Local\\Discover.Show";

    /// Keeps the first instance alive for the process lifetime
    pub struct InstanceGuard {
        mutex: HANDLE,
        show: HANDLE,
    }

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            // SAFETY: both handles are owned by this guard and closed once
            unsafe {
                CloseHandle(self.show);
                CloseHandle(self.mutex);
            }
        }
    }

    /// Returns a guard for the first instance, or `None` after signalling the
    /// running instance to show itself
    pub fn acquire() -> Option<InstanceGuard> {
        let mutex_name = wide(MUTEX_NAME);
        // SAFETY: the name is NUL-terminated UTF-16, attributes are null and
        // the mutex starts unowned
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr()) };
        if mutex.is_null() {
            tracing::error!(
                error = %std::io::Error::last_os_error(),
                "failed to create the launcher mutex"
            );
            return Some(InstanceGuard {
                mutex,
                show: std::ptr::null_mut(),
            });
        }
        // SAFETY: no pointers; reads the calling thread's last error state
        let already_running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;

        let show_name = wide(SHOW_EVENT_NAME);
        // SAFETY: the name is NUL-terminated UTF-16, attributes are null and
        // the event starts unsignalled
        let show = unsafe { CreateEventW(std::ptr::null(), 0, 0, show_name.as_ptr()) };
        if show.is_null() {
            tracing::error!(
                error = %std::io::Error::last_os_error(),
                "failed to create the launcher show event"
            );
        }

        if already_running {
            if !show.is_null() {
                // SAFETY: show is a valid event handle owned by this process
                unsafe {
                    SetEvent(show);
                    CloseHandle(show);
                }
            }
            // SAFETY: mutex is a valid handle owned by this process
            unsafe { CloseHandle(mutex) };
            return None;
        }

        Some(InstanceGuard { mutex, show })
    }

    impl InstanceGuard {
        /// Blocks until another launch asks this instance to show, then calls
        /// `on_show`. Runs forever on its own thread
        pub fn spawn_show_waiter(&self, on_show: impl Fn() + Send + 'static) {
            if self.show.is_null() {
                return;
            }
            let show = self.show as usize;
            std::thread::spawn(move || {
                let show = show as HANDLE;
                loop {
                    // SAFETY: wait on a valid event handle owned by the guard
                    let result = unsafe { WaitForSingleObject(show, INFINITE) };
                    if result != 0 {
                        tracing::debug!(result, "show-event wait ended");
                        break;
                    }
                    on_show();
                }
            });
        }
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(Some(0)).collect()
    }
}

#[cfg(target_os = "windows")]
pub use imp::acquire;

#[cfg(not(target_os = "windows"))]
pub struct InstanceGuard;

#[cfg(not(target_os = "windows"))]
pub fn acquire() -> Option<InstanceGuard> {
    Some(InstanceGuard)
}

#[cfg(not(target_os = "windows"))]
impl InstanceGuard {
    pub fn spawn_show_waiter(&self, _on_show: impl Fn() + Send + 'static) {}
}
