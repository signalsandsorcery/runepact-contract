//! Bounded-RAM random-access `.sasplay` streaming reader [`StreamingSong`] backed by [`ReadAt`] and an LRU block cache.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use runepact_container::PROGRESSIVE_CHUNK_BYTES;
use runepact_core::{ArtistPact, BakedAudioAsset, JoinCurve};
use scriptorium_codec::qoa::{self, QOA_FRAME_LEN, QoaHeader};
use scriptorium_flac::{DecodedFrame, FlacError, StreamInfo, decode_frame_at, parse_stream_info};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::archive::{self, CRC32_INIT, LARGE, MULTI_STEM, OpenMember, PLAIN, StoredMember};
use crate::rules::{
    FLAC_BLOCK, JOIN_FRAMES, LARGE_ARCHIVE, LARGE_JOIN_FRAMES, LARGE_SCENE_FRAMES, MAX_PROVENANCE,
    MULTI_STEM_V1, PROVENANCE, ParsedStemSpec, QOA_BLOCK, QOA_STEMS_V1, ROUTE_FRAMES, SCENE_FRAMES,
    alternates as alternates_of, bindings, check_wav_header_44, classify_assets,
    declares_extension, endpoint, field, flac_fault, format_gate, list, lists, member_rules,
    object, parse_all_stem_descriptors, parse_chunk_table_meta, parse_flac_profile_metadata,
    parse_qoa_profile_header, play_order, text, trims_by_lengths, validate_provenance_bytes, whole,
};
use crate::seam::{SEAM_FRAMES, Seam, SeamScan};
use crate::song::{
    AudioCodec, CHANNELS, Edge, ParsedSceneMeta, RATE, Stay, parse_scene_meta, stay_frames,
};
use crate::v1_open::{self, JoinSound};
use crate::vfs::{ReadAt, ReadAtError};
use crate::{Checked, Code, Fault, Limits, Refusal, coded, damage};

/// Streaming SHA-256 / CRC-32 verification chunk size (64 KiB).
const HASH_CHUNK_BYTES: usize = 64 * 1024;
/// Initial byte window for decoding a single compressed FLAC frame (~32 KiB covers 4096-sample 16-bit stereo).
const INITIAL_FLAC_WINDOW: usize = 32 * 1024;
/// Hard ceiling for a single FLAC frame byte window (512 KiB covers 65536-sample verbatim stereo + headers).
const MAX_FLAC_WINDOW: usize = 512 * 1024;
/// Block size in frames used when caching uncompressed v2 WAV members.
const WAV_CACHE_BLOCK_FRAMES: u64 = 4096;
/// Block size in frames of the sound that the reader makes itself. Most FLAC frames are as long.
const MADE_BLOCK_FRAMES: u64 = 4096;

/// Identifies an audio entry in a [`StreamingSong`] by its 0-based index, archive path, or manifest asset id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryRef<'a> {
    /// Zero-based index into [`StreamingSong::entries`].
    Index(usize),
    /// Archive member path (such as `"audio/clip-a.flac"`) or manifest asset id (such as `"clip-a"`).
    Name(&'a str),
}

impl From<usize> for EntryRef<'_> {
    fn from(index: usize) -> Self {
        EntryRef::Index(index)
    }
}

impl<'a> From<&'a str> for EntryRef<'a> {
    fn from(name: &'a str) -> Self {
        EntryRef::Name(name)
    }
}

impl<'a> From<&'a String> for EntryRef<'a> {
    fn from(name: &'a String) -> Self {
        EntryRef::Name(name.as_str())
    }
}

/// Public metadata for one streamable audio member in a [`StreamingSong`].
///
/// A Runepact 1.x song also has sound that the reader makes from its members when it is asked for it: a scene that is the
/// sum of several, and a join that is a fade. Such an entry has no name and no path, and stores 0 bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioEntryInfo {
    /// Zero-based index in [`StreamingSong::entries`].
    pub index: usize,
    /// Manifest asset identifier (such as `"clip-a"`).
    pub asset_id: String,
    /// Archive member path (such as `"audio/clip-a.flac"` or `"audio/stem-drums.qoa"`).
    pub path: String,
    /// Stored audio codec (`Wav`, `Flac`, or `Qoa`).
    pub codec: AudioCodec,
    /// Native channel count stored in the member (`1` or `2`).
    pub channels: u8,
    /// Total sample frames per channel.
    pub frames: u64,
    /// Compressed/stored byte length inside the `.sasplay` archive.
    pub stored_bytes: u64,
}

/// Metadata and routing descriptor for a discrete stem layer in a [`StreamingSong`] (`"multi-stem-v1"`).
#[derive(Clone, Debug, PartialEq)]
pub struct StreamingStemLayer {
    /// Stable stem identifier within the scene or join (such as `"drums"` or `"ambience"`).
    pub id: String,
    /// Musical role (such as `"drums"`, `"bass"`, `"melody"`, `"ambience"`).
    pub role: String,
    /// Manifest asset identifier backing this stem.
    pub asset_id: String,
    /// Zero-based audio entry index for [`StreamingSong::read_audio_frames`].
    pub entry_index: usize,
    /// Archive member path (such as `"audio/stem-explore-drums.qoa"`).
    pub path: String,
    /// Stored audio codec.
    pub codec: AudioCodec,
    /// Native channel count (`1` or `2`).
    pub channels: u8,
    /// Frame length (synchronized with the parent scene or join).
    pub frames: u64,
    /// Optional target mixer or 3D spatial bus identifier.
    pub bus: Option<String>,
    /// Optional ducking group identifier.
    pub ducking_group: Option<String>,
    /// Default trim gain in decibels (`-96.0..=24.0`).
    pub gain_db: f64,
    /// Whether this stem starts muted until enabled by the host game engine.
    pub muted_by_default: bool,
}

/// Metadata for one scene in a [`StreamingSong`].
#[derive(Clone, Debug, PartialEq)]
pub struct StreamingScene {
    /// Stable scene identifier.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Tempo in BPM, when given by the manifest.
    pub bpm: Option<f64>,
    /// Primary manifest asset identifier.
    pub asset_id: String,
    /// Zero-based audio entry index for [`StreamingSong::read_audio_frames`].
    pub entry_index: usize,
    /// Primary archive member path.
    pub path: String,
    /// Total length of the scene in frames.
    pub frames: u64,
    meta: ParsedSceneMeta,
    stems: Vec<StreamingStemLayer>,
}

impl StreamingScene {
    /// Optional semantic tags (such as `"intro"`, `"explore"`, `"combat"`, `"outro"`).
    pub fn tags(&self) -> &[String] {
        &self.meta.tags
    }

    /// Optional normalized perceptual energy in `[0.0, 1.0]`.
    pub fn energy(&self) -> Option<f64> {
        self.meta.energy
    }

    /// Optional normalized valence/mood in `[0.0, 1.0]`.
    pub fn valence(&self) -> Option<f64> {
        self.meta.valence
    }

    /// Optional beat or downbeat frame positions for variable-tempo recordings.
    pub fn beat_frames(&self) -> &[usize] {
        &self.meta.beat_frames
    }

    /// Optional pre-entry pickup (anacrusis) length in frames.
    pub fn pickup_frames(&self) -> usize {
        self.meta.pickup_frames
    }

    /// Optional post-exit decay/reverb tail length in frames.
    pub fn tail_frames(&self) -> usize {
        self.meta.tail_frames
    }

    /// Discrete audio stem layers when `"multi-stem-v1"` is declared.
    pub fn stems(&self) -> &[StreamingStemLayer] {
        &self.stems
    }

    /// Finds a stem layer by exact `id`, or by `role` if no `id` matches.
    pub fn stem(&self, id_or_role: &str) -> Option<&StreamingStemLayer> {
        self.stems
            .iter()
            .find(|s| s.id == id_or_role)
            .or_else(|| self.stems.iter().find(|s| s.role == id_or_role))
    }
}

/// Metadata for a transition join between two [`Edge`]s in a [`StreamingSong`].
#[derive(Clone, Debug, PartialEq)]
pub struct StreamingJoin {
    /// Audio entry index in [`StreamingSong::entries`], or `None` for a synthesized self-loop seam or a cut.
    pub entry_index: Option<usize>,
    /// Length of the join audio in frames.
    pub frames: u64,
    /// Frame at which the outgoing scene stops.
    pub leave_at: usize,
    /// Frame at which the incoming scene starts.
    pub enter_at: usize,
    stems: Vec<StreamingStemLayer>,
    seam_samples: Option<Box<[f32]>>,
}

impl StreamingJoin {
    /// Discrete audio stem layers for this join when `"multi-stem-v1"` provides transition stems.
    pub fn stems(&self) -> &[StreamingStemLayer] {
        &self.stems
    }

    /// Finds a join stem layer by exact `id`, or by `role` if no `id` matches.
    pub fn stem(&self, id_or_role: &str) -> Option<&StreamingStemLayer> {
        self.stems
            .iter()
            .find(|s| s.id == id_or_role)
            .or_else(|| self.stems.iter().find(|s| s.role == id_or_role))
    }
}

#[derive(Clone, Copy, Debug)]
struct FlacAnchor {
    sample_offset: u64,
    rel_byte_offset: u64,
    frame_number: Option<u64>,
}

#[derive(Clone, Debug)]
enum EntryCodecState {
    /// Nothing of the member has been read: its first chunk says the rest.
    Unread,
    Wav,
    Flac {
        info: StreamInfo,
        audio_offset: u64,
        anchors: Vec<FlacAnchor>,
    },
    Qoa {
        header: QoaHeader,
    },
    /// The sum of these entries.
    Mix(Box<[usize]>),
    /// The end of one entry over the start of another.
    Fade {
        from: Option<usize>,
        to: Option<usize>,
        curve: JoinCurve,
    },
}

#[derive(Clone, Debug)]
struct EntryBackend {
    info: AudioEntryInfo,
    stored: StoredMember,
    expected_sha256: String,
    chunks: Vec<(String, u64, usize)>,
    integrity_verified: bool,
    codec_state: EntryCodecState,
    /// Where to find a 1.x member, until it is first read.
    member: Option<OpenMember>,
}

/// One checked piece of a member.
#[derive(Debug)]
struct Piece {
    entry: usize,
    index: usize,
    bytes: Vec<u8>,
}

/// Reads the members of a 1.x song in pieces of 1 MiB and checks each against its own SHA-256 before anything of it is
/// decoded. A piece ends in the middle of a FLAC frame, so an entry holds two while it is read across their border, and
/// one otherwise.
#[derive(Debug)]
struct Pieces {
    /// The one that was read last comes last.
    held: Vec<Piece>,
    /// How many entries may hold some at a time.
    most: usize,
    running: BTreeMap<usize, Running>,
    /// Entries that are not what the manifest says as a whole, and why.
    wrong: BTreeMap<usize, (Code, String)>,
}

impl Pieces {
    fn read(
        &mut self,
        source: &impl ReadAt,
        entry: usize,
        backend: &Checks<'_>,
        offset: u64,
        out: &mut [u8],
    ) -> Checked<()> {
        let piece = PROGRESSIVE_CHUNK_BYTES as u64;
        let end = offset + out.len() as u64;
        if end > backend.stored.size {
            return damage("a read past the end of a member");
        }
        if out.is_empty() {
            return Ok(());
        }
        let (first, last) = ((offset / piece) as usize, ((end - 1) / piece) as usize);
        for index in first..=last {
            let begins = index as u64 * piece;
            let bytes = self.load(source, entry, backend, index)?;
            let (from, to) = (offset.max(begins), end.min(begins + piece));
            out[(from - offset) as usize..(to - offset) as usize]
                .copy_from_slice(&bytes[(from - begins) as usize..(to - begins) as usize]);
        }
        (self.held).retain(|held| held.entry != entry || (first..=last).contains(&held.index));
        Ok(())
    }

