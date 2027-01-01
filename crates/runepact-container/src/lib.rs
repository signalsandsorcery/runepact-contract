//! `runepact-container`: `#![no_std]` Layer-4 container and seed profiles for Runepact 1.0.
//!
//! Implements two interchangeable serializations of a [`RunepactWork`]:
//! - **Profile A (`.sasplay` Progressive Stored ZIP):** uncompressed (`method = 0`) PKZIP archive
//!   with `manifest.json` first, 1-MiB progressive SHA-256 chunk verification on all referenced
//!   [`BakedAudioAsset`] members, and forward-compatible skipping of unreferenced optional archive
//!   members (e.g. visual tracks, spatial HRTFs, or auxiliary metadata).
//! - **Profile B (`.sasseed` Pure Symbolic / Generative Seed):** compact UTF-8 JSON seed document
//!   capped at [`MAX_SASSEED_BYTES`] (`50 KiB`) containing zero `BakedAudio` rungs.
#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use runepact_core::{
    BakedAudioAsset, CoreError, RealizationSpec, RunepactWork, parse_work_json, verify_reader,
    verify_writer,
};
use sha2::{Digest, Sha256};

/// Canonical manifest entry name inside a `.sasplay` archive.
pub const MANIFEST_MEMBER_NAME: &str = "manifest.json";

/// Progressive SHA-256 verification chunk size (`1 MiB`).
pub const PROGRESSIVE_CHUNK_BYTES: usize = 1_048_576;

/// Maximum serialized byte size of a `.sasseed` pure symbolic/generative seed (`50 KiB`).
pub const MAX_SASSEED_BYTES: usize = 50 * 1024;

/// Stable machine-readable Layer-4 container error codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerErrorCode {
    /// Underlying Layer-1/2 manifest validation failed.
    CoreValidationFailed,
    /// Malformed JSON or PKZIP structure / CRC-32 mismatch.
    MalformedContainer,
    /// Unsafe (`..`, leading `/`, `\`) or duplicate archive member path.
    InvalidMemberPath,
    /// Archive is missing `manifest.json` or a referenced `BakedAudioAsset` URI.
    MissingReferencedMember,
    /// Referenced `BakedAudioAsset` SHA-256 or 1-MiB progressive `chunkSha256` mismatch.
    AssetHashMismatch,
    /// `.sasseed` profile contains a `BakedAudio` rung.
    BakedAudioForbiddenInSeed,
    /// `.sasseed` profile exceeds `50 KiB` (`51,200` bytes).
    SeedSizeLimitExceeded,
}

impl ContainerErrorCode {
    /// Stable uppercase error code string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CoreValidationFailed => "CORE_VALIDATION_FAILED",
            Self::MalformedContainer => "MALFORMED_CONTAINER",
            Self::InvalidMemberPath => "INVALID_MEMBER_PATH",
            Self::MissingReferencedMember => "MISSING_REFERENCED_MEMBER",
            Self::AssetHashMismatch => "ASSET_HASH_MISMATCH",
            Self::BakedAudioForbiddenInSeed => "BAKED_AUDIO_FORBIDDEN_IN_SEED",
            Self::SeedSizeLimitExceeded => "SEED_SIZE_LIMIT_EXCEEDED",
        }
    }
}

/// Error returned by `.sasplay` or `.sasseed` container operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerError {
    /// Machine-readable container error code.
    pub code: ContainerErrorCode,
    /// Optional underlying Layer-1/2 core error when `code == CoreValidationFailed`.
    pub core_error: Option<CoreError>,
    /// Human-readable diagnostic message.
    pub detail: String,
}

impl ContainerError {
    fn new(code: ContainerErrorCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            core_error: None,
            detail: detail.into(),
        }
    }

    fn from_core(err: CoreError) -> Self {
        let detail = err.to_string();
        Self {
            code: ContainerErrorCode::CoreValidationFailed,
            core_error: Some(err),
            detail,
        }
    }
}

impl fmt::Display for ContainerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.detail)
    }
}

impl core::error::Error for ContainerError {}

