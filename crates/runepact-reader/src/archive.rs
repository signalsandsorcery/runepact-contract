//! The stored ZIP a song is. Only what the format uses is read: no compression, no flags, no ZIP64, no comment.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::vfs::ReadAt;
use crate::{Checked, Code, coded, damage};

const LOCAL: usize = 30;
const CENTRAL: usize = 46;
const END: usize = 22;
const MANIFEST: &str = "manifest.json";

/// Limits of one kind of archive.
pub(crate) struct Bounds {
    pub members: std::ops::RangeInclusive<usize>,
    pub directory: usize,
    pub manifest: usize,
}

/// A plain song: 15 audio members and the manifest.
pub(crate) const PLAIN: Bounds = Bounds {
    members: 16..=16,
    directory: 4096,
    manifest: 64 * 1024,
};
/// A song that lists `large-archive-v1`: 3 to 256 audio members, the manifest and `provenance.json`. A song of one
/// scene has three: the scene, the join from silence and the join to silence.
pub(crate) const LARGE: Bounds = Bounds {
    members: 4..=258,
    directory: 32 * 1024,
    manifest: 2 * 1024 * 1024,
};
/// A song that declares `multi-stem-v1`: discrete per-scene and per-join stem audio members alongside primary clips.
pub(crate) const MULTI_STEM: Bounds = Bounds {
    members: 4..=2050,
    directory: 256 * 1024,
    manifest: 4 * 1024 * 1024,
};

fn u16_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_le_bytes(
        bytes.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize)
}

fn u32_u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u32::from_le_bytes(
        bytes.get(at..at + 4)?.try_into().ok()?,
    )))
}

/// `bytes[at..at + len]`, cut at the end of the file.
fn upto(bytes: &[u8], at: usize, len: usize) -> &[u8] {
    let at = at.min(bytes.len());
    &bytes[at..at.saturating_add(len).min(bytes.len())]
}

/// Initial state for streaming [`crc32_update`].
pub(crate) const CRC32_INIT: u32 = u32::MAX;

/// Updates a running CRC-32 state with `bytes`. Finalize with [`crc32_finalize`].
pub(crate) fn crc32_update(state: u32, bytes: &[u8]) -> u32 {
    /// The CRC of each byte with 0 to 7 zero bytes after it.
    const TABLE: [[u32; 256]; 8] = {
        let mut table = [[0u32; 256]; 8];
        let mut i = 0;
        while i < 256 {
            let mut crc = i as u32;
            let mut bit = 0;
            while bit < 64 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
                bit += 1;
                if bit % 8 == 0 {
                    table[bit / 8 - 1][i] = crc;
                }
            }
            i += 1;
        }
        table
    };
    // Eight bytes at a time: what each of them adds does not depend on the others.
    let (eights, rest) = bytes.as_chunks::<8>();
    let crc = eights.iter().fold(state, |crc, eight| {
        let mixed = (u64::from_le_bytes(*eight) ^ u64::from(crc)).to_le_bytes();
        let parts = mixed.iter().zip(TABLE.iter().rev());
        parts.fold(0, |sum, (&byte, table)| sum ^ table[usize::from(byte)])
    });
    rest.iter().fold(crc, |crc, &b| {
        (crc >> 8) ^ TABLE[0][usize::from(crc as u8 ^ b)]
    })
}

/// Finalizes a running CRC-32 state started from [`CRC32_INIT`].
pub(crate) fn crc32_finalize(state: u32) -> u32 {
    !state
}

pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    crc32_finalize(crc32_update(CRC32_INIT, bytes))
}

/// The one place a JSON member is decoded: strict UTF-8, then JSON.
pub(crate) fn json(bytes: &[u8], byte_order_mark: bool) -> Option<Value> {
    let text = std::str::from_utf8(bytes).ok()?;
    let text = if byte_order_mark {
        text.strip_prefix('\u{feff}').unwrap_or(text)
    } else {
        text
    };
    serde_json::from_str(text).ok()
}

struct Tail64 {
    disks: usize,
    here: usize,
    count: usize,
    directory: u64,
    start: u64,
    comment: usize,
}

