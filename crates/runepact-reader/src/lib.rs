//! Reads a `.sasplay` song, format versions 2 and 3: the archive, its rules and its audio.
//!
//! [`open`] (also available as [`read`]) checks everything before it returns: the archive's layout, every hash, the
//! manifest's fixed values, the joins between scenes and each audio member's decode. A song it returns can be played
//! without another check. A song it refuses names one [`Code`]; the codes are the contract between readers, the
//! messages are for logs.
//!
//! For mobile, console and pak-file playback without holding the archive or full decoded audio in memory,
//! [`open_streaming`] opens any random-access [`ReadAt`] source with a bounded-RAM LRU decoded-block cache.
//!
//! How large a song may be is the player's choice, not the format's: [`open_with`] and [`open_streaming_with`] take
//! [`Limits`].
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

mod archive;
mod rules;
mod seam;
mod song;
mod streaming;
mod v1_open;
mod vfs;

use std::fmt;

pub use rules::{MULTI_STEM_V1, QOA_STEMS_V1};
pub use runepact_core::{ArtistPact, RoleId};
pub use seam::{SEAM_FRAMES, Seam, SeamScan};
pub use song::{
    AudioCodec, CHANNELS, Clip, Edge, Join, RATE, Scene, Song, Span, Stay, StemLayer, Step,
};
pub use streaming::{
    AudioEntryInfo, EntryRef, StreamingJoin, StreamingScene, StreamingSong, StreamingStemLayer,
    open_streaming, open_streaming_lazy, open_streaming_lazy_with, open_streaming_unlooped_with,
    open_streaming_with,
};
pub use vfs::{CallbackReadAt, ReadAt, ReadAtError};

macro_rules! codes {
    ($($(#[$doc:meta])* $name:ident = $text:literal,)*) => {
        /// Why a song is refused. The text is stable and shared by every reader.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum Code { $($(#[$doc])* $name,)* }

        impl Code {
            /// The code as other readers write it.
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$name => $text,)* }
            }
        }
    };
}

codes! {
    /// The archive's members are not stored in hands-off play order.
    ArchiveNotInPlayOrder = "ARCHIVE_NOT_IN_PLAY_ORDER",
    /// The archive or its manifest is damaged.
    ArchiveMalformed = "ARCHIVE_MALFORMED",
    /// A binding names another version of its audio.
    AssetShaMismatch = "ASSET_SHA_MISMATCH",
    /// One scene is trimmed by the whole join and the other is not.
    BridgeTrimsMixed = "BRIDGE_TRIMS_MIXED",
    /// A bridge trims its two scenes by different lengths.
    BridgeTrimsUnequal = "BRIDGE_TRIMS_UNEQUAL",
    /// A chunk's bytes are not the ones its table names.
    ChunkHashMismatch = "CHUNK_HASH_MISMATCH",
    /// A chunk table breaks its rules.
    ChunkTableInvalid = "CHUNK_TABLE_INVALID",
    /// A FLAC member's audio is damaged.
    FlacDecodeMismatch = "FLAC_DECODE_MISMATCH",
    /// A FLAC member is not in the song profile.
    FlacMemberInvalid = "FLAC_MEMBER_INVALID",
    /// A member's codec does not belong to the format version.
    MemberCodecMismatch = "MEMBER_CODEC_MISMATCH",
    /// A member's bytes are not the ones its pin names.
    MemberHashMismatch = "MEMBER_HASH_MISMATCH",
    /// The song leaves out a feature its version always lists.
    MissingRequiredFeature = "MISSING_REQUIRED_FEATURE",
    /// A `"multi-stem-v1"` stem descriptor breaks its routing, asset, or frame-alignment rules.
    MultiStemInvalid = "MULTI_STEM_INVALID",
    /// A provenance record breaks its rules.
    ProvenanceInvalid = "PROVENANCE_INVALID",
    /// A QOA member's audio payload is truncated or damaged.
    QoaDecodeMismatch = "QOA_DECODE_MISMATCH",
    /// A QOA member is not in the 48 kHz `"qoa-stems-v1"` profile.
    QoaMemberInvalid = "QOA_MEMBER_INVALID",
    /// The song has more or fewer scenes than its format allows.
    SceneCountOutOfRange = "SCENE_COUNT_OUT_OF_RANGE",
    /// An entrance does not trim exactly its join.
    SilenceEntranceTrim = "SILENCE_ENTRANCE_TRIM",
    /// An exit does not trim exactly its join.
    SilenceExitTrim = "SILENCE_EXIT_TRIM",
    /// The song is valid as far as it was read, but over one of the player's [`Limits`].
    SongOverPlayerLimit = "SONG_OVER_PLAYER_LIMIT",
    /// A trim is longer than its join.
    TrimLongerThanJoin = "TRIM_LONGER_THAN_JOIN",
    /// A trim does not touch the edge of its scene.
    TrimNotAtSceneEdge = "TRIM_NOT_AT_SCENE_EDGE",
    /// The song's edits are of a version this reader does not know.
    UnknownEditsVersion = "UNKNOWN_EDITS_VERSION",
    /// A fixed field holds a value outside its set.
    UnknownKind = "UNKNOWN_KIND",
    /// The song needs a feature this reader does not have.
    UnknownRequiredFeature = "UNKNOWN_REQUIRED_FEATURE",
    /// The song is of a format version this reader does not play.
    UnsupportedFormatVersion = "UNSUPPORTED_FORMAT_VERSION",
}

