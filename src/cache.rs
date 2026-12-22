//! On-disk index cache
//!
//! The cache stores segments column-wise and never stores full paths. Only
//! the original-case name arena is written; the lowercase arena is rebuilt in
//! parallel on load. The header carries the exclusion rules hash and the
//! journal position, and a CRC32 trailer covers the whole file, so a corrupt
//! or stale file is rejected instead of producing a broken index

use std::path::{Path, PathBuf};

use crate::error::CoreError;
use crate::index::{RowFlags, RowId, Segment, Snapshot};

/// Format marker; the version byte that follows is the only version
const MAGIC: &[u8; 8] = b"DSCVCH\0\0";
const VERSION: u8 = 3;

/// Hard caps applied to the untrusted cache file
const MAX_SEGMENTS: usize = 100_000;
const MAX_ROWS_PER_SEGMENT: usize = 50_000_000;
const MAX_JOURNALS: usize = 64;

/// Where the USN journal of a volume stood when the cache was written
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct JournalState {
    /// Journal id reported by the volume
    pub journal_id: u64,
    /// Next USN to replay from
    pub next_usn: i64,
}

/// Journal position of one volume
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VolumeJournal {
    /// Drive letter
    pub letter: char,
    /// Journal id and next USN
    pub state: JournalState,
}

/// Absolute path of the cache file
pub fn cache_path() -> Option<PathBuf> {
    crate::identity::local_data_dir().map(|dir| dir.join(crate::identity::CACHE_FILE))
}

/// Loads the cached snapshot when it matches `rules_hash`
pub fn load(rules_hash: u64) -> Result<Option<(Snapshot, Vec<VolumeJournal>)>, CoreError> {
    let Some(path) = cache_path() else {
        return Ok(None);
    };
    load_from(&path, rules_hash)
}

/// Saves the snapshot atomically under `rules_hash`
pub fn save(
    snapshot: &Snapshot,
    rules_hash: u64,
    journals: &[VolumeJournal],
) -> Result<(), CoreError> {
    let Some(path) = cache_path() else {
        return Ok(());
    };
    // Deltas are folded in so the cache always holds a compact base
    let compacted = snapshot.compacted();
    save_to(&path, &compacted, rules_hash, journals)
}