fn tail_from_end(end: &[u8]) -> Option<Tail64> {
    if end.len() != END || end[..4] != *b"PK\x05\x06" {
        return None;
    }
    Some(Tail64 {
        disks: u16_at(end, 4)? + u16_at(end, 6)?,
        here: u16_at(end, 8)?,
        count: u16_at(end, 10)?,
        directory: u32_u64_at(end, 12)?,
        start: u32_u64_at(end, 16)?,
        comment: u16_at(end, 20)?,
    })
}

fn tail_at(source: &impl ReadAt) -> Option<Tail64> {
    let at = source.len().checked_sub(END as u64)?;
    let mut end = [0u8; END];
    source.read_exact_at(at, &mut end).ok()?;
    tail_from_end(&end)
}

impl Tail64 {
    fn within(&self, bounds: &Bounds, size: u64) -> bool {
        let Some(body_end) = size.checked_sub(END as u64) else {
            return false;
        };
        self.disks == 0
            && self.comment == 0
            && self.here == self.count
            && bounds.members.contains(&self.count)
            && (1..=bounds.directory as u64).contains(&self.directory)
            && self.start.checked_add(self.directory) == Some(body_end)
    }

    /// The record is whole, but no song of this profile's maximum range has that many members.
    fn lists_no_song(&self, size: u64, max_members: &std::ops::RangeInclusive<usize>) -> bool {
        let Some(body_end) = size.checked_sub(END as u64) else {
            return false;
        };
        self.disks == 0
            && self.comment == 0
            && self.here == self.count
            && self.directory >= 1
            && self.start.checked_add(self.directory) == Some(body_end)
            && !max_members.contains(&self.count)
    }
}

struct Entry<'a> {
    name: &'a [u8],
    flags: usize,
    method: usize,
    crc: u32,
    compressed: u64,
    size: u64,
    offset: u64,
}

/// The directory's entries, or `None` when it is not one.
fn entries(directory: &[u8]) -> Option<Vec<Entry<'_>>> {
    let (mut at, mut found) = (0, Vec::new());
    while at < directory.len() {
        let head = directory.get(at..at + CENTRAL)?;
        if head[..4] != *b"PK\x01\x02" || head[6] > 63 {
            return None;
        }
        let (name, extra, notes) = (u16_at(head, 28)?, u16_at(head, 30)?, u16_at(head, 32)?);
        let from = at + CENTRAL;
        let mut extras = directory.get(from + name..from + name + extra)?;
        while extras.len() >= 4 {
            extras = extras.get(4 + u16_at(extras, 2)?..)?;
        }
        found.push(Entry {
            name: directory.get(from..from + name)?,
            flags: u16_at(head, 8)?,
            method: u16_at(head, 10)?,
            crc: u32_at(head, 16)? as u32,
            compressed: u32_u64_at(head, 20)?,
            size: u32_u64_at(head, 24)?,
            offset: u32_u64_at(head, 42)?,
        });
        at = from + name + extra + notes;
    }
    (at == directory.len()).then_some(found)
}

fn read_upto_at(source: &impl ReadAt, offset: u64, max_len: usize) -> Vec<u8> {
    let total = source.len();
    if offset >= total || max_len == 0 {
        return Vec::new();
    }
    let avail = (total - offset).min(max_len as u64) as usize;
    let mut buf = vec![0u8; avail];
    if source.read_exact_at(offset, &mut buf).is_ok() {
        buf
    } else {
        Vec::new()
    }
}