/// Computes lowercase 64-character hex SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use core::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Computes 1-MiB progressive lowercase hex SHA-256 chunk digests for `bytes`.
#[must_use]
pub fn progressive_chunk_hashes(bytes: &[u8]) -> Vec<String> {
    if bytes.is_empty() {
        return Vec::new();
    }
    bytes
        .chunks(PROGRESSIVE_CHUNK_BYTES)
        .map(sha256_hex)
        .collect()
}

/// Opened `.sasplay` container with verified manifest, referenced audio slices, and optional members.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenedSasplayArchive {
    /// Validated Layer-1/2 work manifest.
    pub work: RunepactWork,
    /// All stored archive members keyed by relative archive path (including optional unreferenced members).
    pub members: BTreeMap<String, Vec<u8>>,
}

impl OpenedSasplayArchive {
    /// Looks up the raw bytes of an archive member by relative URI.
    #[must_use]
    pub fn member(&self, uri: &str) -> Option<&[u8]> {
        self.members.get(uri).map(Vec::as_slice)
    }
}

/// Serializes and validates a `.sasseed` pure symbolic/generative seed (`<= 50 KiB`, zero baked PCM).
pub fn write_sasseed(work: &RunepactWork) -> Result<Vec<u8>, ContainerError> {
    ensure_no_baked_audio(work)?;
    verify_writer(work).map_err(ContainerError::from_core)?;
    let bytes = serde_json::to_vec(work)
        .map_err(|e| ContainerError::new(ContainerErrorCode::MalformedContainer, e.to_string()))?;
    if bytes.len() > MAX_SASSEED_BYTES {
        return Err(ContainerError::new(
            ContainerErrorCode::SeedSizeLimitExceeded,
            format!(
                ".sasseed payload is {} bytes (limit is {MAX_SASSEED_BYTES})",
                bytes.len()
            ),
        ));
    }
    Ok(bytes)
}

/// Opens and forward-compatibly validates a `.sasseed` pure symbolic/generative seed.
pub fn open_sasseed(
    bytes: &[u8],
    supported_extensions: &[&str],
) -> Result<RunepactWork, ContainerError> {
    if bytes.len() > MAX_SASSEED_BYTES {
        return Err(ContainerError::new(
            ContainerErrorCode::SeedSizeLimitExceeded,
            format!(
                ".sasseed payload is {} bytes (limit is {MAX_SASSEED_BYTES})",
                bytes.len()
            ),
        ));
    }
    let work = parse_work_json(bytes)
        .map_err(|e| ContainerError::new(ContainerErrorCode::MalformedContainer, e))?;
    ensure_no_baked_audio(&work)?;
    verify_reader(&work, supported_extensions).map_err(ContainerError::from_core)?;
    Ok(work)
}

fn ensure_no_baked_audio(work: &RunepactWork) -> Result<(), ContainerError> {
    let has_baked = work
        .nodes
        .iter()
        .flat_map(|n| n.realizations.iter())
        .chain(work.edges.iter().flat_map(|e| e.realizations.iter()))
        .any(|r| !r.is_seed_compatible());
    if has_baked {
        return Err(ContainerError::new(
            ContainerErrorCode::BakedAudioForbiddenInSeed,
            ".sasseed profile forbids BakedAudio realization rungs",
        ));
    }
    Ok(())
}

fn validate_member_path(path: &str) -> Result<(), ContainerError> {
    if path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(ContainerError::new(
            ContainerErrorCode::InvalidMemberPath,
            format!("unsafe or malformed archive member path '{path}'"),
        ));
    }
    Ok(())
}

fn collect_baked_assets(work: &RunepactWork) -> Vec<&BakedAudioAsset> {
    let mut out = Vec::new();
    for rung in work
        .nodes
        .iter()
        .flat_map(|n| n.realizations.iter())
        .chain(work.edges.iter().flat_map(|e| e.realizations.iter()))
    {
        if let RealizationSpec::BakedAudio { assets, .. } = rung {
            out.extend(assets.iter());
        }
    }
    out
}