    fn load(
        &mut self,
        source: &impl ReadAt,
        entry: usize,
        backend: &Checks<'_>,
        index: usize,
    ) -> Checked<&[u8]> {
        if let Some((code, message)) = self.wrong.get(&entry) {
            return coded(*code, message.clone());
        }
        let is = |held: &Piece| (held.entry, held.index) == (entry, index);
        let piece = if let Some(at) = self.held.iter().position(is) {
            self.held.remove(at)
        } else {
            self.make_room(entry);
            let (hash, _, count) = &backend.chunks[index];
            let mut bytes = vec![0; *count];
            let at = backend.stored.data_offset + (index * PROGRESSIVE_CHUNK_BYTES) as u64;
            source
                .read_exact_at(at, &mut bytes)
                .map_err(|e| Fault::Damage(e.to_string()))?;
            if crate::rules::hex(&bytes) != *hash {
                let message = format!("{} piece {index} does not match its sha256", backend.asset);
                return coded(Code::MemberHashMismatch, message);
            }
            self.check_whole(entry, backend, index, &bytes)?;
            Piece {
                entry,
                index,
                bytes,
            }
        };
        self.held.push(piece);
        Ok(&self.held[self.held.len() - 1].bytes)
    }

    fn make_room(&mut self, entry: usize) {
        let mut others: Vec<usize> = Vec::new();
        for held in self.held.iter().rev() {
            if held.entry != entry && !others.contains(&held.entry) {
                others.push(held.entry);
            }
        }
        others.truncate(self.most - 1);
        (self.held).retain(|held| held.entry == entry || others.contains(&held.entry));
    }

    /// An entry that is read in order is also held against its own SHA-256 and CRC-32, before its last piece sounds.
    fn check_whole(
        &mut self,
        entry: usize,
        backend: &Checks<'_>,
        index: usize,
        bytes: &[u8],
    ) -> Checked<()> {
        let running = self.running.entry(entry).or_insert_with(Running::new);
        if running.next != index {
            return Ok(());
        }
        running.take(bytes);
        if running.next < backend.chunks.len() {
            return Ok(());
        }
        let (code, message) = if running.sha256() != *backend.sha256 {
            let message = format!("{}: the member is not the one its pin names", backend.asset);
            (Code::MemberHashMismatch, message)
        } else if archive::crc32_finalize(running.crc) != backend.stored.crc {
            let message = format!("CRC-32 mismatch on archive member '{}'", backend.asset);
            (Code::ArchiveMalformed, message)
        } else {
            return Ok(());
        };
        self.wrong.insert(entry, (code, message.clone()));
        coded(code, message)
    }
}

/// What a member is held against.
struct Checks<'a> {
    asset: &'a str,
    stored: &'a StoredMember,
    chunks: &'a [(String, u64, usize)],
    sha256: &'a str,
}

/// One member as a source of its own: checked piece by piece, or as it is if it was checked as a whole.
struct MemberSource<'a, R> {
    source: &'a R,
    entry: usize,
    checks: Checks<'a>,
    pieces: Option<RefCell<&'a mut Pieces>>,
    /// Why the last read failed. The FLAC reader does not tell.
    fault: RefCell<Option<Fault>>,
}

impl<'a, R: ReadAt> MemberSource<'a, R> {
    fn new(
        source: &'a R,
        entry: usize,
        checks: Checks<'a>,
        pieces: Option<&'a mut Pieces>,
    ) -> Self {
        let pieces = pieces.filter(|_| !checks.chunks.is_empty());
        Self {
            source,
            entry,
            checks,
            pieces: pieces.map(RefCell::new),
            fault: RefCell::new(None),
        }
    }

    fn frame_at(&self, info: &StreamInfo, at: u64, scratch: &mut Vec<u8>) -> Checked<DecodedFrame> {
        let whole = StoredMember {
            data_offset: 0,
            ..*self.checks.stored
        };
        read_one_flac_frame_at(self, &whole, info, at, scratch).map_err(|error| {
            (self.fault.take()).unwrap_or_else(|| flac_fault(self.checks.asset, &error))
        })
    }
}

impl<R: ReadAt> ReadAt for MemberSource<'_, R> {
    fn len(&self) -> u64 {
        self.checks.stored.size
    }

    fn read_exact_at(&self, offset: u64, out: &mut [u8]) -> Result<(), ReadAtError> {
        let Some(pieces) = &self.pieces else {
            let at = self.checks.stored.data_offset + offset;
            return self.source.read_exact_at(at, out);
        };
        let mut pieces = pieces.borrow_mut();
        let read = pieces.read(self.source, self.entry, &self.checks, offset, out);
        read.map_err(|fault| {
            *self.fault.borrow_mut() = Some(fault);
            ReadAtError::Custom("a piece of the song could not be read".into())
        })
    }
}

#[derive(Clone, Debug)]
struct CachedBlock {
    start_frame: u64,
    frames: u32,
    samples: Box<[f32]>,
    stamp: u64,
}

impl CachedBlock {
    fn byte_size(&self) -> usize {
        self.samples.len() * std::mem::size_of::<f32>()
    }
}

/// Bounded-RAM LRU decoded-block cache keyed by `(entry_index, block_start_frame)`.
#[derive(Clone, Debug)]
struct BlockCache {
    budget_bytes: usize,
    used_bytes: usize,
    clock: u64,
    blocks: BTreeMap<(usize, u64), CachedBlock>,
    lru: BTreeMap<u64, (usize, u64)>,
    hits: u64,
    misses: u64,
}

impl BlockCache {
    fn new(budget_bytes: usize) -> Self {
        Self {
            budget_bytes,
            used_bytes: 0,
            clock: 0,
            blocks: BTreeMap::new(),
            lru: BTreeMap::new(),
            hits: 0,
            misses: 0,
        }
    }

    fn clear(&mut self) {
        self.blocks.clear();
        self.lru.clear();
        self.used_bytes = 0;
    }

    /// Looks up a cached block for `entry_index` covering `target_frame`, updating its LRU timestamp on hit
    /// and copying up to `max_frames` frames into `dst`.
    fn copy_if_cached(
        &mut self,
        entry_index: usize,
        target_frame: u64,
        channels: usize,
        dst: &mut [f32],
    ) -> Option<usize> {
        let candidate_key = self
            .blocks
            .range((entry_index, 0)..=(entry_index, target_frame))
            .next_back()
            .and_then(|(&key, block)| {
                (target_frame < block.start_frame + u64::from(block.frames)).then_some(key)
            })?;

        self.hits += 1;
        self.clock += 1;
        let new_stamp = self.clock;
        let block = self
            .blocks
            .get_mut(&candidate_key)
            .expect("candidate key exists");
        self.lru.remove(&block.stamp);
        block.stamp = new_stamp;
        self.lru.insert(new_stamp, candidate_key);

        let offset_in_block = (target_frame - block.start_frame) as usize;
        let avail_frames = (block.frames as usize) - offset_in_block;
        let copy_frames = avail_frames.min(dst.len() / channels);
        let src_start = offset_in_block * channels;
        let src_end = src_start + copy_frames * channels;
        dst[..copy_frames * channels].copy_from_slice(&block.samples[src_start..src_end]);
        Some(copy_frames)
    }

    fn insert(&mut self, entry_index: usize, start_frame: u64, frames: u32, samples: Box<[f32]>) {
        let cost = samples.len() * std::mem::size_of::<f32>();
        if cost == 0 || cost > self.budget_bytes {
            return;
        }
        let key = (entry_index, start_frame);
        if let Some(old) = self.blocks.remove(&key) {
            self.lru.remove(&old.stamp);
            self.used_bytes = self.used_bytes.saturating_sub(old.byte_size());
        }
        while self.used_bytes + cost > self.budget_bytes {
            let Some((_, oldest_key)) = self.lru.pop_first() else {
                break;
            };
            if let Some(evicted) = self.blocks.remove(&oldest_key) {
                self.used_bytes = self.used_bytes.saturating_sub(evicted.byte_size());
            }
        }
        self.clock += 1;
        let stamp = self.clock;
        self.lru.insert(stamp, key);
        self.blocks.insert(
            key,
            CachedBlock {
                start_frame,
                frames,
                samples,
                stamp,
            },
        );
        self.used_bytes += cost;
    }
}

/// Bounded-RAM streaming `.sasplay` song backed by any [`ReadAt`] random-access source and an LRU decoded-block cache.
#[derive(Debug)]
pub struct StreamingSong<R> {
    source: R,
    format_version: u8,
    id: String,
    scenes: Vec<StreamingScene>,
    order: Vec<usize>,
    stay: Option<Stay>,
    final_silence_frames: usize,
    joins: BTreeMap<(Edge, Edge), StreamingJoin>,
    /// The other joins of a way, where it has several.
    alternates: BTreeMap<(Edge, Edge), Vec<StreamingJoin>>,
    multi_stem: bool,
    qoa_stems: bool,
    pact: ArtistPact,
    entries: Vec<AudioEntryInfo>,
    backends: Vec<EntryBackend>,
    by_path: BTreeMap<String, usize>,
    by_asset: BTreeMap<String, usize>,
    cache: BlockCache,
    scratch: Vec<u8>,
    by_chunk: Option<ByChunk>,
    pieces: Option<Pieces>,
}

/// The state of an entry's whole-member checks while its chunks are read in order.
#[derive(Clone, Debug)]
struct Running {
    next: usize,
    sha: Sha256,
    crc: u32,
}

impl Running {
    fn new() -> Self {
        Self {
            next: 0,
            sha: Sha256::new(),
            crc: CRC32_INIT,
        }
    }

    fn take(&mut self, bytes: &[u8]) {
        self.next += 1;
        self.sha.update(bytes);
        self.crc = archive::crc32_update(self.crc, bytes);
    }