/// The song's version wherever its manifest can still be reached via [`ReadAt`]. It judges nothing.
pub(crate) fn learn_version_at(source: &impl ReadAt) -> Option<i64> {
    let version = |raw: &[u8]| json(raw, false)?.get("proposalVersion")?.as_i64();
    let manifest_at = |offset: u64, named: Option<(usize, u64)>| -> Option<Vec<u8>> {
        let head = read_upto_at(source, offset, LOCAL);
        if head.len() == LOCAL && head[..4] == *b"PK\x03\x04" {
            let (flags, method) = (u16_at(&head, 6)?, u16_at(&head, 8)?);
            let (stored, name, extra) = (
                u32_u64_at(&head, 18)?,
                u16_at(&head, 26)?,
                u16_at(&head, 28)?,
            );
            let got_name = read_upto_at(source, offset.saturating_add(LOCAL as u64), name);
            if got_name == MANIFEST.as_bytes() && method == 0 && flags & 8 == 0 {
                let body_off = offset.saturating_add((LOCAL + name + extra) as u64);
                let cap = stored.min(MULTI_STEM.manifest as u64) as usize;
                return Some(read_upto_at(source, body_off, cap));
            }
        }
        let (name, stored) = named?;
        let body_off = offset.saturating_add((LOCAL + name) as u64);
        let cap = stored.min(MULTI_STEM.manifest as u64) as usize;
        Some(read_upto_at(source, body_off, cap))
    };
    if let Some(found) = manifest_at(0, None).and_then(|raw| version(&raw)) {
        return Some(found);
    }
    let end = tail_at(source)?;
    let directory = read_upto_at(source, end.start, end.directory.min(4 << 20) as usize);
    let mut at = 0;
    while let Some(head) = directory
        .get(at..at + CENTRAL)
        .filter(|head| head[..4] == *b"PK\x01\x02")
    {
        let (name, extra, notes) = (u16_at(head, 28)?, u16_at(head, 30)?, u16_at(head, 32)?);
        if upto(&directory, at + CENTRAL, name) == MANIFEST.as_bytes() {
            return manifest_at(u32_u64_at(head, 42)?, Some((name, u32_u64_at(head, 20)?)))
                .and_then(|raw| version(&raw));
        }
        at += CENTRAL + name + extra + notes;
    }
    None
}

/// The song's version wherever its manifest can still be reached. It judges nothing.
pub(crate) fn learn_version(bytes: &[u8]) -> Option<i64> {
    learn_version_at(&bytes)
}

/// The manifest, when one can be read within the archive bounds via [`ReadAt`]. It judges nothing.
pub(crate) fn peek_at(source: &impl ReadAt) -> Option<Value> {
    let end = tail_at(source)?;
    if !MULTI_STEM.members.contains(&end.count) || end.directory > MULTI_STEM.directory as u64 {
        return None;
    }
    let size = source.len();
    let dir_end = size.checked_sub(END as u64)?;
    let from = dir_end.checked_sub(end.directory)?;
    let shift = from.checked_sub(end.start)?;
    let mut dir_buf = vec![0u8; end.directory as usize];
    source.read_exact_at(from, &mut dir_buf).ok()?;
    let entry = entries(&dir_buf)?
        .into_iter()
        .rfind(|entry| entry.name == MANIFEST.as_bytes())?;
    if entry.method != 0 || entry.size > MULTI_STEM.manifest as u64 {
        return None;
    }
    let at = entry.offset.checked_add(shift)?;
    let mut head = [0u8; LOCAL];
    source.read_exact_at(at, &mut head).ok()?;
    if head[..4] != *b"PK\x03\x04" {
        return None;
    }
    let (name_len, extra) = (u16_at(&head, 26)?, u16_at(&head, 28)?);
    let mut name_buf = vec![0u8; name_len];
    source
        .read_exact_at(at.checked_add(LOCAL as u64)?, &mut name_buf)
        .ok()?;
    if name_buf != entry.name {
        return None;
    }
    let body_at = at.checked_add((LOCAL + name_len + extra) as u64)?;
    let mut body = vec![0u8; entry.size as usize];
    source.read_exact_at(body_at, &mut body).ok()?;
    if crc32(&body) != entry.crc {
        return None;
    }
    json(&body, true).filter(Value::is_object)
}

/// The manifest, when one can be read within the bounds. It judges nothing.
pub(crate) fn peek(bytes: &[u8]) -> Option<Value> {
    peek_at(&bytes)
}

/// Whether the end record has a plain song's shape.
pub(crate) fn is_plain_at(source: &impl ReadAt) -> bool {
    tail_at(source).is_some_and(|end| end.within(&PLAIN, source.len()))
}

/// Whether the end record has a plain song's shape.
pub(crate) fn is_plain(bytes: &[u8]) -> bool {
    is_plain_at(&bytes)
}

/// One stored member in memory. Its CRC is not checked yet: a member's own hash is judged first.
#[derive(Clone, Copy)]
pub(crate) struct Member<'a> {
    pub bytes: &'a [u8],
    pub crc: u32,
}