fn verify_referenced_assets(
    work: &RunepactWork,
    members: &BTreeMap<String, Vec<u8>>,
) -> Result<(), ContainerError> {
    for asset in collect_baked_assets(work) {
        validate_member_path(&asset.uri)?;
        let bytes = members.get(&asset.uri).ok_or_else(|| {
            ContainerError::new(
                ContainerErrorCode::MissingReferencedMember,
                format!("missing referenced BakedAudio member '{}'", asset.uri),
            )
        })?;
        let actual_sha = sha256_hex(bytes);
        if !actual_sha.eq_ignore_ascii_case(&asset.sha256) {
            return Err(ContainerError::new(
                ContainerErrorCode::AssetHashMismatch,
                format!(
                    "SHA-256 mismatch on '{}' (expected {}, got {actual_sha})",
                    asset.uri, asset.sha256
                ),
            ));
        }
        if !asset.chunk_sha256.is_empty() {
            let expected_chunks = progressive_chunk_hashes(bytes);
            if expected_chunks.len() != asset.chunk_sha256.len()
                || expected_chunks
                    .iter()
                    .zip(asset.chunk_sha256.iter())
                    .any(|(a, b)| !a.eq_ignore_ascii_case(b))
            {
                return Err(ContainerError::new(
                    ContainerErrorCode::AssetHashMismatch,
                    format!("progressive 1-MiB chunkSha256 mismatch on '{}'", asset.uri),
                ));
            }
        }
    }
    Ok(())
}

/// Writes a `.sasplay` Stored-ZIP archive with `manifest.json` first, verifying strict writer rules
/// and all referenced [`BakedAudioAsset`] hashes. Additional optional members in `extra_members`
/// are included for extensibility.
pub fn write_sasplay_archive(
    work: &RunepactWork,
    members: &BTreeMap<String, Vec<u8>>,
) -> Result<Vec<u8>, ContainerError> {
    verify_writer(work).map_err(ContainerError::from_core)?;
    if members.contains_key(MANIFEST_MEMBER_NAME) {
        return Err(ContainerError::new(
            ContainerErrorCode::InvalidMemberPath,
            "caller members map must not override manifest.json",
        ));
    }
    for path in members.keys() {
        validate_member_path(path)?;
    }
    verify_referenced_assets(work, members)?;

    let manifest_bytes = serde_json::to_vec_pretty(work)
        .map_err(|e| ContainerError::new(ContainerErrorCode::MalformedContainer, e.to_string()))?;

    let mut ordered: Vec<(&str, &[u8])> = Vec::with_capacity(1 + members.len());
    ordered.push((MANIFEST_MEMBER_NAME, manifest_bytes.as_slice()));
    for (path, data) in members {
        ordered.push((path.as_str(), data.as_slice()));
    }
    encode_stored_zip(&ordered)
}