    fn sha256(&self) -> String {
        let digest = self.sha.clone().finalize();
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// Reads a large song's sound a chunk at a time. One checked chunk is held, at most 1 MiB.
#[derive(Debug, Default)]
struct ByChunk {
    /// The entry and the number of the chunk in `bytes`.
    held: Option<(usize, usize)>,
    bytes: Vec<u8>,
    /// Where the last FLAC frame that was decoded from `bytes` ends: a sample, and a place in `bytes`.
    after: Option<(u64, usize)>,
    running: BTreeMap<usize, Running>,
    /// The entry whose own checksum was wrong, and why. What it had left may sound, and nothing after it.
    ended: Option<(usize, Code, String)>,
}

/// A chunk's place: its number, its first sample, its first byte in the member and what follows it.
struct Place {
    index: usize,
    first: u64,
    from: u64,
    next_first: u64,
}

impl ByChunk {
    fn place(backend: &EntryBackend, frame: u64) -> Place {
        let index = (backend
            .chunks
            .partition_point(|(_, first, _)| *first <= frame))
        .max(1)
            - 1;
        let before = &backend.chunks[..index];
        Place {
            index,
            first: backend.chunks[index].1,
            from: before.iter().map(|(_, _, count)| *count as u64).sum(),
            next_first: (backend.chunks.get(index + 1)).map_or(backend.info.frames, |c| c.1),
        }
    }

    fn goes_on(&self, entry: usize, frame: u64, backends: &[EntryBackend]) -> Checked<()> {
        let Some((ended, code, message)) = &self.ended else {
            return Ok(());
        };
        let last = backends[*ended]
            .chunks
            .last()
            .map_or(0, |(_, first, _)| *first);
        if entry == *ended && frame >= last {
            return Ok(());
        }
        coded(*code, message.clone())
    }

    /// Reads a chunk and checks it, unless it is the one that is held.
    fn load(
        &mut self,
        source: &impl ReadAt,
        entry: usize,
        backend: &EntryBackend,
        place: &Place,
    ) -> Checked<()> {
        if self.held == Some((entry, place.index)) {
            return Ok(());
        }
        let (hash, _, count) = &backend.chunks[place.index];
        (self.held, self.after) = (None, None);
        self.bytes.resize(*count, 0);
        source
            .read_exact_at(backend.stored.data_offset + place.from, &mut self.bytes)
            .map_err(|e| Fault::Damage(e.to_string()))?;
        let asset = &backend.info.asset_id;
        if crate::rules::hex(&self.bytes) != *hash {
            return coded(
                Code::ChunkHashMismatch,
                format!("{asset} chunk {} does not match its sha256", place.index),
            );
        }
        self.held = Some((entry, place.index));
        let running = self.running.entry(entry).or_insert_with(Running::new);
        if running.next != place.index {
            return Ok(());
        }
        running.take(&self.bytes);
        if running.next < backend.chunks.len() {
            return Ok(());
        }
        if running.sha256() != backend.expected_sha256 {
            let message = format!("{asset}: the member is not the one its pin names");
            self.ended = Some((entry, Code::MemberHashMismatch, message));
        } else if archive::crc32_finalize(running.crc) != backend.stored.crc {
            let message = "stored ZIP member CRC differs".to_owned();
            self.ended = Some((entry, Code::ArchiveMalformed, message));
        }
        Ok(())
    }

    /// Reads what the member's first chunk says of the whole.
    fn head(
        &mut self,
        source: &impl ReadAt,
        entry: usize,
        backend: &mut EntryBackend,
    ) -> Checked<()> {
        archive::check_local_at(source, &backend.info.path, &backend.stored)?;
        self.load(source, entry, backend, &Self::place(backend, 0))?;
        let (asset, frames) = (&backend.info.asset_id, backend.info.frames);
        backend.codec_state = match backend.info.codec {
            AudioCodec::Flac => {
                let (info, _, audio) =
                    parse_flac_profile_metadata(asset, &self.bytes, frames, false)?;
                EntryCodecState::Flac {
                    info,
                    audio_offset: audio as u64,
                    anchors: Vec::new(),
                }
            }
            AudioCodec::Qoa => {
                let Some(head) = self.bytes.first_chunk::<16>() else {
                    return coded(
                        Code::QoaMemberInvalid,
                        format!("{asset}: truncated QOA header"),
                    );
                };
                let header =
                    parse_qoa_profile_header(asset, head, backend.stored.size, frames, false)?;
                EntryCodecState::Qoa { header }
            }
            AudioCodec::Wav => return damage(format!("{asset}: a large song holds no WAV")),
        };
        Ok(())
    }

    /// The block with `frame`, from its chunk alone.
    fn decode(
        &mut self,
        source: &impl ReadAt,
        entry: usize,
        backend: &mut EntryBackend,
        frame: u64,
    ) -> Checked<(u64, u32, Box<[f32]>)> {
        if matches!(backend.codec_state, EntryCodecState::Unread) {
            self.head(source, entry, backend)?;
        }
        let place = Self::place(backend, frame);
        self.load(source, entry, backend, &place)?;
        let asset = &backend.info.asset_id;
        let table = |why: String| {
            let index = place.index;
            coded(
                Code::ChunkTableInvalid,
                format!("{asset} chunk {index} {why}"),
            )
        };
        match &backend.codec_state {
            EntryCodecState::Flac {
                info, audio_offset, ..
            } => {
                let begins = if place.index == 0 {
                    *audio_offset as usize
                } else {
                    0
                };
                let (mut sample, mut at) = (self.after.filter(|(sample, _)| *sample <= frame))
                    .unwrap_or((place.first, begins));
                loop {
                    let found = match decode_frame_at(&self.bytes, info, at) {
                        Ok(found) => found,
                        Err(_) if sample == place.first && place.index > 0 => {
                            return table(format!(
                                "does not start on the frame holding sample {sample}"
                            ));
                        }
                        Err(FlacError::Truncated) if place.index + 1 < backend.chunks.len() => {
                            return table("does not end where a frame ends".into());
                        }
                        Err(error) => return Err(flac_fault(asset, &error)),
                    };
                    let says = if found.by_sample {
                        found.number
                    } else {
                        found.number.saturating_mul(u64::from(info.min_block_size))
                    };
                    if says != sample {
                        if sample == place.first {
                            return table(format!("starts on sample {says}, expected {sample}"));
                        }
                        return coded(
                            Code::FlacDecodeMismatch,
                            format!("{asset}: FLAC frame {says} out of order (expected {sample})"),
                        );
                    }
                    at += found.byte_len;
                    let next = sample + u64::from(found.frame_samples);
                    if next > place.next_first
                        || (next == place.next_first) != (at == self.bytes.len())
                    {
                        if place.index + 1 < backend.chunks.len() {
                            return table("does not end where a frame ends".into());
                        }
                        return coded(
                            Code::FlacDecodeMismatch,
                            format!("{asset}: FLAC stream frame length mismatch"),
                        );
                    }
                    self.after = Some((next, at));
                    if frame < next {
                        let samples = (found.channels[0].iter().zip(&found.channels[1]))
                            .flat_map(|(&l, &r)| [l, r].map(|s| s as f32 * (1.0 / 32_768.0)))
                            .collect();
                        return Ok((sample, found.frame_samples, samples));
                    }
                    sample = next;
                }
            }
            EntryCodecState::Qoa { header } => {
                let from = frame - frame % QOA_FRAME_LEN as u64;
                let byte = |sample: u64| qoa::frame_byte_offset(header.channels, sample as u32);
                if place.index > 0 && byte(place.first).map(|b| b as u64) != Ok(place.from) {
                    return table(format!(
                        "does not start on the QOA frame holding sample {}",
                        place.first
                    ));
                }
                let mismatch =
                    |why: String| coded(Code::QoaDecodeMismatch, format!("{asset}: {why}"));
                let at = match byte(from) {
                    Ok(at) => (at as u64 - place.from) as usize,
                    Err(error) => return mismatch(error.to_string()),
                };
                let Some(bytes) = self.bytes.get(at..) else {
                    return mismatch("truncated QOA frame".into());
                };
                let mut planar = vec![Vec::new(); CHANNELS];
                let want = (backend.info.frames - from).min(QOA_FRAME_LEN as u64) as usize;
                match qoa::decode_frame(bytes, header, &mut planar) {
                    Ok((got, _)) if got == want => {}
                    Ok((got, _)) => {
                        return mismatch(format!("QOA frame held {got} samples, expected {want}"));
                    }
                    Err(error) => return mismatch(error.to_string()),
                }
                let samples = planar[0].iter().zip(&planar[1]).flat_map(|(&l, &r)| [l, r]);
                Ok((from, want as u32, samples.collect()))
            }
            _ => damage(format!("{asset}: its header was not read")),
        }
    }
}

/// Opens a `.sasplay` archive for bounded-RAM random-access streaming within default [`Limits`].
///
/// Validates the stored ZIP directory, `manifest.json`, contract rules, audio headers (`STREAMINFO` / `SEEKTABLE` /
/// QOA / WAV), chunk boundaries, and streaming 64 KiB SHA-256 + CRC-32 hashes without loading or decoding full audio
/// payloads into memory. Decoded blocks are cached up to `cache_budget_bytes`.
pub fn open_streaming<R: ReadAt>(
    source: R,
    cache_budget_bytes: usize,
) -> Result<StreamingSong<R>, Refusal> {
    open_streaming_with(source, cache_budget_bytes, &Limits::default())
}

/// [`open_streaming`] with custom player [`Limits`].
pub fn open_streaming_with<R: ReadAt>(
    source: R,
    cache_budget_bytes: usize,
    limits: &Limits,
) -> Result<StreamingSong<R>, Refusal> {
    open_streaming_impl(source, cache_budget_bytes, limits, Opening::Whole)
}

/// Opens a `.sasplay` archive for bounded-RAM streaming, deferring per-entry 64 KiB streaming SHA-256 and CRC-32
/// scans until each audio entry is first accessed via [`StreamingSong::read_audio_frames`].
///
/// Of a large song (`"large-archive-v1"`) without stems, opening reads the directory, the manifest and the provenance only,
/// and sound is read a chunk at a time: each is checked against its own SHA-256 before anything of it is decoded, so a song
/// that is still arriving can begin with its first chunk. What an entry's header or a chunk is refused for, it is refused
/// for when it is reached. An entry read in order to its end is also held against its own SHA-256 and CRC-32 there. If that
/// is wrong, its last chunk can still be read, and nothing after it: the error is `MEMBER_HASH_MISMATCH` from then on.
///
/// Of a Runepact 1.x song, opening reads the directory and the manifest only. A member that has `chunkSha256` is read a piece
/// of 1 MiB at a time, and each is checked before anything of it is decoded. A member without is read and checked as a whole
/// when it is first asked for. A song of one scene is read at once: how it meets itself depends on all of its sound.
/// [`open_streaming_unlooped_with`] does not wait for that.
pub fn open_streaming_lazy<R: ReadAt>(
    source: R,
    cache_budget_bytes: usize,
) -> Result<StreamingSong<R>, Refusal> {
    open_streaming_lazy_with(source, cache_budget_bytes, &Limits::default())
}

/// [`open_streaming_lazy`] with custom player [`Limits`].
pub fn open_streaming_lazy_with<R: ReadAt>(
    source: R,
    cache_budget_bytes: usize,
    limits: &Limits,
) -> Result<StreamingSong<R>, Refusal> {
    open_streaming_impl(source, cache_budget_bytes, limits, Opening::Lazy)
}

/// [`open_streaming_lazy_with`] for a song that plays while it arrives: a song of one scene is not read for its loop either.
///
/// Where such a song brings no join of its scene to itself, and the scene is long enough for a fade,
/// [`StreamingSong::join`] has none for that pair. A [`SeamScan`](crate::SeamScan) of the scene tells it once all of the scene
/// is there. A player needs it at the earliest [`SEAM_FRAMES`](crate::SEAM_FRAMES) before the scene's end. An arrangement of
/// several steps that ends with the scene it began with is opened as by [`open_streaming_lazy_with`].
pub fn open_streaming_unlooped_with<R: ReadAt>(
    source: R,
    cache_budget_bytes: usize,
    limits: &Limits,
) -> Result<StreamingSong<R>, Refusal> {
    open_streaming_impl(source, cache_budget_bytes, limits, Opening::Unlooped)
}

/// How much of a song is read and checked when it opens.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Opening {
    Whole,
    Lazy,
    /// Lazy, and the loop of a song of one scene is left to the caller.
    Unlooped,
}

fn fault_to_refusal(fault: Fault, version: Option<i64>) -> Refusal {
    match fault {
        Fault::Coded(code, message) => Refusal {
            code: Some(code),
            message,
        },
        Fault::Damage(message) if version == Some(2) => Refusal {
            code: None,
            message,
        },
        Fault::Damage(message) => Refusal {
            code: Some(Code::ArchiveMalformed),
            message,
        },
    }
}

fn open_streaming_impl<R: ReadAt>(
    source: R,
    cache_budget_bytes: usize,
    limits: &Limits,
    opening: Opening,
) -> Result<StreamingSong<R>, Refusal> {
    if source.len() > limits.stored_bytes {
        return Err(Refusal {
            code: Some(Code::SongOverPlayerLimit),
            message: format!(
                "storedBytes: the song is {} bytes; this player opens up to {}",
                source.len(),
                limits.stored_bytes
            ),
        });
    }
    if v1_open::looks_like_v1_open(&source) {
        return build_v1_streaming(source, cache_budget_bytes, limits, opening)
            .map_err(|fault| fault_to_refusal(fault, None));
    }
    let mut version = archive::learn_version_at(&source);
    build_streaming(source, cache_budget_bytes, limits, opening, &mut version)
        .map_err(|fault| fault_to_refusal(fault, version))
}

fn refused(refusal: Refusal) -> Fault {
    match refusal.code {
        Some(code) => Fault::Coded(code, refusal.message),
        None => Fault::Damage(refusal.message),
    }
}

/// The entries of a 1.x song: those of its scenes and joins, and behind them the ones that only a mix is made of.
#[derive(Default)]
struct Entries {
    listed: Vec<EntryBackend>,
    parts: Vec<EntryBackend>,
}

fn made_entry(frames: usize, codec_state: EntryCodecState) -> EntryBackend {
    EntryBackend {
        info: AudioEntryInfo {
            index: 0,
            asset_id: String::new(),
            path: String::new(),
            codec: AudioCodec::Flac,
            channels: CHANNELS as u8,
            frames: frames as u64,
            stored_bytes: 0,
        },
        stored: StoredMember {
            data_offset: 0,
            size: 0,
            crc: 0,
        },
        expected_sha256: String::new(),
        chunks: Vec::new(),
        integrity_verified: true,
        codec_state,
        member: None,
    }
}

fn member_entry(
    asset: &BakedAudioAsset,
    members: &BTreeMap<String, OpenMember>,
    limits: &Limits,
) -> Checked<EntryBackend> {
    let Some(member) = members.get(&asset.uri) else {
        return damage(format!("missing referenced member '{}'", asset.uri));
    };
    v1_open::check_member_size(&asset.uri, member.size, limits).map_err(refused)?;
    let piece = PROGRESSIVE_CHUNK_BYTES as u64;
    let (given, pieces) = (asset.chunk_sha256.len() as u64, member.size.div_ceil(piece));
    if given != 0 && given != pieces {
        return coded(
            Code::MemberHashMismatch,
            format!("{}: {given} chunkSha256 for {pieces} pieces", asset.uri),
        );
    }
    let chunks = (asset.chunk_sha256.iter().zip(0u64..)).map(|(hash, index)| {
        let bytes = (member.size - index * piece).min(piece);
        (hash.to_ascii_lowercase(), 0, bytes as usize)
    });
    let mut entry = made_entry(asset.frame_count as usize, EntryCodecState::Unread);
    entry.info.asset_id.clone_from(&asset.asset_id);
    entry.info.path.clone_from(&asset.uri);
    entry.info.stored_bytes = member.size;
    entry.expected_sha256 = asset.sha256.to_ascii_lowercase();
    entry.chunks = chunks.collect();
    entry.integrity_verified = false;
    entry.member = Some(member.clone());
    Ok(entry)
}

fn build_v1_streaming<R: ReadAt>(
    source: R,
    cache_budget_bytes: usize,
    limits: &Limits,
    opening: Opening,
) -> Checked<StreamingSong<R>> {
    let lazy = opening != Opening::Whole;
    let (manifest, members) = archive::read_open_index_at(&source)?;
    let work = v1_open::parse_manifest(&manifest).map_err(refused)?;
    let plan = v1_open::plan(&work, limits).map_err(refused)?;

    let mut entries = Entries::default();
    let fades = |join: &v1_open::PlannedJoin| !matches!(join.sound, JoinSound::Fade(0, _));
    let ways = (plan.joins.iter()).flat_map(|(way, all)| all.iter().map(move |join| (way, join)));
    let listed = plan.scenes.len() + ways.clone().filter(|(_, join)| fades(join)).count();
    let mut most = 1;
    for scene in &plan.scenes {
        let entry = if let [only] = scene.assets.as_slice() {
            member_entry(only, &members, limits)?
        } else {
            let from = listed + entries.parts.len();
            for asset in &scene.assets {
                entries.parts.push(member_entry(asset, &members, limits)?);
            }
            let parts = (from..listed + entries.parts.len()).collect();
            made_entry(scene.frames, EntryCodecState::Mix(parts))
        };
        most = most.max(scene.assets.len());
        entries.listed.push(entry);
    }
    let (mut joins, mut alternates) = (BTreeMap::new(), BTreeMap::<_, Vec<StreamingJoin>>::new());
    for ((from, to), join) in ways {
        let entry = match &join.sound {
            JoinSound::Baked(asset) => Some(member_entry(asset, &members, limits)?),
            JoinSound::Fade(0, _) => None,
            JoinSound::Fade(frames, curve) => {
                // A scene's entry has the scene's own number.
                let fade = EntryCodecState::Fade {
                    from: *from,
                    to: *to,
                    curve: *curve,
                };
                Some(made_entry(*frames, fade))
            }
        };
        let made = StreamingJoin {
            entry_index: entry.is_some().then_some(entries.listed.len()),
            frames: entry.as_ref().map_or(0, |entry| entry.info.frames),
            leave_at: join.leave_at,
            enter_at: join.enter_at,
            stems: Vec::new(),
            seam_samples: None,
        };
        entries.listed.extend(entry);
        if let Entry::Vacant(first) = joins.entry((*from, *to)) {
            first.insert(made);
        } else {
            alternates.entry((*from, *to)).or_default().push(made);
        }
    }
    let mut backends = entries.listed;
    backends.extend(entries.parts);
    let (mut by_path, mut by_asset) = (BTreeMap::new(), BTreeMap::new());
    for (index, backend) in backends.iter_mut().enumerate() {
        backend.info.index = index;
        if backend.member.is_some() {
            by_path.entry(backend.info.path.clone()).or_insert(index);
            let asset = backend.info.asset_id.clone();
            by_asset.entry(asset).or_insert(index);
        }
    }
    let scenes = (plan.scenes.into_iter().enumerate())
        .map(|(index, scene)| StreamingScene {
            id: scene.id,
            name: scene.name,
            bpm: scene.bpm,
            asset_id: backends[index].info.asset_id.clone(),
            entry_index: index,
            path: backends[index].info.path.clone(),
            frames: scene.frames as u64,
            meta: scene.meta,
            stems: Vec::new(),
        })
        .collect();
    let mut built = StreamingSong {
        source,
        format_version: 4,
        id: plan.id,
        scenes,
        order: plan.order,
        stay: plan.stay,
        final_silence_frames: plan.final_silence_frames,
        joins,
        alternates,
        multi_stem: false,
        qoa_stems: false,
        pact: plan.pact,
        entries: backends[..listed].iter().map(|b| b.info.clone()).collect(),
        backends,
        by_path,
        by_asset,
        cache: BlockCache::new(cache_budget_bytes),
        scratch: vec![0; INITIAL_FLAC_WINDOW],
        by_chunk: None,
        pieces: lazy.then(|| Pieces {
            held: Vec::new(),
            // All of a mix, and the scene on the other side of a fade.
            most: most + 1,
            running: BTreeMap::new(),
            wrong: BTreeMap::new(),
        }),
    };
    if !lazy {
        for index in 0..built.backends.len() {
            if built.backends[index].member.is_some() {
                built.find_member(index)?;
            }
        }
        let named = |name: &String| built.by_path.contains_key(name);
        let others: Vec<_> = members.iter().filter(|(name, _)| !named(name)).collect();
        for (name, member) in others {
            check_crc_at(&built.source, name, member, &mut built.scratch)?;
        }
    }
    if let [only] = *built.order
        && !built.joins.contains_key(&(Some(only), Some(only)))
        && !(opening == Opening::Unlooped && built.may_fade(only))
    {
        let seam = built.compute_self_seam(only)?;
        built.joins.insert((Some(only), Some(only)), seam);
        built.cache.clear();
    }
    Ok(built)
}

/// Checks a member that nothing in the song names, as the reader of a whole song does.
fn check_crc_at(
    source: &impl ReadAt,
    name: &str,
    member: &OpenMember,
    scratch: &mut [u8],
) -> Checked<()> {
    let stored = archive::open_member_at(source, member)?;
    let (mut at, mut crc) = (0, CRC32_INIT);
    while at < stored.size {
        let step = (stored.size - at).min(scratch.len() as u64) as usize;
        source
            .read_exact_at(stored.data_offset + at, &mut scratch[..step])
            .map_err(|e| Fault::Damage(e.to_string()))?;
        crc = archive::crc32_update(crc, &scratch[..step]);
        at += step as u64;
    }
    if archive::crc32_finalize(crc) != stored.crc {
        return damage(format!("CRC-32 mismatch on archive member '{name}'"));
    }
    Ok(())
}

fn build_streaming<R: ReadAt>(
    source: R,
    cache_budget_bytes: usize,
    limits: &Limits,
    opening: Opening,
    version: &mut Option<i64>,
) -> Checked<StreamingSong<R>> {
    let lazy_hashes = opening != Opening::Whole;
    let peeked = archive::peek_at(&source);
    let large = peeked
        .as_ref()
        .is_some_and(|manifest| lists(manifest, LARGE_ARCHIVE));
    let multi_stem_peek = peeked
        .as_ref()
        .is_some_and(|manifest| declares_extension(manifest, MULTI_STEM_V1));
    if !large
        && !multi_stem_peek
        && let Some(manifest) = peeked.filter(|_| !archive::is_plain_at(&source))
    {
        format_gate(&manifest, version)?;
    }
    let bounds = if multi_stem_peek {
        &MULTI_STEM
    } else if large {
        &LARGE
    } else {
        &PLAIN
    };
    // A large song has a checksum for each chunk of its sound, so each can be read and checked when it is due.
    let by_chunk = lazy_hashes && large && !multi_stem_peek;
    let (manifest, order_names, mut stored_members) =
        archive::read_index_at(&source, bounds, by_chunk)?;
    let format = format_gate(&manifest, version)?;
    let multi_stem = declares_extension(&manifest, MULTI_STEM_V1);
    let qoa_stems = declares_extension(&manifest, QOA_STEMS_V1);
    if (!large && lists(&manifest, LARGE_ARCHIVE)) || (!multi_stem_peek && multi_stem) {
        return damage("expected a bounded stored ZIP directory");
    }

    if !large && manifest.get("provenance").is_some() {
        return coded(
            Code::ProvenanceInvalid,
            format!("{PROVENANCE} needs the {LARGE_ARCHIVE} feature"),
        );
    }
    if manifest["sampleRateHz"].as_i64() != Some(i64::from(RATE)) {
        return damage(format!(
            "the song's audio is {RATE} Hz, not {}",
            manifest["sampleRateHz"]
        ));
    }
    let listed_scenes = object(field(&manifest, "song")?, "scenes")?;
    if listed_scenes.len() as u64 > limits.scenes {
        return coded(
            Code::SongOverPlayerLimit,
            format!(
                "scenes: the song has {} scenes; this player holds up to {}",
                listed_scenes.len(),
                limits.scenes
            ),
        );
    }

    let has_provenance = stored_members.contains_key(PROVENANCE);
    let (scene_length_assets, primary_assets) = classify_assets(&manifest, multi_stem)?;

    // Single reusable bounded scratch buffer (at most 64 KiB during open).
    let mut scratch = vec![0u8; INITIAL_FLAC_WINDOW];

    // Map archive member order to indices for O(1) play-order indexing.
    let mut path_rank = BTreeMap::new();
    for (rank, name) in order_names.iter().enumerate() {
        path_rank.insert(name.clone(), rank);
    }

    let mut raw_entries: Vec<(usize, EntryBackend)> = Vec::new();
    let mut decoded_total = 0u64;
    let mut asset_meta: BTreeMap<String, (u64, AudioCodec, u8)> = BTreeMap::new();
    let mut lengths: BTreeMap<String, u64> = BTreeMap::new();

    for (asset, pin) in object(&manifest, "assets")? {
        if !pin.is_object() {
            return damage(format!("{asset}: its pin is not an object"));
        }
        let codec = member_rules(asset, pin, format, large, qoa_stems)?;
        let path = text(pin, "path")?;
        let Some(stored) = stored_members.remove(path) else {
            return damage(format!("{asset}: its member is missing"));
        };
        let frames = whole(pin, "frames")?;
        let most = match (scene_length_assets.contains(asset.as_str()), large) {
            (false, false) => JOIN_FRAMES,
            (false, true) => LARGE_JOIN_FRAMES,
            (true, false) => SCENE_FRAMES,
            (true, true) => LARGE_SCENE_FRAMES,
        };
        if !(1..=most).contains(&frames) {
            return damage(format!("{asset}: invalid frame count"));
        }
        if stored.size > limits.member_bytes {
            return coded(
                Code::SongOverPlayerLimit,
                format!(
                    "memberBytes: {asset} is {} bytes; this player opens members of up to {}",
                    stored.size, limits.member_bytes
                ),
            );
        }
        decoded_total = decoded_total.saturating_add(frames as u64);
        if decoded_total > limits.decoded_frames {
            return coded(
                Code::SongOverPlayerLimit,
                format!(
                    "decodedFrames: the song's audio is over the {} frames this player opens",
                    limits.decoded_frames
                ),
            );
        }
        let Some(expected_sha256) = field(pin, "sha256")?
            .as_str()
            .filter(|s| crate::rules::is_hash(s))
        else {
            return coded(
                Code::MemberHashMismatch,
                format!("{asset}: the member is not the one its pin names"),
            );
        };

        let block_frames = match codec {
            AudioCodec::Qoa => QOA_BLOCK,
            _ => FLAC_BLOCK,
        };
        let chunks = if large {
            parse_chunk_table_meta(asset, pin, stored.size, block_frames)?
        } else {
            Vec::new()
        };

        let mut backend = EntryBackend {
            info: AudioEntryInfo {
                index: 0,
                asset_id: asset.clone(),
                path: path.to_owned(),
                codec,
                channels: CHANNELS as u8,
                frames: frames as u64,
                stored_bytes: stored.size,
            },
            stored,
            expected_sha256: expected_sha256.to_owned(),
            chunks,
            integrity_verified: false,
            member: None,
            codec_state: EntryCodecState::Wav,
        };

        // Check WAV structural length before hash so v2 matches `rules::wav` refusal order.
        if codec == AudioCodec::Wav && backend.stored.size != 44 + (frames as u64) * 4 {
            return damage(format!("{asset}: invalid WAV or frame count"));
        }

        if !lazy_hashes {
            verify_backend_hashes(&source, &mut backend, &mut scratch)?;
        }

        let allow_mono_stem = multi_stem && !primary_assets.contains(asset.as_str());
        let (channels, codec_state) = if by_chunk {
            (CHANNELS as u8, EntryCodecState::Unread)
        } else {
            inspect_entry_header_and_anchors(
                &source,
                asset,
                codec,
                &backend.stored,
                frames as u64,
                allow_mono_stem,
                &backend.chunks,
                &mut scratch,
            )?
        };
        backend.info.channels = channels;
        backend.codec_state = codec_state;

        asset_meta.insert(asset.clone(), (frames as u64, codec, channels));
        lengths.insert(asset.clone(), frames as u64);
        let rank = path_rank.get(path).copied().unwrap_or(usize::MAX);
        raw_entries.push((rank, backend));
    }

    if large && manifest.get("provenance").is_some() {
        if let Some(stored) = stored_members.get(PROVENANCE).filter(|_| by_chunk) {
            archive::check_local_at(&source, PROVENANCE, stored)?;
        }
        check_provenance_at(&source, &manifest, &mut stored_members)?;
    }
    if !stored_members.is_empty() {
        return damage("the archive holds members the manifest does not name");
    }

    let (scene_stems_map, join_stems_map) = parse_all_stem_descriptors(&manifest, &asset_meta)?;
    bindings(&manifest)?;
    if let Err(refused) = trims_by_lengths(&manifest, &lengths) {
        // If a member is not as long as its pin says, that is what is wrong, and not the trims.
        for (_, backend) in raw_entries.iter_mut().filter(|_| by_chunk) {
            ByChunk::default().head(&source, 0, backend)?;
        }
        return Err(refused);
    }
    let order_refs: Vec<&str> = order_names.iter().map(String::as_str).collect();
    if format == 3 {
        play_order(&manifest, &order_refs, has_provenance)?;
    }

    raw_entries.sort_by_key(|(rank, _)| *rank);
    let mut entries = Vec::with_capacity(raw_entries.len());
    let mut backends = Vec::with_capacity(raw_entries.len());
    let mut by_path = BTreeMap::new();
    let mut by_asset = BTreeMap::new();
    for (idx, (_, mut backend)) in raw_entries.into_iter().enumerate() {
        backend.info.index = idx;
        by_path.insert(backend.info.path.clone(), idx);
        by_asset.insert(backend.info.asset_id.clone(), idx);
        entries.push(backend.info.clone());
        backends.push(backend);
    }

    let build_streaming_stems =
        |specs: Option<&Vec<ParsedStemSpec>>| -> Checked<Vec<StreamingStemLayer>> {
            let Some(specs) = specs else {
                return Ok(Vec::new());
            };
            let mut out = Vec::with_capacity(specs.len());
            for spec in specs {
                let Some(&entry_index) = by_asset.get(&spec.asset_id) else {
                    return damage(format!("{} is not one of the song's assets", spec.asset_id));
                };
                let info = &entries[entry_index];
                out.push(StreamingStemLayer {
                    id: spec.id.clone(),
                    role: spec.role.clone(),
                    asset_id: spec.asset_id.clone(),
                    entry_index,
                    path: info.path.clone(),
                    codec: info.codec,
                    channels: info.channels,
                    frames: info.frames,
                    bus: spec.bus.clone(),
                    ducking_group: spec.ducking_group.clone(),
                    gain_db: spec.gain_db,
                    muted_by_default: spec.muted_by_default,
                });
            }
            Ok(out)
        };

    let (song_val, edits_val) = (field(&manifest, "song")?, field(&manifest, "edits")?);
    let mut scenes = Vec::new();
    for (id, scene) in object(song_val, "scenes")? {
        let asset_id = text(scene, "asset")?;
        let Some(&entry_index) = by_asset.get(asset_id) else {
            return damage(format!("{asset_id} is not one of the song's assets"));
        };
        let info = &entries[entry_index];
        let meta = parse_scene_meta(scene, info.frames as usize);
        let stems = build_streaming_stems(scene_stems_map.get(id))?;
        scenes.push(StreamingScene {
            id: id.clone(),
            name: scene["displayName"].as_str().unwrap_or(id).to_owned(),
            bpm: scene["bpm"].as_f64(),
            asset_id: asset_id.to_owned(),
            entry_index,
            path: info.path.clone(),
            frames: info.frames,
            meta,
            stems,
        });
    }
    scenes.sort_by(|a, b| a.id.cmp(&b.id));
    let place = |id: &str| match scenes.binary_search_by(|s| s.id.as_str().cmp(id)) {
        Ok(p) => Ok(p),
        Err(_) => damage(format!("the song has no scene {id}")),
    };

    let stay_val = field(edits_val, "artistStay")?;
    let occurrence = text(stay_val, "occurrenceId")?;
    let (mut order, mut stay_place) = (Vec::new(), None);
    for row in list(song_val, "arrangement")? {
        if text(row, "instance")? == occurrence {
            stay_place = Some(order.len());
        }
        order.push(place(text(row, "scene")?)?);
    }
    let (Some(&first), Some(&last)) = (order.first(), order.last()) else {
        return damage("the arrangement is empty");
    };

    let (mut joins, mut alternates) = (BTreeMap::new(), BTreeMap::new());
    for row in list(edits_val, "treatments")? {
        let raw_from = endpoint(field(row, "from")?)?;
        let raw_to = endpoint(field(row, "to")?)?;
        let key = (
            raw_from.map(place).transpose()?,
            raw_to.map(place).transpose()?,
        );
        let stem_key = (raw_from.map(str::to_owned), raw_to.map(str::to_owned));
        let entry_of = |asset: &str| match by_asset.get(asset) {
            Some(&index) => Ok(index),
            None => damage(format!("{asset} is not one of the song's assets")),
        };
        let entry_index = entry_of(text(row, "overlapAsset")?)?;
        let at = |trim: &str, end: usize| match list(row, trim)?.get(end).and_then(Value::as_u64) {
            Some(frame) => Ok(frame as usize),
            None => damage(format!("{trim} is not two frames")),
        };
        let join = StreamingJoin {
            entry_index: Some(entry_index),
            frames: entries[entry_index].frames,
            leave_at: at("sourceTrim", 0)?,
            enter_at: at("destinationTrim", 1)?,
            stems: build_streaming_stems(join_stems_map.get(&stem_key))?,
            seam_samples: None,
        };
        let others = alternates_of(row)?.into_iter().map(|asset| {
            let entry_index = entry_of(asset)?;
            Ok(StreamingJoin {
                entry_index: Some(entry_index),
                frames: entries[entry_index].frames,
                leave_at: join.leave_at,
                enter_at: join.enter_at,
                stems: Vec::new(),
                seam_samples: None,
            })
        });
        let others = others.collect::<Checked<Vec<_>>>()?;
        if !others.is_empty() {
            alternates.insert(key, others);
        }
        if joins.insert(key, join).is_some() {
            return damage("two joins between the same scenes");
        }
    }

    let final_silence_frames = match whole(edits_val, "finalSilenceFrames")? {
        frames @ 0..=499_999 => frames as usize,
        frames => return damage(format!("finalSilenceFrames is 0 to 499999, not {frames}")),
    };
    let stay = match stay_place {
        Some(p) => Some(Stay {
            place: p,
            frames: stay_frames(stay_val)?,
        }),
        None => None,
    };

    scratch.truncate(INITIAL_FLAC_WINDOW);
    let mut built = StreamingSong {
        source,
        format_version: format,
        id: text(song_val, "id")?.to_owned(),
        scenes,
        order,
        stay,
        final_silence_frames,
        joins,
        alternates,
        multi_stem,
        qoa_stems,
        pact: ArtistPact::default(),
        entries,
        backends,
        by_path,
        by_asset,
        cache: BlockCache::new(cache_budget_bytes),
        scratch,
        by_chunk: by_chunk.then(ByChunk::default),
        pieces: None,
    };

    let unlooped = opening == Opening::Unlooped && built.order.len() == 1 && built.may_fade(first);
    if first == last && !unlooped && !built.joins.contains_key(&(Some(last), Some(first))) {
        let seam = built.compute_self_seam(first)?;
        built.joins.insert((Some(last), Some(first)), seam);
        built.cache.clear();
    }

    built.check_route((!large && !multi_stem).then_some(ROUTE_FRAMES))?;
    Ok(built)
}

fn check_provenance_at(
    source: &impl ReadAt,
    manifest: &Value,
    stored_members: &mut BTreeMap<String, StoredMember>,
) -> Checked<()> {
    let reference = &manifest["provenance"];
    if reference.as_object().map(serde_json::Map::len) != Some(3)
        || reference["path"].as_str() != Some(PROVENANCE)
        || reference["sha256"].as_str().is_none()
        || reference["bytes"].as_i64().is_none()
    {
        return coded(
            Code::ProvenanceInvalid,
            "the manifest's provenance names provenance.json, its sha256 and its bytes",
        );
    }
    let Some(stored) = stored_members.remove(PROVENANCE) else {
        return coded(Code::ProvenanceInvalid, "provenance.json is missing");
    };
    if stored.size > MAX_PROVENANCE as u64 {
        return coded(
            Code::ProvenanceInvalid,
            "provenance.json is not the size the manifest says",
        );
    }
    let mut raw = vec![0u8; stored.size as usize];
    if source.read_exact_at(stored.data_offset, &mut raw).is_err() {
        return damage("truncated provenance.json");
    }
    validate_provenance_bytes(manifest, &raw, stored.crc)
}

/// Verifies per-chunk SHA-256 (when `chunks` present), member SHA-256, and ZIP CRC-32 using a bounded
/// 64 KiB scratch buffer without allocating the full entry in RAM.
fn verify_backend_hashes(
    source: &impl ReadAt,
    backend: &mut EntryBackend,
    scratch: &mut Vec<u8>,
) -> Checked<()> {
    if backend.integrity_verified {
        return Ok(());
    }
    if Vec::len(scratch) < HASH_CHUNK_BYTES {
        scratch.resize(HASH_CHUNK_BYTES, 0);
    }
    let mut member_sha = Sha256::new();
    let mut member_crc = CRC32_INIT;
    let mut pos = 0u64;

    if backend.chunks.is_empty() {
        while pos < backend.stored.size {
            let step = (backend.stored.size - pos).min(HASH_CHUNK_BYTES as u64) as usize;
            source
                .read_exact_at(backend.stored.data_offset + pos, &mut scratch[..step])
                .map_err(|e| Fault::Damage(e.to_string()))?;
            member_sha.update(&scratch[..step]);
            member_crc = archive::crc32_update(member_crc, &scratch[..step]);
            pos += step as u64;
        }
    } else {
        for (chunk_idx, (expected_chunk_hash, _, chunk_len)) in backend.chunks.iter().enumerate() {
            let mut chunk_sha = Sha256::new();
            let mut left = *chunk_len;
            while left > 0 {
                let step = left.min(HASH_CHUNK_BYTES);
                source
                    .read_exact_at(backend.stored.data_offset + pos, &mut scratch[..step])
                    .map_err(|e| Fault::Damage(e.to_string()))?;
                chunk_sha.update(&scratch[..step]);
                member_sha.update(&scratch[..step]);
                member_crc = archive::crc32_update(member_crc, &scratch[..step]);
                pos += step as u64;
                left -= step;
            }
            let got_chunk: String = chunk_sha
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if got_chunk != *expected_chunk_hash {
                return coded(
                    Code::ChunkHashMismatch,
                    format!(
                        "{} chunk {chunk_idx} does not match its sha256",
                        backend.info.asset_id
                    ),
                );
            }
        }
    }

    let got_member: String = member_sha
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if got_member != backend.expected_sha256 {
        return coded(
            Code::MemberHashMismatch,
            format!(
                "{}: the member is not the one its pin names",
                backend.info.asset_id
            ),
        );
    }
    if archive::crc32_finalize(member_crc) != backend.stored.crc {
        return damage("stored ZIP member CRC differs");
    }
    backend.integrity_verified = true;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn inspect_entry_header_and_anchors(
    source: &impl ReadAt,
    asset: &str,
    codec: AudioCodec,
    stored: &StoredMember,
    frames: u64,
    allow_mono_stem: bool,
    chunks: &[(String, u64, usize)],
    scratch: &mut Vec<u8>,
) -> Checked<(u8, EntryCodecState)> {
    match codec {
        AudioCodec::Wav => {
            if stored.size != 44 + frames * 4 {
                return damage(format!("{asset}: invalid WAV or frame count"));
            }
            let mut head = [0u8; 44];
            source
                .read_exact_at(stored.data_offset, &mut head)
                .map_err(|e| Fault::Damage(e.to_string()))?;
            check_wav_header_44(asset, &head, frames as i64)?;
            Ok((CHANNELS as u8, EntryCodecState::Wav))
        }
        AudioCodec::Qoa => {
            if stored.size < 16 {
                return coded(
                    Code::QoaMemberInvalid,
                    format!("{asset}: truncated QOA header"),
                );
            }
            let mut head = [0u8; 16];
            source
                .read_exact_at(stored.data_offset, &mut head)
                .map_err(|e| Fault::Damage(e.to_string()))?;
            let header =
                parse_qoa_profile_header(asset, &head, stored.size, frames, allow_mono_stem)?;
            if !chunks.is_empty() {
                let mut at = 0usize;
                for (index, (_, first, count)) in chunks.iter().enumerate() {
                    let from = if index == 0 { 8 } else { at };
                    let want = qoa::frame_byte_offset(header.channels, *first as u32).ok();
                    if want != Some(from) {
                        return coded(
                            Code::ChunkTableInvalid,
                            format!(
                                "{asset} chunk {index} does not start on the QOA frame holding sample {first}"
                            ),
                        );
                    }
                    at += count;
                }
            }
            Ok((header.channels, EntryCodecState::Qoa { header }))
        }
        AudioCodec::Flac => {
            if stored.size < 42 {
                return coded(
                    Code::FlacMemberInvalid,
                    format!("{asset}: truncated FLAC STREAMINFO"),
                );
            }
            let probe_len = stored.size.min(46) as usize;
            if Vec::len(scratch) < probe_len {
                scratch.resize(probe_len, 0);
            }
            source
                .read_exact_at(stored.data_offset, &mut scratch[..probe_len])
                .map_err(|e| Fault::Damage(e.to_string()))?;
            let b0_last = (scratch[4] & 0x80) != 0;
            let meta_len = if b0_last {
                42usize
            } else {
                if probe_len < 46 {
                    return coded(
                        Code::FlacMemberInvalid,
                        format!("{asset}: truncated FLAC metadata header"),
                    );
                }
                let b1_type = scratch[42] & 0x7F;
                let b1_last = (scratch[42] & 0x80) != 0;
                if !b1_last || b1_type != 3 {
                    return coded(
                        Code::FlacMemberInvalid,
                        format!(
                            "{asset}: FLAC profile allows only STREAMINFO (and optional SEEKTABLE), found block type {b1_type}"
                        ),
                    );
                }
                let b1_len = ((scratch[43] as usize) << 16)
                    | ((scratch[44] as usize) << 8)
                    | (scratch[45] as usize);
                let total_meta = 46usize.saturating_add(b1_len);
                if total_meta as u64 > stored.size || total_meta > MAX_FLAC_WINDOW {
                    return coded(
                        Code::FlacMemberInvalid,
                        format!("{asset}: invalid or oversized FLAC SEEKTABLE"),
                    );
                }
                total_meta
            };
            if Vec::len(scratch) < meta_len {
                scratch.resize(meta_len, 0);
            }
            if meta_len > probe_len {
                source
                    .read_exact_at(
                        stored.data_offset + probe_len as u64,
                        &mut scratch[probe_len..meta_len],
                    )
                    .map_err(|e| Fault::Damage(e.to_string()))?;
            }
            let (info, seek_points, audio_offset) =
                parse_flac_profile_metadata(asset, &scratch[..meta_len], frames, allow_mono_stem)?;

            let mut anchors = vec![FlacAnchor {
                sample_offset: 0,
                rel_byte_offset: 0,
                frame_number: Some(0),
            }];

            // Validate and seed anchors from optional FLAC SEEKTABLE points.
            for sp in &seek_points {
                let df = read_one_flac_frame_at(
                    source,
                    stored,
                    &info,
                    (audio_offset as u64).saturating_add(sp.byte_offset),
                    scratch,
                )
                .map_err(|_| {
                    Fault::Coded(
                        Code::FlacMemberInvalid,
                        format!(
                            "{asset}: SEEKTABLE point {} does not land on a valid FLAC frame",
                            sp.sample_number
                        ),
                    )
                })?;
                let got_sample = if df.by_sample {
                    df.number
                } else if info.min_block_size > 0 && info.min_block_size == info.max_block_size {
                    df.number * u64::from(info.min_block_size)
                } else {
                    sp.sample_number
                };
                if got_sample != sp.sample_number {
                    return coded(
                        Code::FlacMemberInvalid,
                        format!(
                            "{asset}: SEEKTABLE point {} landed on sample {got_sample}",
                            sp.sample_number
                        ),
                    );
                }
                insert_flac_anchor(
                    &mut anchors,
                    FlacAnchor {
                        sample_offset: sp.sample_number,
                        rel_byte_offset: sp.byte_offset,
                        frame_number: (!df.by_sample).then_some(df.number),
                    },
                );
            }

            // Validate and seed anchors from large-archive-v1 chunk boundaries (bounded single-frame reads!).
            if !chunks.is_empty() {
                let mut at = 0u64;
                for (index, (_, first, count)) in chunks.iter().enumerate() {
                    let member_byte = if index == 0 { audio_offset as u64 } else { at };
                    if member_byte < audio_offset as u64 {
                        return coded(
                            Code::ChunkTableInvalid,
                            format!("{asset} chunk {index} starts inside FLAC metadata"),
                        );
                    }
                    let df =
                        read_one_flac_frame_at(source, stored, &info, member_byte, scratch)
                            .map_err(|e| {
                                if index == 0 {
                                    flac_fault(asset, &e)
                                } else {
                                    Fault::Coded(
                                        Code::ChunkTableInvalid,
                                        format!(
                                            "{asset} chunk {index} does not start on the frame holding sample {first}"
                                        ),
                                    )
                                }
                            })?;
                    let got_sample = if df.by_sample {
                        Some(df.number)
                    } else if df.number == 0 {
                        Some(0)
                    } else if info.min_block_size > 0 && info.min_block_size == info.max_block_size
                    {
                        Some(df.number * u64::from(info.min_block_size))
                    } else {
                        None
                    };
                    if let Some(got) = got_sample
                        && got != *first
                    {
                        return coded(
                            Code::ChunkTableInvalid,
                            format!(
                                "{asset} chunk {index} starts on sample {got}, expected {first}"
                            ),
                        );
                    }
                    insert_flac_anchor(
                        &mut anchors,
                        FlacAnchor {
                            sample_offset: *first,
                            rel_byte_offset: member_byte - audio_offset as u64,
                            frame_number: (!df.by_sample).then_some(df.number),
                        },
                    );
                    at += *count as u64;
                }
            }

            Ok((
                info.channels,
                EntryCodecState::Flac {
                    info,
                    audio_offset: audio_offset as u64,
                    anchors,
                },
            ))
        }
    }
}

fn to_f32(samples: impl Iterator<Item = [i16; CHANNELS]>) -> Box<[f32]> {
    let samples = samples.flatten();
    samples.map(|s| f32::from(s) * (1.0 / 32_768.0)).collect()
}

fn insert_flac_anchor(anchors: &mut Vec<FlacAnchor>, anchor: FlacAnchor) {
    match anchors.binary_search_by_key(&anchor.sample_offset, |a| a.sample_offset) {
        Ok(_) => {}
        Err(pos) => anchors.insert(pos, anchor),
    }
}

fn read_one_flac_frame_at(
    source: &impl ReadAt,
    stored: &StoredMember,
    info: &StreamInfo,
    member_byte_offset: u64,
    scratch: &mut Vec<u8>,
) -> Result<scriptorium_flac::DecodedFrame, FlacError> {
    let rem = stored
        .size
        .checked_sub(member_byte_offset)
        .filter(|&r| r > 0)
        .ok_or(FlacError::Truncated)?;
    let max_win = (rem as usize).min(MAX_FLAC_WINDOW);
    let mut win = INITIAL_FLAC_WINDOW.min(max_win);
    loop {
        if Vec::len(scratch) < win {
            scratch.resize(win, 0);
        }
        source
            .read_exact_at(stored.data_offset + member_byte_offset, &mut scratch[..win])
            .map_err(|_| FlacError::Truncated)?;
        match decode_frame_at(&scratch[..win], info, 0) {
            Ok(df) => return Ok(df),
            Err(FlacError::Truncated) if win < max_win => {
                win = (win * 2).min(max_win);
            }
            Err(e) => return Err(e),
        }
    }
}

impl<R: ReadAt> StreamingSong<R> {
    /// Format version (`2` or `3`, or `4` for a Runepact 1.x song).
    pub fn format_version(&self) -> u8 {
        self.format_version
    }

    /// Stable song identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Scenes of the song, sorted by `id`.
    pub fn scenes(&self) -> &[StreamingScene] {
        &self.scenes
    }

    /// Indices in [`Self::scenes`] of every scene carrying `tag`.
    pub fn scenes_with_tag(&self, tag: &str) -> Vec<usize> {
        self.scenes
            .iter()
            .enumerate()
            .filter_map(|(idx, scene)| scene.tags().iter().any(|t| t == tag).then_some(idx))
            .collect()
    }

    /// Hands-off arrangement order as indices into [`Self::scenes`].
    pub fn order(&self) -> &[usize] {
        &self.order
    }

    /// Artist's Stay repeat window, when present on an arrangement occurrence.
    pub fn stay(&self) -> Option<&Stay> {
        self.stay.as_ref()
    }

    /// Final silence duration after the exit join, in frames.
    pub fn final_silence_frames(&self) -> usize {
        self.final_silence_frames
    }

    /// What the artist lets others do with the song: speak over it, process it, steer it, change its harmony. A player
    /// that offers such things asks here first. Only a song of protocol 1 can say it; for any other all is allowed.
    pub fn pact(&self) -> &ArtistPact {
        &self.pact
    }

    /// Returns `true` when `"multi-stem-v1"` is declared on the archive.
    pub fn has_multi_stem(&self) -> bool {
        self.multi_stem
    }

    /// Returns `true` when `"qoa-stems-v1"` is declared on the archive.
    pub fn has_qoa_stems(&self) -> bool {
        self.qoa_stems
    }

    /// All streamable audio entries in archive play order.
    pub fn entries(&self) -> &[AudioEntryInfo] {
        &self.entries
    }

    /// Resolves an [`AudioEntryInfo`] by index, archive path, or manifest asset id.
    pub fn entry<'a>(&self, selector: impl Into<EntryRef<'a>>) -> Option<&AudioEntryInfo> {
        let idx = self.resolve_entry_index(selector.into()).ok()?;
        self.entries.get(idx)
    }

    /// Transition join metadata between `from` and `to`, when defined. It is the first one where the song has several;
    /// [`StreamingSong::alternates`] has the others.
    pub fn join(&self, from: Edge, to: Edge) -> Option<&StreamingJoin> {
        self.joins.get(&(from, to))
    }

    /// The other joins between `from` and `to`, in the song's order; mostly there are none. Each time the way is taken, a
    /// player may play [`StreamingSong::join`] or any of these. They may leave and enter the scenes at frames of their
    /// own. [`StreamingSong::read_alternate_frames`] reads them.
    pub fn alternates(&self, from: Edge, to: Edge) -> &[StreamingJoin] {
        self.alternates.get(&(from, to)).map_or(&[], Vec::as_slice)
    }

    /// Configured maximum byte budget of the LRU decoded-block cache.
    pub fn cache_budget_bytes(&self) -> usize {
        self.cache.budget_bytes
    }

    /// Current bytes held in the LRU decoded-block cache (`<= cache_budget_bytes()`).
    pub fn cache_bytes(&self) -> usize {
        self.cache.used_bytes
    }

    /// Bytes of checked pieces held besides the cache, while a Runepact 1.x song is read a piece at a time: one of up to
    /// 1 MiB for each member that sounds and for one more, and a second one for a member that is read across their border.
    pub fn piece_bytes(&self) -> usize {
        let held = self.pieces.iter().flat_map(|pieces| &pieces.held);
        held.map(|piece| piece.bytes.len()).sum()
    }

    /// Current number of decoded audio blocks resident in the LRU cache.
    pub fn cached_blocks(&self) -> usize {
        self.cache.blocks.len()
    }

    /// Cumulative LRU block-cache hits.
    pub fn cache_hits(&self) -> u64 {
        self.cache.hits
    }

    /// Cumulative LRU block-cache misses.
    pub fn cache_misses(&self) -> u64 {
        self.cache.misses
    }

    /// Evicts all currently cached decoded blocks, releasing their memory immediately.
    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    /// Borrows the underlying [`ReadAt`] source.
    pub fn source(&self) -> &R {
        &self.source
    }

    /// Consumes the streaming reader and returns the underlying [`ReadAt`] source.
    pub fn into_source(self) -> R {
        self.source
    }

    /// Reads interleaved `f32` audio frames starting at `start_frame` from `entry` (addressed by 0-based
    /// index, archive member path such as `"audio/clip-a.flac"`, or manifest asset id such as `"clip-a"`).
    ///
    /// Returns the number of multi-channel frames written into `out_interleaved` (`0` when `start_frame` is
    /// at or past the entry's frame length). Backed by the bounded-RAM LRU block cache.
    pub fn read_audio_frames<'a>(
        &mut self,
        entry: impl Into<EntryRef<'a>>,
        start_frame: u64,
        out_interleaved: &mut [f32],
    ) -> Result<usize, Refusal> {
        let version = Some(i64::from(self.format_version));
        self.read_audio_frames_checked(entry.into(), start_frame, out_interleaved)
            .map_err(|f| fault_to_refusal(f, version))
    }

