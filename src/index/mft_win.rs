//! NTFS MFT index source
//!
//! The Win32 surface is in this file: opening the volume handle, enumerating
//! USN records and closing the handle. Parsing is delegated to the pure
//! [`crate::index::usn`] module

use std::collections::HashSet;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetFileInformationByHandle, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, MFT_ENUM_DATA_V0, USN_JOURNAL_DATA_V0,
};

use crate::error::CoreError;
use crate::index::Index;
use crate::index::build::{RawRow, build_segment};
use crate::index::cache::JournalState;
use crate::index::delta::JournalChange;
use crate::index::usn;
use crate::rules::{Attributes, Rules};

/// Absolute MFT record of the NTFS volume root
const ROOT_RECORD: u64 = 5;

/// Packs a drive letter and full MFT file reference into one source key
///
/// The sequence number is part of the identity: when NTFS reuses a record
/// number for a new file, its source key must not alias the old row. NTFS
/// file references are 64 bits, so the volume tag and the reference fit in
/// a `u128` without hashing or truncation. Tag zero means "no source".
pub fn pack_source(letter: char, file: usn::FileReference) -> u128 {
    let volume = u128::from(((letter.to_ascii_uppercase() as u8).saturating_sub(b'A') + 1) & 0x1f);
    (volume << 64) | u128::from(file.low())
}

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

/// Owns a volume handle and closes it exactly once
struct HandleGuard(HANDLE);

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

fn open_volume(letter: char) -> Result<HANDLE, CoreError> {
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
    Ok(handle)
}

fn collect_rows(letter: char) -> Result<Vec<RawRow>, CoreError> {
    let handle = open_volume(letter)?;
    let _guard = HandleGuard(handle);

    let mut rows = Vec::new();
    let mut seen: HashSet<u128> = HashSet::new();
    let mut root_key: Option<u128> = None;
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
            let key = pack_source(letter, record.file);
            if record.file.record_number() == ROOT_RECORD {
                root_key = Some(key);
                continue;
            }
            if !seen.insert(key) {
                continue;
            }
            let attributes = record.attributes;
            rows.push(RawRow {
                key,
                parent: pack_source(letter, record.parent),
                name: record.name_lossy(),
                is_dir: attributes & FILE_ATTRIBUTE_DIRECTORY != 0,
                attributes: Attributes {
                    hidden: attributes & FILE_ATTRIBUTE_HIDDEN != 0,
                    system: attributes & FILE_ATTRIBUTE_SYSTEM != 0,
                },
            });
        }

        if next <= data.StartFileReferenceNumber {
            tracing::debug!(
                start = data.StartFileReferenceNumber,
                next,
                "MFT enumeration did not advance"
            );
            break;
        }
        data.StartFileReferenceNumber = next;
    }

    let root_key = match root_key {
        Some(key) => key,
        None => pack_source(letter, root_reference(letter)?),
    };
    rows.push(RawRow {
        key: root_key,
        parent: 0,
        name: format!("{letter}:"),
        is_dir: true,
        attributes: Attributes::default(),
    });
    Ok(rows)
}

/// Reads the real root file reference of an NTFS volume
fn root_reference(letter: char) -> Result<usn::FileReference, CoreError> {
    file_reference(Path::new(&format!("{letter}:\\")))
}

/// Reads the NTFS file reference of a file or directory
pub fn file_reference(path: &Path) -> Result<usn::FileReference, CoreError> {
    let path_wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: path_wide is a NUL-terminated UTF-16 string; the other pointers
    // are null and the access/share flags are plain constants
    let handle = unsafe {
        CreateFileW(
            path_wide.as_ptr(),
            0,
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
            "failed to open {}: {err}",
            path.display()
        )));
    }
    let guard = HandleGuard(handle);
    // SAFETY: BY_HANDLE_FILE_INFORMATION is plain data, a zeroed value is valid
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: guard holds a valid handle and info is a writable output buffer
    let ok = unsafe { GetFileInformationByHandle(guard.0, &mut info) };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        return Err(CoreError::Mft(format!(
            "failed to read the file reference of {}: {err}",
            path.display()
        )));
    }
    let low = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok(usn::FileReference::new(low, 0))
}

/// An open volume handle for journal queries and reads
pub struct JournalVolume {
    letter: char,
    handle: HandleGuard,
}

impl std::fmt::Debug for JournalVolume {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JournalVolume")
            .field("letter", &self.letter)
            .finish_non_exhaustive()
    }
}

impl JournalVolume {
    /// Opens a volume for journal access
    pub fn open(letter: char) -> Result<Self, CoreError> {
        Ok(Self {
            letter,
            handle: HandleGuard(open_volume(letter)?),
        })
    }

    /// Reads the current journal id and next USN
    pub fn query(&self) -> Result<JournalState, CoreError> {
        query_journal_handle(self.handle.0)
    }

    /// Reads journal changes since a known position
    pub fn read(&self, start: JournalState) -> Result<JournalRead, CoreError> {
        read_journal_handle(self.handle.0, self.letter, start)
    }
}