impl Member<'_> {
    pub fn check_crc(&self) -> Checked<()> {
        if crc32(self.bytes) != self.crc {
            return damage("stored ZIP member CRC differs");
        }
        Ok(())
    }
}

/// Metadata and byte location of one validated STORED ZIP member inside a [`ReadAt`] archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredMember {
    pub data_offset: u64,
    pub size: u64,
    pub crc: u32,
}

/// Checks that the local header before a member says what the directory says.
pub(crate) fn check_local_at(
    source: &impl ReadAt,
    name: &str,
    stored: &StoredMember,
) -> Checked<()> {
    let mut header = vec![0u8; LOCAL + name.len()];
    let offset = stored.data_offset - header.len() as u64;
    if source.read_exact_at(offset, &mut header).is_err() {
        return damage("truncated stored ZIP header");
    }
    let (head, local_name) = header.split_at(LOCAL);
    let same = head[..4] == *b"PK\x03\x04"
        && u16_at(head, 6) == Some(0)
        && u16_at(head, 8) == Some(0)
        && u32_at(head, 14) == Some(stored.crc as usize)
        && u32_u64_at(head, 18) == Some(stored.size)
        && u32_u64_at(head, 22) == Some(stored.size)
        && u16_at(head, 26) == Some(name.len())
        && u16_at(head, 28) == Some(0)
        && local_name == name.as_bytes();
    if !same {
        return damage("stored ZIP range or local/central header mismatch");
    }
    Ok(())
}

/// Reads and validates the ZIP directory, local headers, and `manifest.json` from a [`ReadAt`] source
/// without loading any other member's payload into memory. With `later`, the other members' local headers are left to
/// [`check_local_at`], so that a source on a network is not asked for a few bytes at every member.
pub(crate) fn read_index_at(
    source: &impl ReadAt,
    bounds: &Bounds,
    later: bool,
) -> Checked<(Value, Vec<String>, BTreeMap<String, StoredMember>)> {
    let size = source.len();
    let end = tail_at(source);
    let Some(end) = end.as_ref().filter(|end| end.within(bounds, size)) else {
        let max_range = if bounds.members.end() > LARGE.members.end() {
            &MULTI_STEM.members
        } else {
            &LARGE.members
        };
        if let Some(end) = end.filter(|end| end.lists_no_song(size, max_range)) {
            return coded(
                Code::SceneCountOutOfRange,
                format!(
                    "the archive lists {} members; a song has 4 to {}",
                    end.count,
                    max_range.end()
                ),
            );
        }
        return damage("expected a bounded stored ZIP directory");
    };
    let mut dir_buf = vec![0u8; end.directory as usize];
    if source.read_exact_at(end.start, &mut dir_buf).is_err() {
        return damage("truncated stored ZIP directory");
    }
    let Some(mut entries) = entries(&dir_buf) else {
        return damage("the ZIP directory is damaged");
    };
    if entries.len() != end.count
        || entries
            .iter()
            .any(|entry| entry.method != 0 || entry.flags != 0)
    {
        return damage("expected a stored ZIP of unflagged members");
    }
    entries.sort_by_key(|entry| entry.offset);
    let (mut members, mut order, mut previous) =
        (BTreeMap::new(), Vec::with_capacity(entries.len()), 0u64);
    for entry in &entries {
        let Some(name) = std::str::from_utf8(entry.name)
            .ok()
            .filter(|name| name.is_ascii() && !name.contains('\0'))
        else {
            return damage("a ZIP member's name is not plain ASCII");
        };
        let local_total = LOCAL.saturating_add(entry.name.len());
        let Some(from) = entry.offset.checked_add(local_total as u64) else {
            return damage("stored ZIP range or local/central header mismatch");
        };
        let stored = StoredMember {
            data_offset: from,
            size: entry.size,
            crc: entry.crc,
        };
        if entry.compressed != entry.size {
            return damage("stored ZIP range or local/central header mismatch");
        }
        if !later || name == MANIFEST {
            check_local_at(source, name, &stored)?;
        }
        let to = from
            .checked_add(entry.size)
            .filter(|&to| entry.offset >= previous && to <= end.start);
        let Some(to) = to else {
            return damage("stored ZIP range or local/central header mismatch");
        };
        previous = to;
        order.push(name.to_owned());
        if members.insert(name.to_owned(), stored).is_some() {
            return damage("two ZIP members have one name");
        }
    }
    let Some(raw_meta) = members.remove(MANIFEST) else {
        return damage("expected a stored ZIP holding manifest.json");
    };
    if raw_meta.size > bounds.manifest as u64 {
        return damage(format!("the manifest exceeds {} bytes", bounds.manifest));
    }
    let mut raw_bytes = vec![0u8; raw_meta.size as usize];
    if source
        .read_exact_at(raw_meta.data_offset, &mut raw_bytes)
        .is_err()
    {
        return damage("truncated manifest.json");
    }
    if crc32(&raw_bytes) != raw_meta.crc {
        return damage("stored ZIP member CRC differs");
    }
    match json(&raw_bytes, true) {
        Some(manifest) => Ok((manifest, order, members)),
        None => damage("the manifest is not JSON in UTF-8"),
    }
}