    /// Reads interleaved stereo `f32` frames from the join between `from` and `to` (including synthesized
    /// self-loop seams when a single-scene arrangement wraps onto itself).
    pub fn read_join_frames(
        &mut self,
        from: Edge,
        to: Edge,
        start_frame: u64,
        out_interleaved: &mut [f32],
    ) -> Result<usize, Refusal> {
        let Some(join) = self.joins.get(&(from, to)) else {
            return Err(Refusal {
                code: Some(Code::ArchiveMalformed),
                message: "no join exists between the requested edges".into(),
            });
        };
        if let Some(entry_index) = join.entry_index {
            return self.read_audio_frames(entry_index, start_frame, out_interleaved);
        }
        let Some(seam) = join.seam_samples.as_ref() else {
            return Ok(0);
        };
        let total_frames = (seam.len() / CHANNELS) as u64;
        if start_frame >= total_frames {
            return Ok(0);
        }
        let avail = (total_frames - start_frame) as usize;
        let count = avail.min(out_interleaved.len() / CHANNELS);
        let src_start = (start_frame as usize) * CHANNELS;
        out_interleaved[..count * CHANNELS]
            .copy_from_slice(&seam[src_start..src_start + count * CHANNELS]);
        Ok(count)
    }

    /// Reads as [`StreamingSong::read_join_frames`] does, from place `alternate` of [`StreamingSong::alternates`].
    pub fn read_alternate_frames(
        &mut self,
        from: Edge,
        to: Edge,
        alternate: usize,
        start_frame: u64,
        out_interleaved: &mut [f32],
    ) -> Result<usize, Refusal> {
        let Some(join) = self.alternates(from, to).get(alternate) else {
            return Err(Refusal {
                code: Some(Code::ArchiveMalformed),
                message: "no such alternate exists between the requested edges".into(),
            });
        };
        match join.entry_index {
            Some(entry_index) => self.read_audio_frames(entry_index, start_frame, out_interleaved),
            None => Ok(0),
        }
    }

