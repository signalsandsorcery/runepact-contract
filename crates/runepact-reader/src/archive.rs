//! The stored ZIP a song is. Only what the format uses is read: no compression, no flags, no ZIP64, no comment.

use std::collections::BTreeMap;

use serde_json::Value;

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

fn u16_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_le_bytes(
        bytes.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// `bytes[at..at + len]`, cut at the end of the file.
fn upto(bytes: &[u8], at: usize, len: usize) -> &[u8] {
    let at = at.min(bytes.len());
    &bytes[at..at.saturating_add(len).min(bytes.len())]
}

pub(crate) fn crc32(bytes: &[u8]) -> u32 {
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
    let crc = eights.iter().fold(u32::MAX, |crc, eight| {
        let mixed = (u64::from_le_bytes(*eight) ^ u64::from(crc)).to_le_bytes();
        let parts = mixed.iter().zip(TABLE.iter().rev());
        parts.fold(0, |sum, (&byte, table)| sum ^ table[usize::from(byte)])
    });
    !rest.iter().fold(crc, |crc, &b| {
        (crc >> 8) ^ TABLE[0][usize::from(crc as u8 ^ b)]
    })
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

struct Tail {
    disks: usize,
    here: usize,
    count: usize,
    directory: usize,
    start: usize,
    comment: usize,
}

fn tail(bytes: &[u8]) -> Option<Tail> {
    let at = bytes.len().checked_sub(END)?;
    let end = &bytes[at..];
    if end[..4] != *b"PK\x05\x06" {
        return None;
    }
    Some(Tail {
        disks: u16_at(end, 4)? + u16_at(end, 6)?,
        here: u16_at(end, 8)?,
        count: u16_at(end, 10)?,
        directory: u32_at(end, 12)?,
        start: u32_at(end, 16)?,
        comment: u16_at(end, 20)?,
    })
}

impl Tail {
    fn within(&self, bounds: &Bounds, size: usize) -> bool {
        self.disks == 0
            && self.comment == 0
            && self.here == self.count
            && bounds.members.contains(&self.count)
            && (1..=bounds.directory).contains(&self.directory)
            // The two are the file's own words. Where a `usize` has 32 bits their sum can wrap round to the right one.
            && self.start.checked_add(self.directory) == Some(size - END)
    }

    /// The record is whole, but no song of 1 to 15 scenes has that many members.
    fn lists_no_song(&self, size: usize) -> bool {
        let any = Bounds {
            members: 0..=usize::MAX,
            directory: usize::MAX,
            manifest: 0,
        };
        self.within(&any, size) && !LARGE.members.contains(&self.count)
    }
}

struct Entry<'a> {
    name: &'a [u8],
    flags: usize,
    method: usize,
    crc: u32,
    compressed: usize,
    size: usize,
    offset: usize,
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
            compressed: u32_at(head, 20)?,
            size: u32_at(head, 24)?,
            offset: u32_at(head, 42)?,
        });
        at = from + name + extra + notes;
    }
    (at == directory.len()).then_some(found)
}

/// The song's version wherever its manifest can still be reached. It judges nothing.
pub(crate) fn learn_version(bytes: &[u8]) -> Option<i64> {
    let version = |raw: &[u8]| json(raw, false)?.get("proposalVersion")?.as_i64();
    let manifest_at = |offset: usize, named: Option<(usize, usize)>| -> Option<&[u8]> {
        let head = upto(bytes, offset, LOCAL);
        if head.len() == LOCAL && head[..4] == *b"PK\x03\x04" {
            let (flags, method) = (u16_at(head, 6)?, u16_at(head, 8)?);
            let (stored, name, extra) = (u32_at(head, 18)?, u16_at(head, 26)?, u16_at(head, 28)?);
            if upto(bytes, offset + LOCAL, name) == MANIFEST.as_bytes()
                && method == 0
                && flags & 8 == 0
            {
                return Some(upto(
                    bytes,
                    offset + LOCAL + name + extra,
                    stored.min(LARGE.manifest),
                ));
            }
        }
        let (name, stored) = named?;
        Some(upto(
            bytes,
            offset.saturating_add(LOCAL + name),
            stored.min(LARGE.manifest),
        ))
    };
    if let Some(found) = manifest_at(0, None).and_then(version) {
        return Some(found);
    }
    let end = tail(bytes)?;
    let directory = upto(bytes, end.start, end.directory.min(4 << 20));
    let mut at = 0;
    while let Some(head) = directory
        .get(at..at + CENTRAL)
        .filter(|head| head[..4] == *b"PK\x01\x02")
    {
        let (name, extra, notes) = (u16_at(head, 28)?, u16_at(head, 30)?, u16_at(head, 32)?);
        if upto(directory, at + CENTRAL, name) == MANIFEST.as_bytes() {
            return manifest_at(u32_at(head, 42)?, Some((name, u32_at(head, 20)?)))
                .and_then(version);
        }
        at += CENTRAL + name + extra + notes;
    }
    None
}

