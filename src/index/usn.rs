//! Pure parser for the USN records returned by `FSCTL_ENUM_USN_DATA`
//!
//! This module is deliberately platform independent: it only reads bytes, has
//! no `unsafe`, and no `cfg` attributes. The Win32 volume handling lives in
//! `index::mft_win`

#![forbid(unsafe_code)]

/// MFT record number mask. The high 16 bits of a file reference hold the
/// sequence number and must not be used to identify a record
const RECORD_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

/// Size of the common header fields shared by V2 and V3 records
const COMMON_HEADER: usize = 8;
/// Size of a full `USN_RECORD_V2` header, before the file name
const V2_HEADER: usize = 60;
/// Size of a full `USN_RECORD_V3` header, before the file name
const V3_HEADER: usize = 76;

/// A file reference from a USN record
///
/// V2 records fill `low` with a 64-bit reference; V3 records use a 128-bit
/// reference split across `low` and `high`
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FileReference {
    low: u64,
    high: u64,
}

impl FileReference {
    /// Creates a reference from its low and high words
    pub const fn new(low: u64, high: u64) -> Self {
        Self { low, high }
    }

    /// The MFT record number, without the sequence number
    pub const fn record_number(self) -> u64 {
        self.low & RECORD_MASK
    }

    /// The low 64 bits of the reference
    pub const fn low(self) -> u64 {
        self.low
    }

    /// The high 64 bits of the reference, always zero for V2 records
    pub const fn high(self) -> u64 {
        self.high
    }
}

/// One parsed USN record
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UsnRecord<'a> {
    /// Record format version, 2 or 3
    pub major_version: u16,
    /// Reference of the file itself
    pub file: FileReference,
    /// Reference of the containing directory
    pub parent: FileReference,
    /// Update sequence number of the change
    pub usn: i64,
    /// Change timestamp, in Windows file time
    pub timestamp: i64,
    /// Bitmask describing what changed
    pub reason: u32,
    /// Which component generated the change
    pub source_info: u32,
    /// Security descriptor id at the time of the change
    pub security_id: u32,
    /// Windows file attribute bits
    pub attributes: u32,
    /// Raw UTF-16LE bytes of the file name
    pub name: &'a [u8],
}

impl UsnRecord<'_> {
    /// Decodes the UTF-16LE name, replacing invalid sequences
    pub fn name_lossy(&self) -> String {
        let units = self
            .name
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair));
        char::decode_utf16(units)
            .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect()
    }
}

/// Iterator over the records in a `FSCTL_ENUM_USN_DATA` output buffer
#[derive(Clone, Debug)]
pub struct Records<'a> {
    remaining: &'a [u8],
}

impl<'a> Records<'a> {
    /// Skips the leading 8-byte next-FRN header and yields the records
    pub fn new(buffer: &'a [u8]) -> Self {
        Self {
            remaining: buffer.get(COMMON_HEADER..).unwrap_or(&[]),
        }
    }
}

impl<'a> Iterator for Records<'a> {
    type Item = UsnRecord<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.remaining.len() < COMMON_HEADER {
                return None;
            }
            let record_length = read_u32(self.remaining, 0)? as usize;
            // A zero or tiny length would never advance the iterator
            if record_length < COMMON_HEADER || record_length > self.remaining.len() {
                return None;
            }
            let (record, rest) = self.remaining.split_at(record_length);
            self.remaining = rest;
            if let Some(parsed) = parse_record(record) {
                return Some(parsed);
            }
        }
    }
}

/// The FRN to resume enumeration from: the first 8 bytes of the buffer
pub fn next_file_reference(buffer: &[u8]) -> Option<u64> {
    read_u64(buffer, 0)
}

/// The next USN to resume reading from: the first 8 bytes of the buffer
pub fn next_usn(buffer: &[u8]) -> Option<i64> {
    read_i64(buffer, 0)
}

fn parse_record(bytes: &[u8]) -> Option<UsnRecord<'_>> {
    let major_version = read_u16(bytes, 4)?;
    let (fields, header_size) = match major_version {
        2 => {
            if bytes.len() < V2_HEADER {
                return None;
            }
            (
                Fields {
                    file: FileReference::new(read_u64(bytes, 8)?, 0),
                    parent: FileReference::new(read_u64(bytes, 16)?, 0),
                    usn: read_i64(bytes, 24)?,
                    timestamp: read_i64(bytes, 32)?,
                    reason: read_u32(bytes, 40)?,
                    source_info: read_u32(bytes, 44)?,
                    security_id: read_u32(bytes, 48)?,
                    attributes: read_u32(bytes, 52)?,
                    name_length: read_u16(bytes, 56)? as usize,
                    name_offset: read_u16(bytes, 58)? as usize,
                },
                V2_HEADER,
            )
        }
        3 => {
            if bytes.len() < V3_HEADER {
                return None;
            }
            (
                Fields {
                    file: FileReference::new(read_u64(bytes, 8)?, read_u64(bytes, 16)?),
                    parent: FileReference::new(read_u64(bytes, 24)?, read_u64(bytes, 32)?),
                    usn: read_i64(bytes, 40)?,
                    timestamp: read_i64(bytes, 48)?,
                    reason: read_u32(bytes, 56)?,
                    source_info: read_u32(bytes, 60)?,
                    security_id: read_u32(bytes, 64)?,
                    attributes: read_u32(bytes, 68)?,
                    name_length: read_u16(bytes, 72)? as usize,
                    name_offset: read_u16(bytes, 74)? as usize,
                },
                V3_HEADER,
            )
        }
        _ => return None,
    };

    // Names are UTF-16LE code units and cannot overlap the record header
    if fields.name_length % 2 != 0 {
        return None;
    }
    let name_end = fields.name_offset.checked_add(fields.name_length)?;
    if fields.name_offset < header_size || name_end > bytes.len() {
        return None;
    }

    Some(UsnRecord {
        major_version,
        file: fields.file,
        parent: fields.parent,
        usn: fields.usn,
        timestamp: fields.timestamp,
        reason: fields.reason,
        source_info: fields.source_info,
        security_id: fields.security_id,
        attributes: fields.attributes,
        name: &bytes[fields.name_offset..name_end],
    })
}

struct Fields {
    file: FileReference,
    parent: FileReference,
    usn: i64,
    timestamp: i64,
    reason: u32,
    source_info: u32,
    security_id: u32,
    attributes: u32,
    name_length: usize,
    name_offset: usize,
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let chunk = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([chunk[0], chunk[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let chunk = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
}

fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let chunk = bytes.get(offset..offset + 8)?;
    Some(u64::from_le_bytes([
        chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
    ]))
}

fn read_i64(bytes: &[u8], offset: usize) -> Option<i64> {
    read_u64(bytes, offset).map(|value| value as i64)
}

#[cfg(test)]
#[path = "../tests/usn.rs"]
mod tests;