    fn resolve_entry_index(&self, selector: EntryRef<'_>) -> Checked<usize> {
        match selector {
            EntryRef::Index(idx) if idx < self.entries.len() => Ok(idx),
            EntryRef::Index(idx) => damage(format!(
                "audio entry index {idx} out of range (0..{})",
                self.entries.len()
            )),
            EntryRef::Name(name) => self
                .by_path
                .get(name)
                .or_else(|| self.by_asset.get(name))
                .copied()
                .ok_or_else(|| Fault::Damage(format!("unknown audio entry '{name}'"))),
        }
    }

    fn read_audio_frames_checked(
        &mut self,
        selector: EntryRef<'_>,
        start_frame: u64,
        out_interleaved: &mut [f32],
    ) -> Checked<usize> {
        let entry_idx = self.resolve_entry_index(selector)?;
        self.read_entry_frames(entry_idx, start_frame, out_interleaved)
    }

    fn read_entry_frames(
        &mut self,
        entry_idx: usize,
        start_frame: u64,
        out_interleaved: &mut [f32],
    ) -> Checked<usize> {
        if let Some(by_chunk) = &self.by_chunk {
            by_chunk.goes_on(entry_idx, start_frame, &self.backends)?;
        } else if self.backends[entry_idx].member.is_some() {
            self.find_member(entry_idx)?;
        } else if !self.backends[entry_idx].integrity_verified {
            verify_backend_hashes(
                &self.source,
                &mut self.backends[entry_idx],
                &mut self.scratch,
            )?;
        }

        let channels = usize::from(self.backends[entry_idx].info.channels);
        let total_frames = self.backends[entry_idx].info.frames;
        let max_out_frames = out_interleaved.len() / channels;
        if max_out_frames == 0 || start_frame >= total_frames {
            return Ok(0);
        }
        let target_end = start_frame
            .saturating_add(max_out_frames as u64)
            .min(total_frames);
        let mut cur_frame = start_frame;
        let mut written_frames = 0usize;

        while cur_frame < target_end {
            let dst = &mut out_interleaved[written_frames * channels..max_out_frames * channels];
            if let Some(copied) = self
                .cache
                .copy_if_cached(entry_idx, cur_frame, channels, dst)
            {
                cur_frame += copied as u64;
                written_frames += copied;
                continue;
            }

            self.cache.misses += 1;
            let (block_start, block_frames, samples) = match self.by_chunk.as_mut() {
                Some(by_chunk) => by_chunk.decode(
                    &self.source,
                    entry_idx,
                    &mut self.backends[entry_idx],
                    cur_frame,
                )?,
                None => self.decode_block_covering(entry_idx, cur_frame)?,
            };
            let offset_in_block = (cur_frame - block_start) as usize;
            let avail = (block_frames as usize) - offset_in_block;
            let copy_frames = avail.min(dst.len() / channels);
            let src_start = offset_in_block * channels;
            let src_end = src_start + copy_frames * channels;
            dst[..copy_frames * channels].copy_from_slice(&samples[src_start..src_end]);

            self.cache
                .insert(entry_idx, block_start, block_frames, samples);
            cur_frame += copy_frames as u64;
            written_frames += copy_frames;
        }

        Ok(written_frames)
    }