/// The manifest, when one can be read within the large bounds. It judges nothing.
pub(crate) fn peek(bytes: &[u8]) -> Option<Value> {
    let end = tail(bytes)?;
    if !LARGE.members.contains(&end.count) || end.directory > LARGE.directory {
        return None;
    }
    let from = (bytes.len() - END).checked_sub(end.directory)?;
    let shift = from.checked_sub(end.start)?;
    let entry = entries(&bytes[from..bytes.len() - END])?
        .into_iter()
        .rfind(|entry| entry.name == MANIFEST.as_bytes())?;
    if entry.method != 0 || entry.size > LARGE.manifest {
        return None;
    }
    let at = entry.offset.checked_add(shift)?;
    let head = bytes
        .get(at..at + LOCAL)
        .filter(|head| head[..4] == *b"PK\x03\x04")?;
    let (name, extra) = (u16_at(head, 26)?, u16_at(head, 28)?);
    let from = at + LOCAL + name + extra;
    let body = bytes.get(from..from + entry.size)?;
    if bytes.get(at + LOCAL..at + LOCAL + name)? != entry.name || crc32(body) != entry.crc {
        return None;
    }
    json(body, true).filter(Value::is_object)
}

/// Whether the end record has a plain song's shape.
pub(crate) fn is_plain(bytes: &[u8]) -> bool {
    tail(bytes).is_some_and(|end| end.within(&PLAIN, bytes.len()))
}

/// One stored member. Its CRC is not checked yet: a member's own hash is judged first.
#[derive(Clone, Copy)]
pub(crate) struct Member<'a> {
    pub bytes: &'a [u8],
    crc: u32,
}

impl Member<'_> {
    pub fn check_crc(&self) -> Checked<()> {
        if crc32(self.bytes) != self.crc {
            return damage("stored ZIP member CRC differs");
        }
        Ok(())
    }
}

/// The manifest, its stored member order (by offset), and the other members by name.
pub(crate) fn read<'a>(
    bytes: &'a [u8],
    bounds: &Bounds,
) -> Checked<(Value, Vec<&'a str>, BTreeMap<&'a str, Member<'a>>)> {
    let end = tail(bytes);
    let Some(end) = end.as_ref().filter(|end| end.within(bounds, bytes.len())) else {
        // A whole end record with a number of members no song has is a wrong number of scenes, not damage.
        if let Some(end) = end.filter(|end| end.lists_no_song(bytes.len())) {
            return coded(
                Code::SceneCountOutOfRange,
                format!(
                    "the archive lists {} members; a song has 4 to 258",
                    end.count
                ),
            );
        }
        return damage("expected a bounded stored ZIP directory");
    };
    let Some(mut entries) = entries(&bytes[end.start..end.start + end.directory]) else {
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
        (BTreeMap::new(), Vec::with_capacity(entries.len()), 0);
    for entry in &entries {
        let Some(name) = std::str::from_utf8(entry.name)
            .ok()
            .filter(|name| name.is_ascii() && !name.contains('\0'))
        else {
            return damage("a ZIP member's name is not plain ASCII");
        };
        let Some(head) = bytes.get(entry.offset..entry.offset + LOCAL) else {
            return damage("truncated stored ZIP header");
        };
        let from = entry.offset + LOCAL + entry.name.len();
        let same = head[..4] == *b"PK\x03\x04"
            && u16_at(head, 6) == Some(0)
            && u16_at(head, 8) == Some(0)
            && u32_at(head, 14) == Some(entry.crc as usize)
            && u32_at(head, 18) == Some(entry.compressed)
            && u32_at(head, 22) == Some(entry.size)
            && u16_at(head, 26) == Some(entry.name.len())
            && u16_at(head, 28) == Some(0)
            && upto(bytes, entry.offset + LOCAL, entry.name.len()) == entry.name;
        // Checked, because with a 32-bit `usize` a size near 4 GiB would wrap round and seem to fit.
        let to = from
            .checked_add(entry.size)
            .filter(|to| same && entry.offset >= previous && *to <= end.start);
        let Some(to) = to else {
            return damage("stored ZIP range or local/central header mismatch");
        };
        previous = to;
        let member = Member {
            bytes: &bytes[from..previous],
            crc: entry.crc,
        };
        order.push(name);
        if members.insert(name, member).is_some() {
            return damage("two ZIP members have one name");
        }
    }
    let Some(raw) = members.remove(MANIFEST) else {
        return damage("expected a stored ZIP holding manifest.json");
    };
    if raw.bytes.len() > bounds.manifest {
        return damage(format!("the manifest exceeds {} bytes", bounds.manifest));
    }
    raw.check_crc()?;
    match json(raw.bytes, true) {
        Some(manifest) => Ok((manifest, order, members)),
        None => damage("the manifest is not JSON in UTF-8"),
    }
}

#[cfg(test)]
mod tests {
    use super::crc32;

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
            }
        }
    }
}