/// A refused song.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// The reason. Absent for a damaged version 2 song, which never had codes for damage.
    pub code: Option<Code>,
    /// The details, for a log.
    pub message: String,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.code {
            Some(code) => write!(f, "{}: {}", code.as_str(), self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for Refusal {}

/// A refusal before the song's version decides what plain damage is called.
#[derive(Debug)]
enum Fault {
    Coded(Code, String),
    /// Damage: [`Code::ArchiveMalformed`] unless the song is known to be version 2.
    Damage(String),
}

type Checked<T> = Result<T, Fault>;

fn damage<T>(message: impl Into<String>) -> Checked<T> {
    Err(Fault::Damage(message.into()))
}

fn coded<T>(code: Code, message: impl Into<String>) -> Checked<T> {
    Err(Fault::Coded(code, message.into()))
}

/// The largest song a player opens. A song over a limit is refused before the audio that crosses it is decoded.
///
/// The limits judge the lengths that the manifest states. A member with more audio than it states is decoded up to the
/// format's longest scene, 23 MB of samples in a large song, and then refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Bytes of the whole file.
    pub stored_bytes: u64,
    /// Bytes of one audio member as stored.
    pub member_bytes: u64,
    /// Stereo frames of all the audio together. Each takes 4 bytes of memory while the song is open.
    pub decoded_frames: u64,
    /// Scenes the player can hold. The format's own range is not a player's limit.
    pub scenes: u64,
}

impl Default for Limits {
    /// Room for an hour of audio, 660 MiB decoded. A player on a small device passes its own.
    fn default() -> Self {
        Self {
            stored_bytes: 512 << 20,
            member_bytes: 32 << 20,
            decoded_frames: 60 * 60 * RATE as u64,
            scenes: 15,
        }
    }
}

/// Reads and checks a whole song within the default [`Limits`]. The audio is decoded: a long song needs memory for
/// all of it.
pub fn open(bytes: &[u8]) -> Result<Song, Refusal> {
    open_with(bytes, &Limits::default())
}

/// Alias for [`open`]: reads, validates, and eagerly decodes a `.sasplay` song from memory.
pub fn read(bytes: &[u8]) -> Result<Song, Refusal> {
    open(bytes)
}

/// Alias for [`open_with`]: reads, validates, and eagerly decodes a `.sasplay` song within custom [`Limits`].
pub fn read_with(bytes: &[u8], limits: &Limits) -> Result<Song, Refusal> {
    open_with(bytes, limits)
}

/// [`open`] with a player's own limits.
pub fn open_with(bytes: &[u8], limits: &Limits) -> Result<Song, Refusal> {
    if bytes.len() as u64 > limits.stored_bytes {
        return Err(Refusal {
            code: Some(Code::SongOverPlayerLimit),
            message: format!(
                "storedBytes: the song is {} bytes; this player opens up to {}",
                bytes.len(),
                limits.stored_bytes
            ),
        });
    }
    if v1_open::looks_like_v1_open(&bytes) {
        return v1_open::open_v1_open(bytes, limits);
    }
    let mut version = archive::learn_version(bytes);
    rules::read(bytes, limits, &mut version).map_err(|fault| match fault {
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
    })
}