/// Deletes the cached index files
pub fn clear() -> Result<(), CoreError> {
    let Some(path) = cache_path() else {
        return Ok(());
    };
    let temporary = path.with_extension("bin.tmp");
    for target in [path, temporary] {
        match std::fs::remove_file(&target) {
            Ok(()) => tracing::info!(path = %target.display(), "removed a cached index file"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

fn load_from(
    path: &Path,
    rules_hash: u64,
) -> Result<Option<(Snapshot, Vec<VolumeJournal>)>, CoreError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if bytes.len() < MAGIC.len() + 13 {
        return Err(CoreError::InvalidCache("file too short"));
    }
    if &bytes[..MAGIC.len()] != MAGIC {
        return Err(CoreError::InvalidCache("bad magic"));
    }

    // The CRC covers everything before the trailer
    let (payload, trailer) = bytes.split_at(bytes.len() - 4);
    let stored_crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let actual_crc = crc32fast::hash(payload);
    if stored_crc != actual_crc {
        return Err(CoreError::InvalidCache("checksum mismatch"));
    }

    let mut reader = Reader::new(payload);
    reader
        .bytes(MAGIC.len())
        .ok_or(CoreError::InvalidCache("missing magic"))?;
    let version = reader
        .u8()
        .ok_or(CoreError::InvalidCache("missing version"))?;
    if version != VERSION {
        return Err(CoreError::InvalidCache("unsupported version"));
    }
    let stored_hash = reader
        .u64()
        .ok_or(CoreError::InvalidCache("missing rules hash"))?;
    if stored_hash != rules_hash {
        return Err(CoreError::InvalidCache("exclusion rules changed"));
    }
    let journal_count = reader
        .u32()
        .ok_or(CoreError::InvalidCache("missing journal count"))? as usize;
    if journal_count > MAX_JOURNALS {
        return Err(CoreError::InvalidCache("too many journal entries"));
    }
    let mut journals = Vec::with_capacity(journal_count);
    for _ in 0..journal_count {
        let letter = reader
            .u16()
            .and_then(|code| char::from_u32(u32::from(code)))
            .ok_or(CoreError::InvalidCache("invalid journal letter"))?;
        let journal_id = reader
            .u64()
            .ok_or(CoreError::InvalidCache("missing journal id"))?;
        let next_usn = reader
            .i64()
            .ok_or(CoreError::InvalidCache("missing next usn"))?;
        journals.push(VolumeJournal {
            letter,
            state: JournalState {
                journal_id,
                next_usn,
            },
        });
    }
    let segment_count = reader
        .u32()
        .ok_or(CoreError::InvalidCache("missing segment count"))? as usize;
    if segment_count > MAX_SEGMENTS {
        return Err(CoreError::InvalidCache("too many segments"));
    }

    let mut parts = Vec::with_capacity(segment_count.min(payload.len() / 16));
    for _ in 0..segment_count {
        parts.push(read_segment(&mut reader).ok_or(CoreError::InvalidCache("truncated segment"))?);
    }

    if reader.offset != payload.len() {
        return Err(CoreError::InvalidCache("trailing data"));
    }

    let mut snapshot = Snapshot::default();
    for part in parts {
        let segment = Segment::from_parts(
            part.keys,
            part.parents,
            part.flags,
            part.sources,
            part.names,
            part.name_offsets,
        );
        snapshot.push(std::sync::Arc::new(segment));
    }
    Ok(Some((snapshot, journals)))
}

fn save_to(
    path: &Path,
    snapshot: &Snapshot,
    rules_hash: u64,
    journals: &[VolumeJournal],
) -> Result<(), CoreError> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(parent)?;

    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    out.extend_from_slice(&rules_hash.to_le_bytes());
    let journals = &journals[..journals.len().min(MAX_JOURNALS)];
    out.extend_from_slice(&(journals.len() as u32).to_le_bytes());
    for journal in journals {
        out.extend_from_slice(&(journal.letter as u16).to_le_bytes());
        out.extend_from_slice(&journal.state.journal_id.to_le_bytes());
        out.extend_from_slice(&journal.state.next_usn.to_le_bytes());
    }
    out.extend_from_slice(&(snapshot.segments().len().min(u32::MAX as usize) as u32).to_le_bytes());
    for segment in snapshot.segments() {
        write_segment(&mut out, segment);
    }
    let crc = crc32fast::hash(&out);
    out.extend_from_slice(&crc.to_le_bytes());

    let tmp = path.with_extension("bin.tmp");
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn write_segment(out: &mut Vec<u8>, segment: &Segment) {
    let count = segment.len().min(u32::MAX as usize);
    out.extend_from_slice(&(count as u32).to_le_bytes());
    for key in &segment.keys()[..count] {
        out.extend_from_slice(&key.to_le_bytes());
    }
    for parent in &segment.parents()[..count] {
        out.extend_from_slice(&parent.to_le_bytes());
    }
    for flags in &segment.flags()[..count] {
        out.push(flags.bits());
    }
    for source in &segment.sources()[..count] {
        out.extend_from_slice(&source.to_le_bytes());
    }
    out.extend_from_slice(&(segment.names().len() as u32).to_le_bytes());
    out.extend_from_slice(segment.names());
    out.extend_from_slice(&(segment.name_offsets().len() as u32).to_le_bytes());
    for offset in segment.name_offsets() {
        out.extend_from_slice(&offset.to_le_bytes());
    }
}

fn read_segment(reader: &mut Reader<'_>) -> Option<SegmentParts> {
    let count = reader.u32()? as usize;
    if count > MAX_ROWS_PER_SEGMENT {
        return None;
    }
    let keys = read_u64_vec(reader, count)?;
    // Keys are binary-searched at query time, so the order is a hard requirement
    if keys.windows(2).any(|pair| pair[0] >= pair[1]) {
        return None;
    }
    let parents = read_u64_vec(reader, count)?;
    let flags = read_u8_vec(reader, count)?;
    let sources = read_u64_vec(reader, count)?;

    let names_len = reader.u32()? as usize;
    let names = reader.bytes(names_len)?.to_vec();

    let offsets_len = reader.u32()? as usize;
    if offsets_len != count + 1 {
        return None;
    }
    let name_offsets = read_u32_vec(reader, offsets_len)?;
    if name_offsets.first().copied() != Some(0)
        || name_offsets.last().copied() != Some(names.len() as u32)
        || name_offsets.windows(2).any(|pair| pair[0] > pair[1])
    {
        return None;
    }

    Some(SegmentParts {
        keys,
        parents,
        flags: flags.into_iter().map(RowFlags::from_bits).collect(),
        sources,
        names,
        name_offsets,
    })
}

struct SegmentParts {
    keys: Vec<RowId>,
    parents: Vec<RowId>,
    flags: Vec<RowFlags>,
    sources: Vec<u64>,
    names: Vec<u8>,
    name_offsets: Vec<u32>,
}

/// Bounds-checked reader over an untrusted cache file
struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.offset.checked_add(len)?;
        let chunk = self.bytes.get(self.offset..end)?;
        self.offset = end;
        Some(chunk)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(*self.bytes(1)?.first()?)
    }

    fn u16(&mut self) -> Option<u16> {
        let chunk = self.bytes(2)?;
        Some(u16::from_le_bytes([chunk[0], chunk[1]]))
    }

    fn u32(&mut self) -> Option<u32> {
        let chunk = self.bytes(4)?;
        Some(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
    }

    fn u64(&mut self) -> Option<u64> {
        let chunk = self.bytes(8)?;
        Some(u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]))
    }

    fn i64(&mut self) -> Option<i64> {
        self.u64().map(|value| value as i64)
    }
}

fn read_u8_vec(reader: &mut Reader<'_>, count: usize) -> Option<Vec<u8>> {
    reader.bytes(count).map(<[u8]>::to_vec)
}

fn read_u32_vec(reader: &mut Reader<'_>, count: usize) -> Option<Vec<u32>> {
    let bytes = reader.bytes(count.checked_mul(4)?)?;
    Some(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| u32::from_le_bytes(*chunk))
            .collect(),
    )
}

fn read_u64_vec(reader: &mut Reader<'_>, count: usize) -> Option<Vec<u64>> {
    let bytes = reader.bytes(count.checked_mul(8)?)?;
    Some(
        bytes
            .as_chunks::<8>()
            .0
            .iter()
            .map(|chunk| u64::from_le_bytes(*chunk))
            .collect(),
    )
}

#[cfg(test)]
#[path = "tests/cache.rs"]
mod tests;
