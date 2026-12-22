//! Small Win32 FFI helpers shared by the platform modules

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};

/// NUL-terminated UTF-16 buffer for a string
pub(crate) fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

/// NUL-terminated UTF-16 buffer for a native path or file name
pub(crate) fn wide_os(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(Some(0)).collect()
}

/// Decodes a NUL-terminated UTF-16 buffer into an `OsString`, preserving
/// unpaired surrogates so the path can still be opened later
pub(crate) fn from_wide_os(units: &[u16]) -> OsString {
    let end = units
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units.len());
    OsString::from_wide(&units[..end])
}

/// Copies a NUL-terminated UTF-16 string from a raw pointer
///
/// # Safety
///
/// `ptr` must be null or point to a NUL-terminated UTF-16 buffer
pub(crate) unsafe fn read_wide(ptr: *const u16) -> Vec<u16> {
    if ptr.is_null() {
        return Vec::new();
    }
    let mut len = 0usize;
    // SAFETY: the caller guarantees a terminated buffer
    while unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: len was measured within the same buffer
    unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec()
}

/// An owned Win32 handle closed exactly once on drop
///
/// The handle is stored as an integer so the wrapper is automatically `Send`
/// and `Sync`; Win32 handles are process-wide and can be used from any thread
#[derive(Debug)]
pub(crate) struct OwnedHandle(isize);

impl OwnedHandle {
    /// Takes ownership of a handle when it is valid
    pub(crate) fn new(handle: HANDLE) -> Option<Self> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(Self(handle as isize))
        }
    }

    /// The raw handle value
    pub(crate) fn raw(&self) -> HANDLE {
        self.0 as HANDLE
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: this wrapper owns the handle and closes it once
        if unsafe { CloseHandle(self.raw()) } == 0 {
            tracing::debug!(
                error = %std::io::Error::last_os_error(),
                "failed to close a Win32 handle"
            );
        }
    }
}

/// Memory allocated by the COM task allocator, freed on drop
#[derive(Debug)]
pub(crate) struct TaskMem(*mut std::ffi::c_void);

impl TaskMem {
    /// Takes ownership of a non-null task-allocated pointer
    pub(crate) fn new<T>(ptr: *const T) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self(ptr.cast_mut().cast()))
        }
    }

    /// The pointer as a wide string buffer
    pub(crate) fn as_wide_ptr(&self) -> *const u16 {
        self.0.cast()
    }

    /// The raw pointer for APIs that take an opaque allocated buffer
    pub(crate) fn as_void_ptr(&self) -> *const std::ffi::c_void {
        self.0
    }

    /// Decodes the owned NUL-terminated UTF-16 string, replacing unpaired
    /// surrogates
    pub(crate) fn to_wide_string_lossy(&self) -> String {
        // SAFETY: the task allocator returned a NUL-terminated wide string
        let units = unsafe { read_wide(self.as_wide_ptr()) };
        String::from_utf16_lossy(&units)
    }
}

impl Drop for TaskMem {
    fn drop(&mut self) {
        // SAFETY: the pointer came from the COM task allocator and is freed once
        unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(self.0)) };
    }
}