    fn decode_block_covering(
        &mut self,
        entry_idx: usize,
        target_frame: u64,
    ) -> Checked<(u64, u32, Box<[f32]>)> {
        match &self.backends[entry_idx].codec_state {
            EntryCodecState::Mix(parts) => {
                let parts = parts.clone();
                return self.mix_block(entry_idx, &parts, target_frame);
            }
            &EntryCodecState::Fade { from, to, curve } => {
                return self.fade_block(entry_idx, (from, to), curve, target_frame);
            }
            _ => {}
        }
        let backend = &mut self.backends[entry_idx];
        let asset = backend.info.asset_id.clone();
        let total_frames = backend.info.frames;
        let channels = usize::from(backend.info.channels);

        match &mut backend.codec_state {
            EntryCodecState::Unread | EntryCodecState::Mix(_) | EntryCodecState::Fade { .. } => {
                damage(format!("{asset}: its header was not read"))
            }
            EntryCodecState::Wav => {
                let block_start = (target_frame / WAV_CACHE_BLOCK_FRAMES) * WAV_CACHE_BLOCK_FRAMES;
                let block_frames =
                    (total_frames - block_start).min(WAV_CACHE_BLOCK_FRAMES) as usize;
                let byte_len = block_frames * 4;
                let byte_off = backend.stored.data_offset + 44 + block_start * 4;
                if Vec::len(&self.scratch) < byte_len {
                    self.scratch.resize(byte_len, 0);
                }
                self.source
                    .read_exact_at(byte_off, &mut self.scratch[..byte_len])
                    .map_err(|e| Fault::Damage(e.to_string()))?;
                let samples: Box<[f32]> = self.scratch[..byte_len]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|two| f32::from(i16::from_le_bytes(*two)) * (1.0 / 32_768.0))
                    .collect();
                Ok((block_start, block_frames as u32, samples))
            }
            EntryCodecState::Qoa { header } => {
                let header = *header;
                let qoa_frame_idx = (target_frame as usize) / QOA_FRAME_LEN;
                let block_start = (qoa_frame_idx * QOA_FRAME_LEN) as u64;
                let block_frames = (total_frames - block_start).min(QOA_FRAME_LEN as u64) as usize;
                let rel_byte = qoa::frame_byte_offset(header.channels, block_start as u32)
                    .map_err(|e| Fault::Coded(Code::QoaDecodeMismatch, format!("{asset}: {e}")))?;
                let slices = block_frames.div_ceil(20);
                let frame_bytes = 8 + channels * (16 + slices * 8);
                if Vec::len(&self.scratch) < frame_bytes {
                    self.scratch.resize(frame_bytes, 0);
                }
                self.source
                    .read_exact_at(
                        backend.stored.data_offset + rel_byte as u64,
                        &mut self.scratch[..frame_bytes],
                    )
                    .map_err(|_| {
                        Fault::Coded(
                            Code::QoaDecodeMismatch,
                            format!("{asset}: truncated QOA frame"),
                        )
                    })?;
                let mut planar: Vec<Vec<f32>> = (0..channels)
                    .map(|_| Vec::with_capacity(block_frames))
                    .collect();
                let (decoded_frames, _) =
                    qoa::decode_frame(&self.scratch[..frame_bytes], &header, &mut planar).map_err(
                        |e| Fault::Coded(Code::QoaDecodeMismatch, format!("{asset}: {e}")),
                    )?;
                if decoded_frames != block_frames {
                    return coded(
                        Code::QoaDecodeMismatch,
                        format!(
                            "{asset}: QOA frame held {decoded_frames} samples, expected {block_frames}"
                        ),
                    );
                }
                let mut interleaved = Vec::with_capacity(block_frames * channels);
                if channels == 2 {
                    for (&l, &r) in planar[0].iter().zip(&planar[1]) {
                        interleaved.push(l);
                        interleaved.push(r);
                    }
                } else {
                    interleaved.extend_from_slice(&planar[0]);
                }
                Ok((
                    block_start,
                    block_frames as u32,
                    interleaved.into_boxed_slice(),
                ))
            }
            EntryCodecState::Flac {
                info,
                audio_offset,
                anchors,
            } => {
                let anchor_idx = anchors
                    .partition_point(|a| a.sample_offset <= target_frame)
                    .saturating_sub(1);
                let start_anchor = anchors[anchor_idx];
                let mut rel_pos = start_anchor.rel_byte_offset;
                let mut sample_pos = start_anchor.sample_offset;
                let mut expected_num = start_anchor.frame_number;
                let audio_payload_bytes = backend.stored.size.saturating_sub(*audio_offset);
                let checks = Checks {
                    asset: &backend.info.asset_id,
                    stored: &backend.stored,
                    chunks: &backend.chunks,
                    sha256: &backend.expected_sha256,
                };
                let member =
                    MemberSource::new(&self.source, entry_idx, checks, self.pieces.as_mut());

                loop {
                    let member_byte = *audio_offset + rel_pos;
                    let df = member.frame_at(info, member_byte, &mut self.scratch)?;

                    if df.by_sample {
                        if df.number != sample_pos {
                            return coded(
                                Code::FlacDecodeMismatch,
                                format!(
                                    "{asset}: FLAC frame sample {} out of order (expected {sample_pos})",
                                    df.number
                                ),
                            );
                        }
                    } else if let Some(exp) = expected_num
                        && df.number != exp
                    {
                        return coded(
                            Code::FlacDecodeMismatch,
                            format!(
                                "{asset}: FLAC frame {} out of order (expected {exp})",
                                df.number
                            ),
                        );
                    }

                    let frame_samples = u64::from(df.frame_samples);
                    let next_sample = sample_pos.saturating_add(frame_samples);
                    let next_rel = rel_pos.saturating_add(df.byte_len as u64);
                    if next_sample > info.total_samples
                        || next_rel > audio_payload_bytes
                        || (next_sample == info.total_samples) != (next_rel == audio_payload_bytes)
                    {
                        return coded(
                            Code::FlacDecodeMismatch,
                            format!("{asset}: FLAC stream frame length mismatch"),
                        );
                    }

                    let next_num = if df.by_sample {
                        None
                    } else {
                        Some(df.number + 1)
                    };
                    if next_sample < info.total_samples {
                        insert_flac_anchor(
                            anchors,
                            FlacAnchor {
                                sample_offset: next_sample,
                                rel_byte_offset: next_rel,
                                frame_number: next_num,
                            },
                        );
                    }

                    if target_frame < next_sample {
                        let count = df.frame_samples as usize;
                        let mut interleaved = Vec::with_capacity(count * channels);
                        if channels == 2 {
                            for (&l, &r) in df.channels[0].iter().zip(&df.channels[1]) {
                                interleaved.push((l as f32) * (1.0 / 32_768.0));
                                interleaved.push((r as f32) * (1.0 / 32_768.0));
                            }
                        } else {
                            for &m in &df.channels[0] {
                                interleaved.push((m as f32) * (1.0 / 32_768.0));
                            }
                        }
                        return Ok((sample_pos, df.frame_samples, interleaved.into_boxed_slice()));
                    }

                    rel_pos = next_rel;
                    sample_pos = next_sample;
                    expected_num = next_num;
                }
            }
        }
    }

    /// Finds a 1.x member, checks it as a whole if it has no pieces to check, and reads its header. Nothing is kept of a read
    /// that fails, so it can be tried again.
    fn find_member(&mut self, entry_idx: usize) -> Checked<()> {
        let backend = &mut self.backends[entry_idx];
        let Some(member) = &backend.member else {
            return Ok(());
        };
        backend.stored = archive::open_member_at(&self.source, member)?;
        if self.pieces.is_none() || backend.chunks.is_empty() {
            verify_backend_hashes(&self.source, backend, &mut self.scratch).map_err(|fault| {
                match fault {
                    Fault::Coded(Code::ChunkHashMismatch, message) => {
                        Fault::Coded(Code::MemberHashMismatch, message)
                    }
                    fault => fault,
                }
            })?;
        }
        let checks = Checks {
            asset: &backend.info.asset_id,
            stored: &backend.stored,
            chunks: &backend.chunks,
            sha256: &backend.expected_sha256,
        };
        let uri = &backend.info.path;
        let source = MemberSource::new(&self.source, entry_idx, checks, self.pieces.as_mut());
        let mut window = source.len().min(INITIAL_FLAC_WINDOW as u64) as usize;
        let (info, audio_offset) = loop {
            self.scratch.resize(window.max(self.scratch.len()), 0);
            source
                .read_exact_at(0, &mut self.scratch[..window])
                .map_err(|e| {
                    (source.fault.take()).unwrap_or_else(|| Fault::Damage(e.to_string()))
                })?;
            match parse_stream_info(&self.scratch[..window]) {
                // A picture before the sound can be long.
                Err(FlacError::Truncated) if (window as u64) < source.len() => {
                    window = (source.len()).min(window as u64 * 2) as usize;
                }
                Ok((info, _)) if info.bits_per_sample != 16 => {
                    return coded(
                        Code::FlacDecodeMismatch,
                        format!("{uri}: expected 16-bit stereo"),
                    );
                }
                Ok(found) => break found,
                Err(error) => return coded(Code::FlacDecodeMismatch, format!("{uri}: {error}")),
            }
        };
        v1_open::check_stream_info(
            uri,
            info.total_samples,
            info.sample_rate,
            backend.info.frames,
        )
        .map_err(refused)?;
        backend.codec_state = EntryCodecState::Flac {
            info,
            audio_offset: audio_offset as u64,
            anchors: vec![FlacAnchor {
                sample_offset: 0,
                rel_byte_offset: 0,
                frame_number: Some(0),
            }],
        };
        // From here on each piece is checked when it is read.
        backend.integrity_verified = true;
        backend.member = None;
        Ok(())
    }

    /// The samples of an entry from `start_frame`, and silence after its end.
    fn read_whole_samples(
        &mut self,
        entry_idx: usize,
        start_frame: u64,
        frames: usize,
    ) -> Checked<Vec<[i16; CHANNELS]>> {
        let mut samples = vec![0.0; frames * CHANNELS];
        self.read_entry_frames(entry_idx, start_frame, &mut samples)?;
        let both = samples.as_chunks::<CHANNELS>().0.iter();
        Ok(both.map(|s| s.map(|s| (s * 32_768.0) as i16)).collect())
    }

    fn mix_block(
        &mut self,
        entry_idx: usize,
        parts: &[usize],
        target_frame: u64,
    ) -> Checked<(u64, u32, Box<[f32]>)> {
        let (start, frames) = self.made_block(entry_idx, target_frame);
        let mut sum = vec![[0i32; CHANNELS]; frames];
        for &part in parts {
            for (into, samples) in sum
                .iter_mut()
                .zip(self.read_whole_samples(part, start, frames)?)
            {
                *into = std::array::from_fn(|c| into[c] + i32::from(samples[c]));
            }
        }
        let mixed = sum.into_iter().map(|s| s.map(v1_open::whole_sample));
        Ok((start, frames as u32, to_f32(mixed)))
    }

    fn fade_block(
        &mut self,
        entry_idx: usize,
        (from, to): (Option<usize>, Option<usize>),
        curve: JoinCurve,
        target_frame: u64,
    ) -> Checked<(u64, u32, Box<[f32]>)> {
        let all = self.backends[entry_idx].info.frames;
        let (start, frames) = self.made_block(entry_idx, target_frame);
        let out_of = match from {
            Some(scene) => {
                let begins = self.backends[scene].info.frames - all;
                Some(self.read_whole_samples(scene, begins + start, frames)?)
            }
            None => None,
        };
        let into = match to {
            Some(scene) => Some(self.read_whole_samples(scene, start, frames)?),
            None => None,
        };
        let faded = (0..frames).map(|at| {
            let (from, to) = (out_of.as_ref().map(|s| s[at]), into.as_ref().map(|s| s[at]));
            v1_open::fade(from, to, start as usize + at, all as usize, curve)
        });
        Ok((start, frames as u32, to_f32(faded)))
    }

    fn made_block(&self, entry_idx: usize, target_frame: u64) -> (u64, usize) {
        let start = target_frame - target_frame % MADE_BLOCK_FRAMES;
        let left = self.backends[entry_idx].info.frames - start;
        (start, left.min(MADE_BLOCK_FRAMES) as usize)
    }

    /// Whether the scene is long enough for a fade where it meets itself. Only then does its loop depend on its sound.
    fn may_fade(&self, scene_idx: usize) -> bool {
        self.scenes[scene_idx].frames as usize >= 2 * SEAM_FRAMES
    }

    /// Streams `scenes[scene_idx]` in bounded 4096-frame windows to compute the self-loop seam
    /// without allocating the scene's audio in RAM.
    fn compute_self_seam(&mut self, scene_idx: usize) -> Checked<StreamingJoin> {
        let entry_idx = self.scenes[scene_idx].entry_index;
        let frames = self.scenes[scene_idx].frames as usize;
        let mut seam = Seam::Cut;
        if self.may_fade(scene_idx) {
            let to_i16 = |x: f32| (x * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16;
            let mut scan = SeamScan::new(frames);
            let mut window = vec![0.0f32; 4096 * CHANNELS];
            let mut whole = Vec::with_capacity(4096);
            let mut pos = 0;
            while pos < frames {
                let n = self.read_audio_frames_checked(
                    EntryRef::Index(entry_idx),
                    pos as u64,
                    &mut window,
                )?;
                if n == 0 {
                    break;
                }
                let read = window[..n * CHANNELS].as_chunks::<CHANNELS>().0;
                whole.clear();
                whole.extend(read.iter().map(|frame| frame.map(to_i16)));
                scan.add(&whole);
                pos += n;
            }
            let Some(found) = scan.finish() else {
                return damage("truncated scene while computing self-loop seam");
            };
            seam = found;
        }
        let (leave_at, enter_at, faded) = match seam {
            Seam::Cut => (frames, 0, None),
            Seam::Fade(faded) => (frames - SEAM_FRAMES, SEAM_FRAMES, Some(faded)),
        };
        let seam_samples: Option<Box<[f32]>> = faded.map(|faded| {
            let samples = faded.as_flattened().iter();
            samples.map(|&s| f32::from(s) * (1.0 / 32_768.0)).collect()
        });
        Ok(StreamingJoin {
            entry_index: None,
            frames: seam_samples
                .as_ref()
                .map_or(0, |s| (s.len() / CHANNELS) as u64),
            leave_at,
            enter_at,
            stems: Vec::new(),
            seam_samples,
        })
    }

    fn check_route(&self, most: Option<u64>) -> Checked<()> {
        let mut total = self.final_silence_frames as u64;
        for (place, &scene) in self.order.iter().enumerate() {
            let before = place.checked_sub(1).map(|p| self.order[p]);
            let after = self.order.get(place + 1).copied();
            let Some(into) = self.join(before, Some(scene)) else {
                return damage(format!(
                    "the joins around step {} leave it no audio",
                    place + 1
                ));
            };
            let Some(out_of) = self.join(Some(scene), after) else {
                return damage(format!(
                    "the joins around step {} leave it no audio",
                    place + 1
                ));
            };
            if into.enter_at > out_of.leave_at {
                return damage(format!(
                    "the joins around step {} leave it no audio",
                    place + 1
                ));
            }
            let scene_range = into.enter_at..out_of.leave_at;
            if let Some(stay) = self.stay.as_ref().filter(|s| s.place == place) {
                let inside =
                    scene_range.start <= stay.frames.start && stay.frames.end <= scene_range.end;
                if !inside {
                    return damage("the Stay sits outside what sounds of its scene");
                }
                total += stay.frames.len() as u64;
            }
            total += into.frames + scene_range.len() as u64;
        }
        if let Some(exit) = self.join(self.order.last().copied(), None) {
            total += exit.frames;
        }
        if most.is_some_and(|most| total > most) {
            return damage("the arrangement is longer than a plain song may be");
        }
        Ok(())
    }
}