/// Polls a volume's USN journal and calls `on_change` when it advances
///
/// The volume handle stays open inside the watcher thread, so nothing
/// non-Send crosses a thread boundary
pub fn spawn_journal_watcher(letter: char, on_change: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        let volume = match JournalVolume::open(letter) {
            Ok(volume) => volume,
            Err(err) => {
                tracing::debug!(%err, "journal watcher unavailable");
                return;
            }
        };
        let mut last = match volume.query() {
            Ok(state) => state,
            Err(err) => {
                tracing::debug!(%err, "journal watcher unavailable");
                return;
            }
        };

        loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            match volume.query() {
                Ok(state) => {
                    if state.journal_id != last.journal_id || state.next_usn != last.next_usn {
                        last = state;
                        on_change();
                    }
                }
                Err(err) => {
                    tracing::warn!(%err, "journal watcher stopped");
                    return;
                }
            }
        }
    });
}

/// Changes read from a volume's USN journal
#[derive(Debug)]
pub struct JournalRead {
    /// USN to continue from
    pub next_usn: i64,
    /// Changes since the requested position
    pub changes: Vec<JournalChange>,
}

/// Reads journal changes since a known position
pub fn read_journal(letter: char, start: JournalState) -> Result<JournalRead, CoreError> {
    JournalVolume::open(letter)?.read(start)
}

fn read_journal_handle(
    handle: HANDLE,
    letter: char,
    start: JournalState,
) -> Result<JournalRead, CoreError> {
    use windows_sys::Win32::System::Ioctl::{FSCTL_READ_USN_JOURNAL, READ_USN_JOURNAL_DATA_V0};

    let mut data = READ_USN_JOURNAL_DATA_V0 {
        StartUsn: start.next_usn,
        ReasonMask: 0xFFFF_FFFF,
        ReturnOnlyOnClose: 0,
        // Wait in the kernel for up to a second instead of polling
        Timeout: 1_000,
        BytesToWaitFor: 1,
        UsnJournalID: start.journal_id,
    };
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut bytes_returned: u32 = 0;

    // SAFETY: the handle is valid; data is a valid input buffer and buffer is
    // a valid output buffer for the lengths passed
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_READ_USN_JOURNAL,
            &mut data as *mut _ as *mut _,
            std::mem::size_of::<READ_USN_JOURNAL_DATA_V0>() as u32,
            buffer.as_mut_ptr() as *mut _,
            buffer.len() as u32,
            &mut bytes_returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        return Err(CoreError::Mft(format!(
            "failed to read the USN journal: {err}"
        )));
    }
    let returned = usize::try_from(bytes_returned)
        .ok()
        .filter(|&len| len <= buffer.len())
        .ok_or_else(|| CoreError::Mft("USN read returned an invalid length".to_owned()))?;
    if returned < 8 {
        // A successful zero-byte or short read carries no next-USN header
        return Ok(JournalRead {
            next_usn: start.next_usn,
            changes: Vec::new(),
        });
    }

    // The first 8 bytes are the next USN
    let next_usn = usn::next_usn(&buffer).unwrap_or(start.next_usn);
    let changes = usn::Records::new(&buffer[..returned])
        .map(|record| {
            let attributes = record.attributes;
            JournalChange {
                file: pack_source(letter, record.file),
                parent: pack_source(letter, record.parent),
                name: record.name_lossy(),
                reason: record.reason,
                is_dir: attributes & FILE_ATTRIBUTE_DIRECTORY != 0,
                attributes: Attributes {
                    hidden: attributes & FILE_ATTRIBUTE_HIDDEN != 0,
                    system: attributes & FILE_ATTRIBUTE_SYSTEM != 0,
                },
            }
        })
        .collect();

    Ok(JournalRead { next_usn, changes })
}

/// Reads the current journal position of a volume
pub fn query_journal(letter: char) -> Result<JournalState, CoreError> {
    JournalVolume::open(letter)?.query()
}

/// Reads the current journal id and next USN of an open volume
fn query_journal_handle(handle: HANDLE) -> Result<JournalState, CoreError> {
    // SAFETY: USN_JOURNAL_DATA_V0 is plain data, a zeroed value is valid
    let mut data: USN_JOURNAL_DATA_V0 = unsafe { std::mem::zeroed() };
    let mut bytes_returned: u32 = 0;
    // SAFETY: the handle is valid and data is a writable output buffer of the
    // size passed to DeviceIoControl
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_QUERY_USN_JOURNAL,
            std::ptr::null_mut(),
            0,
            &mut data as *mut _ as *mut _,
            std::mem::size_of::<USN_JOURNAL_DATA_V0>() as u32,
            &mut bytes_returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        return Err(CoreError::Mft(format!(
            "failed to query the USN journal: {err}"
        )));
    }
    if usize::try_from(bytes_returned)
        .ok()
        .is_none_or(|len| len < std::mem::size_of::<USN_JOURNAL_DATA_V0>())
    {
        return Err(CoreError::Mft(
            "USN journal query returned a short buffer".to_owned(),
        ));
    }
    Ok(JournalState {
        journal_id: data.UsnJournalID,
        next_usn: data.NextUsn,
    })
}
