//! NTFS MFT index source
//!
//! The Win32 surface is in this file: opening the volume handle, enumerating
//! USN records and closing the handle. Parsing is delegated to the pure
//! [`crate::usn`] module

use std::collections::HashSet;
use std::sync::Arc;

use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{FSCTL_ENUM_USN_DATA, MFT_ENUM_DATA_V0};

use crate::error::CoreError;
use crate::index::Index;
use crate::index::build::{RawRow, build_segment};
use crate::rules::{Attributes, Rules};
use crate::usn;

/// Absolute MFT record of the NTFS volume root
const ROOT_RECORD: u64 = 5;

/// Enumerates a volume's MFT and publishes the resulting segment
pub fn scan_volume(
    letter: char,
    rules: &Rules,
    priority_prefixes: &[String],
    index: &Arc<Index>,
) -> Result<(), CoreError> {
    let rows = collect_rows(letter)?;
    let segment = build_segment(rules, priority_prefixes, index.ids(), rows);
    index.publish(segment);
    Ok(())
}

fn collect_rows(letter: char) -> Result<Vec<RawRow>, CoreError> {
    let volume_path: Vec<u16> = format!("\\\\.\\{letter}:\0").encode_utf16().collect();
    // SAFETY: volume_path is a NUL-terminated UTF-16 string; the other pointers
    // are null, and the access/share flags are plain constants
    let handle = unsafe {
        CreateFileW(
            volume_path.as_ptr(),
            0x80000000, // GENERIC_READ
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let err = std::io::Error::last_os_error();
        return Err(CoreError::Mft(format!(
            "failed to open volume {letter}: {err}"
        )));
    }

    struct HandleGuard(windows_sys::Win32::Foundation::HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            // SAFETY: the handle was returned by CreateFileW and is owned by
            // this guard, so it is closed exactly once
            if unsafe { CloseHandle(self.0) } == 0 {
                tracing::warn!(
                    error = %std::io::Error::last_os_error(),
                    "failed to close the volume handle"
                );
            }
        }
    }
    let _guard = HandleGuard(handle);

    let mut rows = Vec::new();
    let mut seen: HashSet<u64> = HashSet::new();
    let mut data = MFT_ENUM_DATA_V0 {
        StartFileReferenceNumber: 0,
        LowUsn: 0,
        HighUsn: i64::MAX,
    };
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut bytes_returned: u32 = 0;

    loop {
        // SAFETY: the handle is valid; data is a valid input buffer and buffer
        // is a valid output buffer for the lengths passed
        let ok = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_ENUM_USN_DATA,
                &mut data as *mut _ as *mut _,
                std::mem::size_of::<MFT_ENUM_DATA_V0>() as u32,
                buffer.as_mut_ptr() as *mut _,
                buffer.len() as u32,
                &mut bytes_returned,
                std::ptr::null_mut(),
            )
        };

        if ok == 0 || bytes_returned < 8 {
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                // ERROR_NO_MORE_FILES (18) and ERROR_HANDLE_EOF (38) are the normal end
                if !matches!(err.raw_os_error(), Some(18) | Some(38)) {
                    tracing::warn!(%err, "FSCTL_ENUM_USN_DATA stopped early");
                }
            }
            break;
        }

        let next = usn::next_file_reference(&buffer).unwrap_or(0);
        for record in usn::Records::new(&buffer[..bytes_returned as usize]) {
            let key = record.file.record_number();
            if key == ROOT_RECORD || !seen.insert(key) {
                continue;
            }
            let attributes = record.attributes;
            rows.push(RawRow {
                key,
                parent: record.parent.record_number(),
                name: record.name_lossy(),
                is_dir: attributes & FILE_ATTRIBUTE_DIRECTORY != 0,
                attributes: Attributes {
                    hidden: attributes & FILE_ATTRIBUTE_HIDDEN != 0,
                    system: attributes & FILE_ATTRIBUTE_SYSTEM != 0,
                },
            });
        }

        if next == data.StartFileReferenceNumber {
            break;
        }
        data.StartFileReferenceNumber = next;
    }

    rows.push(RawRow {
        key: ROOT_RECORD,
        parent: 0,
        name: format!("{letter}:"),
        is_dir: true,
        attributes: Attributes::default(),
    });
    Ok(rows)
}