/// Opens a `.sasplay` Stored-ZIP archive using forward-compatible [`verify_reader`] semantics.
///
/// Unreferenced optional archive members (visual tracks, spatial HRTFs, vendor blobs) are
/// preserved in [`OpenedSasplayArchive::members`] and never cause rejection, while all
/// referenced [`BakedAudioAsset`] hashes and CRC-32 checksums are strictly verified.
pub fn open_sasplay_archive(
    archive_bytes: &[u8],
    supported_extensions: &[&str],
) -> Result<OpenedSasplayArchive, ContainerError> {
    let entries = decode_stored_zip(archive_bytes)?;
    let mut members = BTreeMap::new();
    for (name, data) in entries {
        validate_member_path(&name)?;
        if members.insert(name.clone(), data).is_some() {
            return Err(ContainerError::new(
                ContainerErrorCode::InvalidMemberPath,
                format!("duplicate archive member '{name}'"),
            ));
        }
    }
    let manifest_bytes = members.get(MANIFEST_MEMBER_NAME).ok_or_else(|| {
        ContainerError::new(
            ContainerErrorCode::MissingReferencedMember,
            "archive lacks manifest.json",
        )
    })?;
    let work = parse_work_json(manifest_bytes)
        .map_err(|e| ContainerError::new(ContainerErrorCode::MalformedContainer, e))?;
    verify_reader(&work, supported_extensions).map_err(ContainerError::from_core)?;
    verify_referenced_assets(&work, &members)?;
    Ok(OpenedSasplayArchive { work, members })
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn encode_stored_zip(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, ContainerError> {
    if entries.len() > usize::from(u16::MAX) {
        return Err(ContainerError::new(
            ContainerErrorCode::MalformedContainer,
            "too many ZIP entries",
        ));
    }
    let mut out = Vec::new();
    let mut central = Vec::new();

    for &(name, data) in entries {
        let name_bytes = name.as_bytes();
        let offset = u32::try_from(out.len()).map_err(|_| {
            ContainerError::new(ContainerErrorCode::MalformedContainer, "ZIP > 4 GiB")
        })?;
        let size = u32::try_from(data.len()).map_err(|_| {
            ContainerError::new(ContainerErrorCode::MalformedContainer, "member > 4 GiB")
        })?;
        let name_len = u16::try_from(name_bytes.len()).map_err(|_| {
            ContainerError::new(
                ContainerErrorCode::InvalidMemberPath,
                "member path too long",
            )
        })?;
        let sum = crc32(data);

        // Local file header (30 bytes + name + stored data).
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
        out.extend_from_slice(&0u16.to_le_bytes()); // method 0 = Stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&sum.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header (46 bytes + name).
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
        central.extend_from_slice(&0u16.to_le_bytes()); // Stored
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&sum.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra
        central.extend_from_slice(&0u16.to_le_bytes()); // comment
        central.extend_from_slice(&0u16.to_le_bytes()); // disk
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = u32::try_from(out.len())
        .map_err(|_| ContainerError::new(ContainerErrorCode::MalformedContainer, "ZIP > 4 GiB"))?;
    let cd_size = u32::try_from(central.len())
        .map_err(|_| ContainerError::new(ContainerErrorCode::MalformedContainer, "CD > 4 GiB"))?;
    let count = entries.len() as u16;

    out.extend_from_slice(&central);
    // End of central directory record (22 bytes).
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

fn read_u16(buf: &[u8], pos: usize) -> Result<u16, ContainerError> {
    let slice = buf.get(pos..pos + 2).ok_or_else(|| {
        ContainerError::new(
            ContainerErrorCode::MalformedContainer,
            "truncated ZIP header",
        )
    })?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(buf: &[u8], pos: usize) -> Result<u32, ContainerError> {
    let slice = buf.get(pos..pos + 4).ok_or_else(|| {
        ContainerError::new(
            ContainerErrorCode::MalformedContainer,
            "truncated ZIP header",
        )
    })?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn decode_stored_zip(buf: &[u8]) -> Result<Vec<(String, Vec<u8>)>, ContainerError> {
    if buf.len() < 22 {
        return Err(ContainerError::new(
            ContainerErrorCode::MalformedContainer,
            "ZIP shorter than EOCD record",
        ));
    }
    // Locate EOCD scanning backwards up to 64 KiB comment window.
    let min_eocd = buf.len().saturating_sub(22 + 65_535);
    let mut eocd_pos = None;
    let mut idx = buf.len() - 22;
    loop {
        if read_u32(buf, idx)? == 0x0605_4b50 {
            let comment_len = usize::from(read_u16(buf, idx + 20)?);
            if idx + 22 + comment_len == buf.len() {
                eocd_pos = Some(idx);
                break;
            }
        }
        if idx == min_eocd {
            break;
        }
        idx -= 1;
    }
    let eocd = eocd_pos.ok_or_else(|| {
        ContainerError::new(ContainerErrorCode::MalformedContainer, "missing ZIP EOCD")
    })?;
    let total_entries = usize::from(read_u16(buf, eocd + 10)?);
    let cd_size = read_u32(buf, eocd + 12)? as usize;
    let cd_offset = read_u32(buf, eocd + 16)? as usize;
    if cd_offset.checked_add(cd_size).is_none_or(|end| end > eocd) {
        return Err(ContainerError::new(
            ContainerErrorCode::MalformedContainer,
            "central directory bounds invalid",
        ));
    }

    let mut entries = Vec::with_capacity(total_entries);
    let mut cursor = cd_offset;
    for _ in 0..total_entries {
        if cursor + 46 > cd_offset + cd_size || read_u32(buf, cursor)? != 0x0201_4b50 {
            return Err(ContainerError::new(
                ContainerErrorCode::MalformedContainer,
                "invalid central directory header",
            ));
        }
        let method = read_u16(buf, cursor + 10)?;
        if method != 0 {
            return Err(ContainerError::new(
                ContainerErrorCode::MalformedContainer,
                format!("unsupported ZIP compression method {method} (Runepact requires Stored=0)"),
            ));
        }
        let expected_crc = read_u32(buf, cursor + 16)?;
        let comp_size = read_u32(buf, cursor + 20)? as usize;
        let uncomp_size = read_u32(buf, cursor + 24)? as usize;
        if comp_size != uncomp_size {
            return Err(ContainerError::new(
                ContainerErrorCode::MalformedContainer,
                "Stored ZIP entry compressed/uncompressed size mismatch",
            ));
        }
        let name_len = usize::from(read_u16(buf, cursor + 28)?);
        let extra_len = usize::from(read_u16(buf, cursor + 30)?);
        let comment_len = usize::from(read_u16(buf, cursor + 32)?);
        let local_offset = read_u32(buf, cursor + 42)? as usize;

        let name_slice = buf
            .get(cursor + 46..cursor + 46 + name_len)
            .ok_or_else(|| {
                ContainerError::new(ContainerErrorCode::MalformedContainer, "truncated CD name")
            })?;
        let name = core::str::from_utf8(name_slice)
            .map_err(|_| {
                ContainerError::new(
                    ContainerErrorCode::InvalidMemberPath,
                    "member name is not valid UTF-8",
                )
            })?
            .to_string();
        cursor += 46 + name_len + extra_len + comment_len;

        // Read local file header at local_offset.
        if local_offset + 30 > cd_offset || read_u32(buf, local_offset)? != 0x0403_4b50 {
            return Err(ContainerError::new(
                ContainerErrorCode::MalformedContainer,
                "invalid local file header",
            ));
        }
        let local_name_len = usize::from(read_u16(buf, local_offset + 26)?);
        let local_extra_len = usize::from(read_u16(buf, local_offset + 28)?);
        let data_start = local_offset + 30 + local_name_len + local_extra_len;
        let data_end = data_start.checked_add(uncomp_size).ok_or_else(|| {
            ContainerError::new(ContainerErrorCode::MalformedContainer, "ZIP entry overflow")
        })?;
        if data_end > cd_offset {
            return Err(ContainerError::new(
                ContainerErrorCode::MalformedContainer,
                "ZIP entry overlaps central directory",
            ));
        }
        let data = &buf[data_start..data_end];
        if crc32(data) != expected_crc {
            return Err(ContainerError::new(
                ContainerErrorCode::MalformedContainer,
                format!("CRC-32 mismatch on archive member '{name}'"),
            ));
        }
        entries.push((name, data.to_vec()));
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use runepact_core::{
        ArtistPact, AudioCodec, BakedAudioAsset, BusLayout, DEFAULT_TICKS_PER_QUARTER,
        ExpressionAxes, FormNode, HarmonicMap, MeterSpec, OccupancyWindows, ProvenanceRecord,
        RUNEPACT_PROTOCOL_VERSION, RealizationSpec, RoleId, SymbolicNote,
    };

    fn seed_work() -> RunepactWork {
        RunepactWork {
            protocol_version: RUNEPACT_PROTOCOL_VERSION.to_string(),
            work_id: "seed-demo".to_string(),
            title: "Pure Seed".to_string(),
            ticks_per_quarter: DEFAULT_TICKS_PER_QUARTER,
            entry_node: "intro".to_string(),
            extensions_used: vec!["runepact.symbolic_seed.v1".to_string()],
            extensions_required: vec!["runepact.symbolic_seed.v1".to_string()],
            pact: ArtistPact::default(),
            provenance: ProvenanceRecord::default(),
            nodes: vec![FormNode {
                id: "intro".to_string(),
                title: None,
                milli_bpm: 110_000,
                tempo_curve: None,
                meter: MeterSpec::common_time(),
                length_ticks: 3_840,
                pre_entry_ticks: 0,
                post_exit_tail_ticks: 0,
                safe_loop_span: None,
                cue_markers: BTreeMap::new(),
                harmonic_map: HarmonicMap::default(),
                occupancy: OccupancyWindows::default(),
                expression: ExpressionAxes::default(),
                realizations: vec![RealizationSpec::SymbolicScore {
                    patch_family: "warm-pad".to_string(),
                    notes: vec![SymbolicNote {
                        start_tick: 0,
                        duration_ticks: 1_920,
                        pitch: 60,
                        detune_cents: 0.0,
                        velocity: 0.8,
                        channel: 0,
                    }],
                    vendor: BTreeMap::new(),
                }],
                extensions: BTreeMap::new(),
            }],
            edges: Vec::new(),
            extensions: BTreeMap::new(),
        }
    }

    #[test]
    fn sasseed_roundtrips_under_50_kib_and_rejects_baked_audio() {
        let work = seed_work();
        let bytes = write_sasseed(&work).unwrap();
        assert!(bytes.len() < MAX_SASSEED_BYTES);
        let reopened = open_sasseed(&bytes, &["runepact.symbolic_seed.v1"]).unwrap();
        assert_eq!(reopened, work);

        // Unsupported required extension must be rejected cleanly on open_sasseed.
        let err = open_sasseed(&bytes, &[]).unwrap_err();
        assert_eq!(err.code, ContainerErrorCode::CoreValidationFailed);
    }

    #[test]
    fn sasplay_archive_skips_unreferenced_optional_members_and_verifies_chunk_hashes() {
        let audio_bytes = vec![0x42u8; 4096];
        let digest = sha256_hex(&audio_bytes);
        let chunks = progressive_chunk_hashes(&audio_bytes);

        let work = RunepactWork {
            protocol_version: RUNEPACT_PROTOCOL_VERSION.to_string(),
            work_id: "archive-demo".to_string(),
            title: "Archive Song".to_string(),
            ticks_per_quarter: DEFAULT_TICKS_PER_QUARTER,
            entry_node: "main".to_string(),
            extensions_used: vec!["runepact.visual_shader.v1".to_string()],
            extensions_required: Vec::new(),
            pact: ArtistPact::default(),
            provenance: ProvenanceRecord::default(),
            nodes: vec![FormNode {
                id: "main".to_string(),
                title: None,
                milli_bpm: 128_000,
                tempo_curve: None,
                meter: MeterSpec::common_time(),
                length_ticks: 7_680,
                pre_entry_ticks: 0,
                post_exit_tail_ticks: 960,
                safe_loop_span: None,
                cue_markers: BTreeMap::new(),
                harmonic_map: HarmonicMap::default(),
                occupancy: OccupancyWindows::default(),
                expression: ExpressionAxes::default(),
                realizations: vec![RealizationSpec::BakedAudio {
                    bus_layout: BusLayout::RoleBuses,
                    sample_rate_hz: 48_000,
                    assets: vec![BakedAudioAsset {
                        asset_id: "drums".to_string(),
                        uri: "audio/drums.qoa".to_string(),
                        codec: AudioCodec::Qoa,
                        role: Some(RoleId::Drums),
                        spatial: None,
                        first_sample: 77,
                        trim_start_frames: 0,
                        frame_count: 96_000,
                        sha256: digest,
                        chunk_sha256: chunks,
                    }],
                }],
                extensions: BTreeMap::new(),
            }],
            edges: Vec::new(),
            extensions: BTreeMap::new(),
        };

        let mut members = BTreeMap::new();
        members.insert("audio/drums.qoa".to_string(), audio_bytes.clone());
        // Unreferenced optional future member (shader / spatial HRTF) MUST NOT be rejected!
        members.insert(
            "visuals/aurora.wgsl".to_string(),
            b"@fragment fn main() {}".to_vec(),
        );

        let zip = write_sasplay_archive(&work, &members).unwrap();
        let opened = open_sasplay_archive(&zip, &[]).unwrap();
        assert_eq!(opened.work, work);
        assert_eq!(
            opened.member("audio/drums.qoa"),
            Some(audio_bytes.as_slice())
        );
        assert_eq!(
            opened.member("visuals/aurora.wgsl"),
            Some(b"@fragment fn main() {}".as_slice())
        );
    }
}