/// A member of a 1.x archive. Where its bytes begin stands in its local header: see [`open_member_at`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenMember {
    pub local: u64,
    pub size: u64,
    pub crc: u32,
    /// Where the directory begins. No member reaches into it.
    before: u64,
}

/// Finds a member's bytes. Its local header may hold fields that the directory does not tell of.
pub(crate) fn open_member_at(source: &impl ReadAt, member: &OpenMember) -> Checked<StoredMember> {
    let mut head = [0u8; LOCAL];
    source
        .read_exact_at(member.local, &mut head)
        .map_err(|e| crate::Fault::Damage(e.to_string()))?;
    let skip = u16_at(&head, 26)
        .zip(u16_at(&head, 28))
        .map(|(name, extra)| (LOCAL + name + extra) as u64);
    let data_offset = skip
        .filter(|_| head[..4] == *b"PK\x03\x04")
        .and_then(|skip| member.local.checked_add(skip))
        .filter(|from| (from.checked_add(member.size)).is_some_and(|to| to <= member.before));
    let Some(data_offset) = data_offset else {
        return damage("invalid local file header");
    };
    Ok(StoredMember {
        data_offset,
        size: member.size,
        crc: member.crc,
    })
}

/// Reads the directory and the manifest of a 1.x archive, by the rules of `runepact-container`: a comment, more fields
/// and members that nothing names are allowed.
pub(crate) fn read_open_index_at(
    source: &impl ReadAt,
) -> Checked<(Vec<u8>, BTreeMap<String, OpenMember>)> {
    const COMMENT: u64 = u16::MAX as u64;
    let size = source.len();
    let read = |at: u64, len: u64| -> Checked<Vec<u8>> {
        if at.checked_add(len).is_none_or(|end| end > size) {
            return damage("truncated ZIP header");
        }
        let mut bytes = vec![0; len as usize];
        source
            .read_exact_at(at, &mut bytes)
            .map_err(|e| crate::Fault::Damage(e.to_string()))?;
        Ok(bytes)
    };
    // Most archives have no comment, and then one short read finds the end.
    let mut found = None;
    for reach in [END as u64, END as u64 + COMMENT] {
        let from = size.saturating_sub(reach);
        let tail = read(from, size - from)?;
        found = (0..(tail.len() + 1).saturating_sub(END))
            .rev()
            .find_map(|at| {
                let end = &tail[at..];
                let whole = end[..4] == *b"PK\x05\x06"
                    && u16_at(end, 20).map(|c| c + END) == Some(end.len());
                let (count, length) = (u16_at(end, 10)?, u32_u64_at(end, 12)?);
                whole.then_some((count, length, u32_u64_at(end, 16)?, from + at as u64))
            });
        if found.is_some() {
            break;
        }
    }
    let Some((count, length, start, end)) = found else {
        return damage("missing ZIP EOCD");
    };
    if start + length > end {
        return damage("central directory bounds invalid");
    }
    let directory = read(start, length)?;
    let (mut members, mut at) = (BTreeMap::new(), 0);
    for _ in 0..count {
        let fields = directory.get(at..at + CENTRAL).and_then(|head| {
            (head[..4] == *b"PK\x01\x02").then_some(())?;
            let sizes = (u32_u64_at(head, 20)?, u32_u64_at(head, 24)?);
            let lengths = (u16_at(head, 28)?, u16_at(head, 30)?, u16_at(head, 32)?);
            let crc = u32_at(head, 16)? as u32;
            Some((
                u16_at(head, 10)?,
                crc,
                sizes,
                lengths,
                u32_u64_at(head, 42)?,
            ))
        });
        let Some((method, crc, (stored, size), (name_len, extra, notes), local)) = fields else {
            return damage("invalid central directory header");
        };
        if method != 0 || stored != size {
            return damage("expected stored ZIP members");
        }
        let from = at + CENTRAL;
        let name = (directory.get(from..from + name_len)).and_then(|n| std::str::from_utf8(n).ok());
        let safe = |name: &&str| {
            !name.contains('\\') && !name.split('/').any(|part| matches!(part, "" | "." | ".."))
        };
        let Some(name) = name.filter(safe) else {
            return damage("unsafe or malformed archive member path");
        };
        let member = OpenMember {
            local,
            size,
            crc,
            before: start,
        };
        if members.insert(name.to_owned(), member).is_some() {
            return damage(format!("duplicate archive member '{name}'"));
        }
        at = from + name_len + extra + notes;
    }
    let Some(manifest) = members.remove(MANIFEST) else {
        return damage("archive lacks manifest.json");
    };
    let manifest = open_member_at(source, &manifest)?;
    let bytes = read(manifest.data_offset, manifest.size)?;
    if crc32(&bytes) != manifest.crc {
        return damage("CRC-32 mismatch on archive member 'manifest.json'");
    }
    Ok((bytes, members))
}

/// The manifest, its stored member order (by offset), and the other members by name.
pub(crate) fn read<'a>(
    bytes: &'a [u8],
    bounds: &Bounds,
) -> Checked<(Value, Vec<&'a str>, BTreeMap<&'a str, Member<'a>>)> {
    let (manifest, owned_order, stored_members) = read_index_at(&bytes, bounds, false)?;
    let mut order = Vec::with_capacity(owned_order.len());
    let mut members = BTreeMap::new();
    // Map owned names back to zero-copy slices in `bytes` via the directory/local names.
    // Wait: we can slice directly from `bytes`! Let's slice `name` directly from `bytes[data_offset - name.len() .. data_offset]`.
    let end = tail_at(&bytes).ok_or_else(|| crate::Fault::Damage("missing ZIP tail".into()))?;
    let dir = &bytes[end.start as usize..(end.start + end.directory) as usize];
    let mut parsed_entries =
        entries(dir).ok_or_else(|| crate::Fault::Damage("damaged ZIP directory".into()))?;
    parsed_entries.sort_by_key(|e| e.offset);
    for entry in parsed_entries {
        let name = std::str::from_utf8(entry.name)
            .map_err(|_| crate::Fault::Damage("a ZIP member's name is not plain ASCII".into()))?;
        order.push(name);
        if let Some(sm) = stored_members.get(name) {
            let start = sm.data_offset as usize;
            let stop = start + sm.size as usize;
            members.insert(
                name,
                Member {
                    bytes: &bytes[start..stop],
                    crc: sm.crc,
                },
            );
        }
    }
    Ok((manifest, order, members))
}

#[cfg(test)]
mod tests {
    use super::{CRC32_INIT, crc32, crc32_finalize, crc32_update};

    #[test]
    fn eight_bytes_at_a_time_give_the_same_crc_as_one() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        let data: Vec<u8> = (0..100u32).map(|i| ((i * i * 37) >> 3) as u8).collect();
        for from in 0..9 {
            for to in from..data.len() {
                let one = !data[from..to].iter().fold(u32::MAX, |crc, &b| {
                    (0..8).fold(crc ^ u32::from(b), |crc, _| {
                        (crc >> 1) ^ if crc & 1 == 1 { 0xEDB8_8320 } else { 0 }
                    })
                });
                assert_eq!(crc32(&data[from..to]), one, "{from}..{to}");
                // Streaming chunks of size 7 give identical CRC-32.
                let mut running = CRC32_INIT;
                for piece in data[from..to].chunks(7) {
                    running = crc32_update(running, piece);
                }
                assert_eq!(crc32_finalize(running), one, "chunked {from}..{to}");
            }
        }
    }
}
