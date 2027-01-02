//! The rules of format versions 2 and 3, in the order every reader judges them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use scriptorium_codec::qoa::{self, QOA_FRAME_LEN};
use scriptorium_flac::{FlacError, SeekPoint, StreamInfo, decode_stereo_16};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::archive::{self, LARGE, MULTI_STEM, Member, PLAIN};
use crate::song::{AudioCodec, CHANNELS, Clip, DecodedAsset, RATE, Song};
use crate::{Checked, Code, Fault, Limits, coded, damage};

pub(crate) const LARGE_ARCHIVE: &str = "large-archive-v1";
/// The most scenes of a large or multi-stem song.
const LARGE_SCENES: usize = 15;
pub(crate) const GENERATED_EDGES: &str = "generated-entrances-v1";
const FLAC_MEMBERS: &str = "flac-members-v1";
/// Extension / required-feature identifier for discrete named and routed per-scene / per-join audio stems.
pub const MULTI_STEM_V1: &str = "multi-stem-v1";
/// Extension / required-feature identifier for Quite OK Audio (`qoaf`) stem and clip members.
pub const QOA_STEMS_V1: &str = "qoa-stems-v1";

const V2: [&str; 3] = [
    "artist-stay-v1",
    "edited-transitions-v1",
    "one-sided-fades-v1",
];

/// A scene's longest length, in a plain and in a large song.
pub(crate) const SCENE_FRAMES: i64 = 1_536_000;
pub(crate) const LARGE_SCENE_FRAMES: i64 = 5_760_000;
/// A join's longest length in a plain and in a large song.
pub(crate) const JOIN_FRAMES: i64 = 499_999;
pub(crate) const LARGE_JOIN_FRAMES: i64 = 960_000;
/// The longest hands-off route of a plain song.
pub(crate) const ROUTE_FRAMES: u64 = 5_000_000;

const CHUNK_BYTES: i64 = 1 << 20;
pub(crate) const FLAC_BLOCK: i64 = 4096;
pub(crate) const QOA_BLOCK: i64 = QOA_FRAME_LEN as i64;
const MAX_BLOCKS_PER_CHUNK: i64 = 128;
pub(crate) const PROVENANCE: &str = "provenance.json";
pub(crate) const MAX_PROVENANCE: usize = 2 * 1024 * 1024;

/// Validated stem routing and asset binding parsed from `manifest.json`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ParsedStemSpec {
    pub id: String,
    pub role: String,
    pub asset_id: String,
    pub bus: Option<String>,
    pub ducking_group: Option<String>,
    pub gain_db: f64,
    pub muted_by_default: bool,
}

pub(crate) type ParsedJoinStemMap = BTreeMap<(Option<String>, Option<String>), Vec<ParsedStemSpec>>;

pub(crate) fn field<'a>(value: &'a Value, name: &str) -> Checked<&'a Value> {
    match value.get(name) {
        Some(found) => Ok(found),
        None => damage(format!("the manifest has no {name} where one belongs")),
    }
}

pub(crate) fn text<'a>(value: &'a Value, name: &str) -> Checked<&'a str> {
    match field(value, name)?.as_str() {
        Some(found) => Ok(found),
        None => damage(format!("{name} is not text")),
    }
}

pub(crate) fn whole(value: &Value, name: &str) -> Checked<i64> {
    match field(value, name)?.as_i64() {
        Some(found) => Ok(found),
        None => damage(format!("{name} is not a whole number")),
    }
}

pub(crate) fn list<'a>(value: &'a Value, name: &str) -> Checked<&'a Vec<Value>> {
    match field(value, name)?.as_array() {
        Some(found) => Ok(found),
        None => damage(format!("{name} is not a list")),
    }
}

pub(crate) fn object<'a>(value: &'a Value, name: &str) -> Checked<&'a Map<String, Value>> {
    match field(value, name)?.as_object() {
        Some(found) => Ok(found),
        None => damage(format!("{name} is not an object")),
    }
}

/// The scene at one end of a join; silence is `None`.
pub(crate) fn endpoint(end: &Value) -> Checked<Option<&str>> {
    if text(end, "kind")? == "scene" {
        text(end, "sceneId").map(Some)
    } else {
        Ok(None)
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) fn is_hash(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn lists(manifest: &Value, feature: &str) -> bool {
    manifest["requiredFeatures"]
        .as_array()
        .is_some_and(|features| features.iter().any(|name| name == feature))
}

fn array_lists(manifest: &Value, key: &str, name: &str) -> bool {
    manifest
        .get(key)
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().any(|item| item == name))
}

/// Returns `true` when `name` is declared in `requiredFeatures`, `extensionsUsed`, or `extensions`.
pub(crate) fn declares_extension(manifest: &Value, name: &str) -> bool {
    lists(manifest, name)
        || array_lists(manifest, "extensionsUsed", name)
        || array_lists(manifest, "extensions", name)
}

pub(crate) fn read(bytes: &[u8], limits: &Limits, version: &mut Option<i64>) -> Checked<Song> {
    let peeked = archive::peek(bytes);
    let large = peeked
        .as_ref()
        .is_some_and(|manifest| lists(manifest, LARGE_ARCHIVE));
    let multi_stem_peek = peeked
        .as_ref()
        .is_some_and(|manifest| declares_extension(manifest, MULTI_STEM_V1));
    if !large
        && !multi_stem_peek
        && let Some(manifest) = peeked.filter(|_| !archive::is_plain(bytes))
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
    let (manifest, order, members) = archive::read(bytes, bounds)?;
    let format = format_gate(&manifest, version)?;
    let multi_stem = declares_extension(&manifest, MULTI_STEM_V1);
    let qoa_stems = declares_extension(&manifest, QOA_STEMS_V1);
    if (!large && lists(&manifest, LARGE_ARCHIVE)) || (!multi_stem_peek && multi_stem) {
        return damage("expected a bounded stored ZIP directory");
    }
    let has_provenance = members.contains_key(PROVENANCE);
    let decoded_assets = assets(
        &manifest, members, format, large, multi_stem, qoa_stems, limits,
    )?;
    let asset_meta: BTreeMap<String, (u64, AudioCodec, u8)> = decoded_assets
        .iter()
        .map(|(k, v)| (k.clone(), (v.clip.frames() as u64, v.codec, v.channels)))
        .collect();
    let (scene_stems, join_stems) = parse_all_stem_descriptors(&manifest, &asset_meta)?;
    bindings(&manifest)?;
    let lengths: BTreeMap<String, u64> = decoded_assets
        .iter()
        .map(|(k, v)| (k.clone(), v.clip.frames() as u64))
        .collect();
    trims_by_lengths(&manifest, &lengths)?;
    if format == 3 {
        play_order(&manifest, &order, has_provenance)?;
    }
    Song::build(
        &manifest,
        format,
        &decoded_assets,
        &scene_stems,
        &join_stems,
        multi_stem,
        qoa_stems,
        (!large && !multi_stem).then_some(ROUTE_FRAMES),
    )
}

/// The format version and required features, judged before anything else is read.
pub(crate) fn format_gate(manifest: &Value, version: &mut Option<i64>) -> Checked<u8> {
    if !manifest.is_object() {
        return damage("the manifest is not a JSON object");
    }
    *version = manifest["proposalVersion"].as_i64();
    let (format, known): (u8, &[&str]) = match *version {
        Some(2) => (2, &V2),
        Some(3) => (
            3,
            &[
                V2[0],
                V2[1],
                V2[2],
                FLAC_MEMBERS,
                GENERATED_EDGES,
                LARGE_ARCHIVE,
                MULTI_STEM_V1,
                QOA_STEMS_V1,
            ],
        ),
        _ => {
            return coded(
                Code::UnsupportedFormatVersion,
                format!(
                    "this reader plays versions 2 and 3; this song is version {}",
                    manifest["proposalVersion"]
                ),
            );
        }
    };
    let Some(features) = manifest["requiredFeatures"].as_array() else {
        return coded(
            Code::UnknownRequiredFeature,
            "requiredFeatures is not a list",
        );
    };
    for feature in features {
        if !feature.as_str().is_some_and(|name| known.contains(&name)) {
            return coded(
                Code::UnknownRequiredFeature,
                format!("this reader does not have {feature}"),
            );
        }
    }
    if format == 3 {
        for feature in [V2[0], V2[1], V2[2]] {
            if !lists(manifest, feature) {
                return coded(
                    Code::MissingRequiredFeature,
                    format!("a version 3 song lists {feature}"),
                );
            }
        }
        if !lists(manifest, FLAC_MEMBERS) && !lists(manifest, QOA_STEMS_V1) {
            return coded(
                Code::MissingRequiredFeature,
                format!("a version 3 song lists {FLAC_MEMBERS}"),
            );
        }
        fixed_values(manifest)?;
        scene_count(manifest)?;
    }
    Ok(format)
}

/// A plain version 3 song has three scenes; a large or multi-stem one has 1 to [`LARGE_SCENES`].
fn scene_count(manifest: &Value) -> Checked<()> {
    let Some(scenes) = manifest["song"]["scenes"].as_object() else {
        return Ok(()); // damage, found where the scenes are read
    };
    let (allowed, says) =
        if lists(manifest, LARGE_ARCHIVE) || declares_extension(manifest, MULTI_STEM_V1) {
            (1..=LARGE_SCENES, "a large song has 1 to 15")
        } else {
            (3..=3, "a version 3 song has 3")
        };
    if allowed.contains(&scenes.len()) {
        return Ok(());
    }
    coded(
        Code::SceneCountOutOfRange,
        format!("the song has {} scenes; {says}", scenes.len()),
    )
}

fn fixed_values(manifest: &Value) -> Checked<()> {
    let edits = &manifest["edits"];
    if edits["version"].as_i64() != Some(1) {
        return coded(
            Code::UnknownEditsVersion,
            format!(
                "the song's edits are version {}; this reader knows version 1",
                edits["version"]
            ),
        );
    }
    let rows =
        |value: &'static str, rows: &Value, own: &'static str, known: &'static [&'static str]| {
            for (index, row) in rows.as_array().into_iter().flatten().enumerate() {
                if !row.is_object() {
                    continue;
                }
                let ends: &[&str] = &["scene", "silence"];
                for (name, found, allowed) in [
                    (own, &row[own], known),
                    ("from.kind", &row["from"]["kind"], ends),
                    ("to.kind", &row["to"]["kind"], ends),
                ] {
                    if !found.as_str().is_some_and(|kind| allowed.contains(&kind)) {
                        return coded(
                            Code::UnknownKind,
                            format!(
                                "{value}[{index}].{name} is {found}; expected one of {}",
                                allowed.join(", ")
                            ),
                        );
                    }
                }
            }
            Ok(())
        };
    rows(
        "edits.treatments",
        &edits["treatments"],
        "kind",
        &["fade", "cut"],
    )?;
    rows(
        "directedTransitions",
        &manifest["directedTransitions"],
        "authoredKind",
        &["entrance", "exit", "crossfade"],
    )
}

/// Collects `(scene_length_assets, primary_stereo_assets)` from `manifest`.
pub(crate) fn classify_assets(
    manifest: &Value,
    multi_stem: bool,
) -> Checked<(BTreeSet<String>, BTreeSet<String>)> {
    let listed = object(field(manifest, "song")?, "scenes")?;
    let mut scene_length = BTreeSet::new();
    let mut primary = BTreeSet::new();
    for scene in listed.values() {
        let a = text(scene, "asset")?.to_owned();
        scene_length.insert(a.clone());
        primary.insert(a);
        if multi_stem && let Some(raw_stems) = scene.get("stems") {
            collect_stem_asset_ids(raw_stems, &mut scene_length);
        }
    }
    if let Some(treatments) = manifest
        .get("edits")
        .and_then(|e| e.get("treatments"))
        .and_then(Value::as_array)
    {
        for row in treatments {
            if let Some(a) = row.get("overlapAsset").and_then(Value::as_str) {
                primary.insert(a.to_owned());
            }
            primary.extend(alternates(row)?.into_iter().map(str::to_owned));
        }
    }
    Ok((scene_length, primary))
}

/// The other sounds of a treatment's way, its `alternateOverlapAssets`. They share its trims, and a player plays one of
/// them or the `overlapAsset` each time.
pub(crate) fn alternates(row: &Value) -> Checked<Vec<&str>> {
    let Some(raw) = row.get("alternateOverlapAssets") else {
        return Ok(Vec::new());
    };
    let listed = raw.as_array().filter(|listed| !listed.is_empty());
    match listed.and_then(|listed| listed.iter().map(Value::as_str).collect()) {
        Some(assets) => Ok(assets),
        None => damage("alternateOverlapAssets is a list of asset ids, at least one"),
    }
}

fn collect_stem_asset_ids(raw_stems: &Value, out: &mut BTreeSet<String>) {
    if let Some(arr) = raw_stems.as_array() {
        for item in arr {
            if let Some(a) = item.get("asset").and_then(Value::as_str) {
                out.insert(a.to_owned());
            }
        }
    } else if let Some(map) = raw_stems.as_object() {
        for item in map.values() {
            if let Some(a) = item.get("asset").and_then(Value::as_str) {
                out.insert(a.to_owned());
            }
        }
    }
}

/// Every audio member, checked and decoded, by asset id.
#[allow(clippy::too_many_arguments)]
fn assets(
    manifest: &Value,
    mut members: BTreeMap<&str, Member<'_>>,
    format: u8,
    large: bool,
    multi_stem: bool,
    qoa_stems: bool,
    limits: &Limits,
) -> Checked<BTreeMap<String, DecodedAsset>> {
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
    let listed = object(field(manifest, "song")?, "scenes")?;
    if listed.len() as u64 > limits.scenes {
        return coded(
            Code::SongOverPlayerLimit,
            format!(
                "scenes: the song has {} scenes; this player holds up to {}",
                listed.len(),
                limits.scenes
            ),
        );
    }
    let (scene_length_assets, primary_assets) = classify_assets(manifest, multi_stem)?;
    let (mut decoded_map, mut decoded) = (BTreeMap::new(), 0);
    for (asset, pin) in object(manifest, "assets")? {
        if !pin.is_object() {
            return damage(format!("{asset}: its pin is not an object"));
        }
        let codec = member_rules(asset, pin, format, large, qoa_stems)?;
        let path = text(pin, "path")?;
        let Some(member) = members.remove(path) else {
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
        if member.bytes.len() as u64 > limits.member_bytes {
            return coded(
                Code::SongOverPlayerLimit,
                format!(
                    "memberBytes: {asset} is {} bytes; this player opens members of up to {}",
                    member.bytes.len(),
                    limits.member_bytes
                ),
            );
        }
        decoded += frames as u64;
        if decoded > limits.decoded_frames {
            return coded(
                Code::SongOverPlayerLimit,
                format!(
                    "decodedFrames: the song's audio is over the {} frames this player opens",
                    limits.decoded_frames
                ),
            );
        }
        let allow_mono_stem = multi_stem && !primary_assets.contains(asset.as_str());
        let (samples, channels) = match codec {
            AudioCodec::Wav => (wav(asset, pin, member, frames)?, CHANNELS as u8),
            AudioCodec::Flac => flac(asset, pin, member, frames, large, allow_mono_stem)?,
            AudioCodec::Qoa => qoa_decode(asset, pin, member, frames, large, allow_mono_stem)?,
        };
        decoded_map.insert(
            asset.clone(),
            DecodedAsset {
                clip: Clip::new(Arc::from(samples)),
                codec,
                channels,
            },
        );
    }
    if large && manifest.get("provenance").is_some() {
        provenance_member(manifest, &mut members)?;
    }
    if !members.is_empty() {
        return damage("the archive holds members the manifest does not name");
    }
    Ok(decoded_map)
}

/// The file extension, as in `audio/a.flac` -> `.flac`.
fn extension(path: &str) -> &str {
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    match name.rfind('.') {
        Some(at) if at > 0 && at + 1 < name.len() => &name[at..],
        _ => "",
    }
}

pub(crate) fn member_rules(
    asset: &str,
    pin: &Value,
    format: u8,
    large: bool,
    allow_qoa: bool,
) -> Checked<AudioCodec> {
    let ext = extension(text(pin, "path")?);
    let codec_val = pin.get("codec");
    let parsed_codec = match format {
        2 if codec_val.is_none() && ext == ".wav" => Some(AudioCodec::Wav),
        2 => None,
        _ if codec_val.is_some_and(|c| c == "flac") && ext == ".flac" => Some(AudioCodec::Flac),
        _ if allow_qoa && codec_val.is_some_and(|c| c == "qoa") && ext == ".qoa" => {
            Some(AudioCodec::Qoa)
        }
        _ => None,
    };
    let Some(parsed_codec) = parsed_codec else {
        return coded(
            Code::MemberCodecMismatch,
            format!(
                "{asset}: {} does not store the audio as version {format} does",
                pin["path"]
            ),
        );
    };
    if let Some(record) = pin.get("provenance") {
        let issue = match (format, large) {
            (2, _) => Some("provenance needs version 3".to_owned()),
            (_, true) => Some(format!("a large song keeps provenance in {PROVENANCE}")),
            _ => provenance_issue(record),
        };
        if let Some(issue) = issue {
            return coded(Code::ProvenanceInvalid, format!("{asset}: {issue}"));
        }
    }
    Ok(parsed_codec)
}

fn check_hash(asset: &str, pin: &Value, member: Member<'_>) -> Checked<()> {
    if field(pin, "sha256")?.as_str() != Some(&hex(member.bytes)) {
        return coded(
            Code::MemberHashMismatch,
            format!("{asset}: the member is not the one its pin names"),
        );
    }
    member.check_crc()
}

pub(crate) fn check_wav_header_44(asset: &str, header44: &[u8], frames: i64) -> Checked<()> {
    let payload = (frames as usize).saturating_mul(4);
    let mut expected = Vec::with_capacity(44);
    expected.extend_from_slice(b"RIFF");
    expected.extend_from_slice(&(payload as u32 + 36).to_le_bytes());
    expected.extend_from_slice(b"WAVEfmt ");
    expected.extend_from_slice(&16u32.to_le_bytes());
    expected.extend_from_slice(&1u16.to_le_bytes());
    expected.extend_from_slice(&2u16.to_le_bytes());
    expected.extend_from_slice(&RATE.to_le_bytes());
    expected.extend_from_slice(&(RATE * 4).to_le_bytes());
    expected.extend_from_slice(&4u16.to_le_bytes());
    expected.extend_from_slice(&16u16.to_le_bytes());
    expected.extend_from_slice(b"data");
    expected.extend_from_slice(&(payload as u32).to_le_bytes());
    if header44.len() < 44 || header44[..44] != expected[..] {
        return damage(format!("{asset}: changed or incompatible WAV"));
    }
    Ok(())
}

fn wav(asset: &str, pin: &Value, member: Member<'_>, frames: i64) -> Checked<Vec<i16>> {
    let payload = frames as usize * 4;
    if member.bytes.len() != 44 + payload {
        return damage(format!("{asset}: invalid WAV or frame count"));
    }
    check_hash(asset, pin, member)?;
    check_wav_header_44(asset, &member.bytes[..44], frames)?;
    Ok(member.bytes[44..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|two| i16::from_le_bytes(*two))
        .collect())
}

/// What a decoder's refusal means in a song.
pub(crate) fn flac_fault(asset: &str, error: &FlacError) -> Fault {
    let code = match error {
        FlacError::BadMagic | FlacError::MissingStreamInfo => Code::FlacMemberInvalid,
        _ => Code::FlacDecodeMismatch,
    };
    Fault::Coded(code, format!("{asset}: {error}"))
}

/// Parses and validates the strict `.sasplay` FLAC metadata header (`STREAMINFO` alone, or `STREAMINFO`
/// followed solely by one valid `SEEKTABLE` metadata block of type `3`).
pub(crate) fn parse_flac_profile_metadata(
    asset: &str,
    data: &[u8],
    expected_frames: u64,
    allow_mono_stem: bool,
) -> Checked<(StreamInfo, Vec<SeekPoint>, usize)> {
    if data.len() < 42 || &data[..4] != b"fLaC" {
        return coded(
            Code::FlacMemberInvalid,
            format!("{asset}: missing or truncated FLAC STREAMINFO header"),
        );
    }
    let b0_head = data[4];
    let b0_last = (b0_head & 0x80) != 0;
    let b0_type = b0_head & 0x7F;
    let b0_len = ((data[5] as usize) << 16) | ((data[6] as usize) << 8) | (data[7] as usize);
    if b0_type != 0 || b0_len != 34 {
        return coded(
            Code::FlacMemberInvalid,
            format!("{asset}: first FLAC metadata block must be 34-byte STREAMINFO"),
        );
    }
    let b = &data[8..42];
    let min_block_size = u16::from_be_bytes([b[0], b[1]]);
    let max_block_size = u16::from_be_bytes([b[2], b[3]]);
    let min_frame_size = ((b[4] as u32) << 16) | ((b[5] as u32) << 8) | (b[6] as u32);
    let max_frame_size = ((b[7] as u32) << 16) | ((b[8] as u32) << 8) | (b[9] as u32);
    let packed = u64::from_be_bytes([b[10], b[11], b[12], b[13], b[14], b[15], b[16], b[17]]);
    let sample_rate = (packed >> 44) as u32;
    let channels = (((packed >> 41) & 0x7) as u8) + 1;
    let bits_per_sample = (((packed >> 36) & 0x1F) as u8) + 1;
    let total_samples = packed & ((1u64 << 36) - 1);
    let mut md5 = [0u8; 16];
    md5.copy_from_slice(&b[18..34]);

    let channels_ok = if allow_mono_stem {
        channels == 1 || channels == 2
    } else {
        channels == 2
    };
    if !channels_ok
        || bits_per_sample != 16
        || sample_rate != RATE
        || total_samples != expected_frames
    {
        return coded(
            Code::FlacMemberInvalid,
            format!(
                "{asset}: {total_samples} frames of {sample_rate} Hz ({channels}ch, {bits_per_sample}-bit); \
                 expected {expected_frames} frames of {RATE} Hz 16-bit",
            ),
        );
    }

    let info = StreamInfo {
        min_block_size,
        max_block_size,
        min_frame_size,
        max_frame_size,
        sample_rate,
        channels,
        bits_per_sample,
        total_samples,
        md5,
    };

    if b0_last {
        return Ok((info, Vec::new(), 42));
    }

    if data.len() < 46 {
        return coded(
            Code::FlacMemberInvalid,
            format!("{asset}: truncated FLAC metadata block header after STREAMINFO"),
        );
    }
    let b1_head = data[42];
    let b1_last = (b1_head & 0x80) != 0;
    let b1_type = b1_head & 0x7F;
    let b1_len = ((data[43] as usize) << 16) | ((data[44] as usize) << 8) | (data[45] as usize);
    if !b1_last || b1_type != 3 {
        return coded(
            Code::FlacMemberInvalid,
            format!(
                "{asset}: FLAC profile allows only STREAMINFO (and optional SEEKTABLE), found block type {b1_type}"
            ),
        );
    }
    let Some(audio_offset) = 46usize.checked_add(b1_len).filter(|&end| end <= data.len()) else {
        return coded(
            Code::FlacMemberInvalid,
            format!("{asset}: truncated FLAC SEEKTABLE block"),
        );
    };
    let points = scriptorium_flac::parse_seek_table_block(&data[46..audio_offset])
        .map_err(|e| Fault::Coded(Code::FlacMemberInvalid, format!("{asset}: {e}")))?;
    if points.iter().any(|p| p.sample_number >= total_samples) {
        return coded(
            Code::FlacMemberInvalid,
            format!("{asset}: SEEKTABLE sample_number exceeds total_samples"),
        );
    }
    Ok((info, points, audio_offset))
}

fn flac(
    asset: &str,
    pin: &Value,
    member: Member<'_>,
    frames: i64,
    large: bool,
    allow_mono_stem: bool,
) -> Checked<(Vec<i16>, u8)> {
    let data = member.bytes;
    let chunks = if large {
        let table = parse_chunk_table_meta(asset, pin, data.len() as u64, FLAC_BLOCK)?;
        verify_chunk_hashes_in_memory(asset, data, &table)?;
        table
            .into_iter()
            .map(|(_, first, count)| (first, count))
            .collect()
    } else {
        Vec::new()
    };
    check_hash(asset, pin, member)?;
    let (info, seek_points, expected_audio_offset) =
        parse_flac_profile_metadata(asset, data, frames as u64, allow_mono_stem)?;
    let most = if large {
        LARGE_SCENE_FRAMES
    } else {
        SCENE_FRAMES
    };
    if info.channels == 2 {
        let decoded =
            decode_stereo_16(data, most as u64).map_err(|error| flac_fault(asset, &error))?;
        let starts: BTreeMap<usize, u64> = decoded.frame_starts.iter().copied().collect();
        let mut at = 0;
        for (index, (first, count)) in chunks.iter().enumerate() {
            let from = if index == 0 { decoded.audio_offset } else { at };
            if starts.get(&from) != Some(first) {
                return coded(
                    Code::ChunkTableInvalid,
                    format!(
                        "{asset} chunk {index} does not start on the frame holding sample {first}"
                    ),
                );
            }
            at += count;
        }
        for sp in &seek_points {
            let abs = expected_audio_offset.saturating_add(sp.byte_offset as usize);
            if starts.get(&abs) != Some(&sp.sample_number) {
                return coded(
                    Code::FlacMemberInvalid,
                    format!(
                        "{asset}: SEEKTABLE point {} does not land on its frame",
                        sp.sample_number
                    ),
                );
            }
        }
        if decoded.audio_offset != expected_audio_offset
            || decoded.info.total_samples != frames as u64
            || decoded.info.sample_rate != RATE
        {
            return coded(
                Code::FlacMemberInvalid,
                format!(
                    "{asset}: {} frames of {} Hz with metadata up to byte {}; expected {frames} frames of {RATE} Hz",
                    decoded.info.total_samples, decoded.info.sample_rate, decoded.audio_offset
                ),
            );
        }
        decoded
            .verify()
            .map_err(|error| flac_fault(asset, &error))?;
        Ok((decoded.samples, 2))
    } else {
        // Mono stem FLAC: decode via scriptorium_flac::Reader and duplicate into stereo Clip.
        let mut reader = scriptorium_flac::Reader::new(data).map_err(|e| flac_fault(asset, &e))?;
        let mut out = Vec::with_capacity((frames as usize) * CHANNELS);
        let mut starts = BTreeMap::new();
        let mut cur_byte = expected_audio_offset;
        let mut cur_sample = 0u64;
        while cur_byte < data.len() {
            starts.insert(cur_byte, cur_sample);
            let df = scriptorium_flac::decode_frame_at(data, &info, cur_byte)
                .map_err(|e| flac_fault(asset, &e))?;
            cur_byte += df.byte_len;
            cur_sample += u64::from(df.frame_samples);
            if cur_sample > most as u64 {
                return coded(
                    Code::FlacDecodeMismatch,
                    format!("{asset}: length mismatch"),
                );
            }
        }
        while let Some(chans) = reader.next_frame().map_err(|e| flac_fault(asset, &e))? {
            for &s in &chans[0] {
                let v = s as i16;
                out.push(v);
                out.push(v);
            }
        }
        if out.len() != (frames as usize) * CHANNELS {
            return coded(
                Code::FlacDecodeMismatch,
                format!("{asset}: length mismatch"),
            );
        }
        let mut at = 0;
        for (index, (first, count)) in chunks.iter().enumerate() {
            let from = if index == 0 {
                expected_audio_offset
            } else {
                at
            };
            if starts.get(&from) != Some(first) {
                return coded(
                    Code::ChunkTableInvalid,
                    format!(
                        "{asset} chunk {index} does not start on the frame holding sample {first}"
                    ),
                );
            }
            at += count;
        }
        Ok((out, 1))
    }
}

/// Exact encoded byte size of a valid QOA stream with `channels` channels and `total_samples` frames.
pub(crate) fn expected_qoa_bytes(channels: u8, total_samples: u32) -> u64 {
    let ch = u64::from(channels);
    let full_frames = u64::from(total_samples) / (QOA_FRAME_LEN as u64);
    let rem_samples = u64::from(total_samples) % (QOA_FRAME_LEN as u64);
    let full_frame_bytes = 8 + ch * (16 + 256 * 8);
    let partial_bytes = if rem_samples == 0 {
        0
    } else {
        let slices = rem_samples.div_ceil(20);
        8 + ch * (16 + slices * 8)
    };
    8 + full_frames * full_frame_bytes + partial_bytes
}

/// Validates the 16-byte QOA header against `.sasplay` profile invariants.
pub(crate) fn parse_qoa_profile_header(
    asset: &str,
    head16: &[u8],
    total_byte_size: u64,
    expected_frames: u64,
    allow_mono_stem: bool,
) -> Checked<qoa::QoaHeader> {
    let header = qoa::parse_header(head16)
        .map_err(|e| Fault::Coded(Code::QoaMemberInvalid, format!("{asset}: {e}")))?;
    let channels_ok = if allow_mono_stem {
        header.channels == 1 || header.channels == 2
    } else {
        header.channels == 2
    };
    if !channels_ok
        || header.sample_rate != RATE
        || u64::from(header.total_samples) != expected_frames
    {
        return coded(
            Code::QoaMemberInvalid,
            format!(
                "{asset}: QOA header declares {} frames at {} Hz ({}ch); expected {expected_frames} frames at {RATE} Hz",
                header.total_samples, header.sample_rate, header.channels
            ),
        );
    }
    if total_byte_size != expected_qoa_bytes(header.channels, header.total_samples) {
        return coded(
            Code::QoaDecodeMismatch,
            format!("{asset}: QOA byte length {total_byte_size} does not match frame geometry"),
        );
    }
    Ok(header)
}

fn qoa_decode(
    asset: &str,
    pin: &Value,
    member: Member<'_>,
    frames: i64,
    large: bool,
    allow_mono_stem: bool,
) -> Checked<(Vec<i16>, u8)> {
    let data = member.bytes;
    let chunks = if large {
        let table = parse_chunk_table_meta(asset, pin, data.len() as u64, QOA_BLOCK)?;
        verify_chunk_hashes_in_memory(asset, data, &table)?;
        table
    } else {
        Vec::new()
    };
    check_hash(asset, pin, member)?;
    let header = parse_qoa_profile_header(
        asset,
        data,
        data.len() as u64,
        frames as u64,
        allow_mono_stem,
    )?;
    if large {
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
    let decoded = qoa::decode_qoa(data)
        .map_err(|e| Fault::Coded(Code::QoaDecodeMismatch, format!("{asset}: {e}")))?;
    if decoded.frames != frames as usize {
        return coded(
            Code::QoaDecodeMismatch,
            format!(
                "{asset}: decoded {} QOA frames, expected {frames}",
                decoded.frames
            ),
        );
    }
    let mut out = Vec::with_capacity((frames as usize) * CHANNELS);
    if header.channels == 2 {
        for (&l, &r) in decoded.channels[0].iter().zip(&decoded.channels[1]) {
            let li = (l * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16;
            let ri = (r * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16;
            out.push(li);
            out.push(ri);
        }
    } else {
        for &m in &decoded.channels[0] {
            let mi = (m * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16;
            out.push(mi);
            out.push(mi);
        }
    }
    Ok((out, header.channels))
}

/// Validates a large song's chunk table layout `(sha256, first_sample, byte_len)` without hashing data yet.
pub(crate) fn parse_chunk_table_meta(
    asset: &str,
    pin: &Value,
    data_len: u64,
    block_frames: i64,
) -> Checked<Vec<(String, u64, usize)>> {
    let bad = |why: &str| coded(Code::ChunkTableInvalid, format!("{asset}: {why}"));
    let Some(rows) = pin["chunks"].as_array().filter(|rows| !rows.is_empty()) else {
        return bad("every audio member of a large song lists its chunks");
    };
    let frames = whole(pin, "frames")?;
    let chunk_span = MAX_BLOCKS_PER_CHUNK * block_frames;
    let (mut table, mut total, mut previous) = (Vec::with_capacity(rows.len()), 0i64, None);
    for row in rows {
        let (hash, first, count) = match row.as_array().map(Vec::as_slice) {
            Some([hash, first, count]) => (hash.as_str(), first.as_i64(), count.as_i64()),
            _ => (None, None, None),
        };
        let (Some(hash), Some(first), Some(count)) =
            (hash.filter(|hash| is_hash(hash)), first, count)
        else {
            return bad("a chunk is [sha256, firstSample, bytes]");
        };
        if !(1..=CHUNK_BYTES).contains(&count) {
            return bad("a chunk holds 1 to 1048576 bytes");
        }
        let rises = previous.map_or(first == 0, |before| first > before);
        if !rises || first % block_frames != 0 || first >= frames {
            return bad("chunks start at sample 0 and rise by whole blocks within the member");
        }
        if previous.is_some_and(|before| first - before > chunk_span) {
            return bad("a chunk holds at most 128 blocks");
        }
        previous = Some(first);
        total = total.saturating_add(count);
        table.push((hash.to_owned(), first as u64, count as usize));
    }
    if frames - previous.unwrap_or(0) > chunk_span {
        return bad("a chunk holds at most 128 blocks");
    }
    if total < 0 || total as u64 != data_len {
        return bad("the chunks do not add up to the member");
    }
    Ok(table)
}

fn verify_chunk_hashes_in_memory(
    asset: &str,
    data: &[u8],
    table: &[(String, u64, usize)],
) -> Checked<()> {
    let mut at = 0;
    for (index, (hash, _, count)) in table.iter().enumerate() {
        if hex(&data[at..at + count]) != *hash {
            return coded(
                Code::ChunkHashMismatch,
                format!("{asset} chunk {index} does not match its sha256"),
            );
        }
        at += count;
    }
    Ok(())
}

/// Parses and validates all optional `"multi-stem-v1"` stem layers across scenes and join treatments.
pub(crate) fn parse_all_stem_descriptors(
    manifest: &Value,
    asset_meta: &BTreeMap<String, (u64, AudioCodec, u8)>,
) -> Checked<(BTreeMap<String, Vec<ParsedStemSpec>>, ParsedJoinStemMap)> {
    let multi_stem = declares_extension(manifest, MULTI_STEM_V1);
    let scenes = object(field(manifest, "song")?, "scenes")?;
    let treatments = list(field(manifest, "edits")?, "treatments")?;

    let mut scene_stems = BTreeMap::new();
    for (scene_id, scene) in scenes {
        let Some(raw) = scene.get("stems").filter(|v| !v.is_null()) else {
            continue;
        };
        if !multi_stem {
            return coded(
                Code::MissingRequiredFeature,
                format!("scene '{scene_id}' defines stems without declaring {MULTI_STEM_V1}"),
            );
        }
        let primary_asset = text(scene, "asset")?;
        let Some(&(parent_frames, _, _)) = asset_meta.get(primary_asset) else {
            return damage(format!("{primary_asset} is not one of the song's assets"));
        };
        let parsed = parse_stem_group(
            &format!("scene '{scene_id}'"),
            raw,
            parent_frames,
            asset_meta,
        )?;
        scene_stems.insert(scene_id.clone(), parsed);
    }

    let mut join_stems = BTreeMap::new();
    for row in treatments {
        let Some(raw) = row.get("stems").filter(|v| !v.is_null()) else {
            continue;
        };
        let from = endpoint(field(row, "from")?)?;
        let to = endpoint(field(row, "to")?)?;
        let label = format!(
            "join {}-to-{}",
            from.unwrap_or("silence"),
            to.unwrap_or("silence")
        );
        if !multi_stem {
            return coded(
                Code::MissingRequiredFeature,
                format!("{label} defines stems without declaring {MULTI_STEM_V1}"),
            );
        }
        let primary_asset = text(row, "overlapAsset")?;
        let Some(&(parent_frames, _, _)) = asset_meta.get(primary_asset) else {
            return damage(format!("{primary_asset} is not one of the song's assets"));
        };
        let parsed = parse_stem_group(&label, raw, parent_frames, asset_meta)?;
        join_stems.insert((from.map(str::to_owned), to.map(str::to_owned)), parsed);
    }

    Ok((scene_stems, join_stems))
}

fn parse_stem_group(
    owner: &str,
    raw: &Value,
    parent_frames: u64,
    asset_meta: &BTreeMap<String, (u64, AudioCodec, u8)>,
) -> Checked<Vec<ParsedStemSpec>> {
    let bad = |why: String| coded(Code::MultiStemInvalid, format!("{owner}: {why}"));
    let mut entries: Vec<(Option<&str>, &Value)> = Vec::new();
    if let Some(arr) = raw.as_array() {
        if arr.is_empty() {
            return bad("stems list must not be empty".into());
        }
        for item in arr {
            entries.push((None, item));
        }
    } else if let Some(map) = raw.as_object() {
        if map.is_empty() {
            return bad("stems map must not be empty".into());
        }
        for (k, item) in map {
            entries.push((Some(k.as_str()), item));
        }
    } else {
        return bad("stems must be an array or object".into());
    }

    let mut out = Vec::with_capacity(entries.len());
    let mut seen_ids = BTreeSet::new();
    for (key_id, item) in entries {
        let Some(obj) = item.as_object() else {
            return bad("each stem descriptor must be an object".into());
        };
        let id = match (key_id, obj.get("id")) {
            (Some(k), None) => k,
            (Some(k), Some(v)) => match v.as_str() {
                Some(s) if s == k => k,
                _ => return bad(format!("stem key '{k}' disagrees with its 'id' field")),
            },
            (None, Some(v)) => match v.as_str() {
                Some(s) => s,
                None => return bad("stem 'id' must be text".into()),
            },
            (None, None) => return bad("stem descriptor is missing 'id'".into()),
        };
        if id.is_empty() {
            return bad("stem 'id' must not be empty".into());
        }
        if !seen_ids.insert(id) {
            return bad(format!("duplicate stem id '{id}'"));
        }
        let role = match obj.get("role") {
            None => id,
            Some(v) => match v.as_str() {
                Some(s) if !s.is_empty() => s,
                _ => return bad(format!("stem '{id}': 'role' must be non-empty text")),
            },
        };
        let Some(asset_id) = obj
            .get("asset")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return bad(format!("stem '{id}': missing 'asset' reference"));
        };
        let Some(&(stem_frames, _, _)) = asset_meta.get(asset_id) else {
            return bad(format!(
                "stem '{id}': asset '{asset_id}' is not in manifest assets"
            ));
        };
        if stem_frames != parent_frames {
            return bad(format!(
                "stem '{id}': asset '{asset_id}' has {stem_frames} frames, expected {parent_frames}"
            ));
        }
        let opt_str = |key: &str| -> Checked<Option<String>> {
            match obj.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => match v.as_str() {
                    Some(s) if !s.is_empty() => Ok(Some(s.to_owned())),
                    _ => coded(
                        Code::MultiStemInvalid,
                        format!("{owner}: stem '{id}': '{key}' must be non-empty text"),
                    ),
                },
            }
        };
        let bus = opt_str("bus")?;
        let ducking_group = opt_str("duckingGroup")?;
        let gain_db = match obj.get("gainDb") {
            None | Some(Value::Null) => 0.0,
            Some(v) => match v
                .as_f64()
                .filter(|g| g.is_finite() && (-96.0..=24.0).contains(g))
            {
                Some(g) => g,
                None => {
                    return bad(format!(
                        "stem '{id}': 'gainDb' must be a finite number in -96.0..=24.0"
                    ));
                }
            },
        };
        let muted_by_default = match obj.get("mutedByDefault") {
            None | Some(Value::Null) => false,
            Some(v) => match v.as_bool() {
                Some(b) => b,
                None => return bad(format!("stem '{id}': 'mutedByDefault' must be a boolean")),
            },
        };
        out.push(ParsedStemSpec {
            id: id.to_owned(),
            role: role.to_owned(),
            asset_id: asset_id.to_owned(),
            bus,
            ducking_group,
            gain_db,
            muted_by_default,
        });
    }
    Ok(out)
}

/// Bytes a JSON writer that escapes everything outside ASCII stores for this text.
fn stored_bytes(text: &str) -> usize {
    text.chars()
        .map(|c| match c {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            ' '..='~' => 1,
            c => 6 * c.len_utf16(),
        })
        .sum()
}

fn is_real_time(stamp: &str) -> bool {
    let bytes = stamp.as_bytes();
    let shape = b"0000-00-00T00:00:00Z";
    if bytes.len() != shape.len()
        || !bytes.iter().zip(shape).all(|(b, s)| {
            if *s == b'0' {
                b.is_ascii_digit()
            } else {
                b == s
            }
        })
    {
        return false;
    }
    let number = |from: usize, to: usize| stamp[from..to].parse::<u32>().unwrap_or(u32::MAX);
    let (year, month, day) = (number(0, 4), number(5, 7), number(8, 10));
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match month {
        2 => 28 + u32::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return false,
    };
    year >= 1
        && (1..=days).contains(&day)
        && number(11, 13) < 24
        && number(14, 16) < 60
        && number(17, 19) < 60
}

fn provenance_issue(record: &Value) -> Option<String> {
    const FIELDS: [&str; 5] = [
        "model",
        "prompt",
        "generatedAt",
        "sourceOptionSha256",
        "approvedBridgeSha256",
    ];
    let Some(record) = record.as_object() else {
        return Some("provenance is not an object".into());
    };
    if FIELDS.iter().any(|name| !record.contains_key(*name))
        || record
            .keys()
            .any(|name| name != "approveGainDb" && !FIELDS.contains(&name.as_str()))
    {
        return Some("provenance has another set of fields".into());
    }
    if let Some(gain) = record.get("approveGainDb") {
        let good = gain.as_f64().is_some_and(|gain| {
            (-24.0..0.0).contains(&gain) && ((gain * 100.0).round() / 100.0 - gain).abs() < 1e-12
        });
        if !good {
            return Some(
                "approveGainDb is a number of dB from -24 to just under 0, to 2 decimals".into(),
            );
        }
    }
    let [
        Some(model),
        Some(prompt),
        Some(stamp),
        Some(source),
        Some(bridge),
    ] = FIELDS.map(|name| record[name].as_str())
    else {
        return Some("provenance fields are text".into());
    };
    if !(1..=64).contains(&model.chars().count()) || !(1..=4096).contains(&prompt.chars().count()) {
        return Some("the provenance model or prompt is empty or too long".into());
    }
    if !is_real_time(stamp) {
        return Some(format!("generatedAt {stamp} is not a real UTC time"));
    }
    (!is_hash(source) || !is_hash(bridge))
        .then(|| "a provenance hash is not 64 lowercase hex characters".into())
}

pub(crate) fn validate_provenance_bytes(
    manifest: &Value,
    raw_bytes: &[u8],
    expected_crc: u32,
) -> Checked<()> {
    let bad = |why: &str| coded(Code::ProvenanceInvalid, why);
    let reference = &manifest["provenance"];
    let (Some(3), Some(PROVENANCE), Some(hash), Some(size)) = (
        reference.as_object().map(Map::len),
        reference["path"].as_str(),
        reference["sha256"].as_str(),
        reference["bytes"].as_i64(),
    ) else {
        return bad("the manifest's provenance names provenance.json, its sha256 and its bytes");
    };
    if raw_bytes.len() as i64 != size || raw_bytes.len() > MAX_PROVENANCE {
        return bad("provenance.json is not the size the manifest says");
    }
    if hex(raw_bytes) != hash {
        return bad("provenance.json does not match its sha256");
    }
    if archive::crc32(raw_bytes) != expected_crc {
        return damage("stored ZIP member CRC differs");
    }
    let mut joins = BTreeSet::new();
    for row in list(field(manifest, "edits")?, "treatments")? {
        joins.insert(text(row, "overlapAsset")?);
        joins.extend(alternates(row)?);
    }
    let records = archive::json(raw_bytes, true).unwrap_or(Value::Null);
    let (Some(2), Some(1), Some(rows)) = (
        records.as_object().map(Map::len),
        records["version"].as_i64(),
        records["assets"].as_object(),
    ) else {
        return bad("provenance.json is {\"version\": 1, \"assets\": {...}}");
    };
    for (asset, record) in rows {
        if !joins.contains(asset.as_str()) {
            return bad(&format!("provenance.json {asset}: not a join"));
        }
        if let Some(issue) = provenance_issue(record) {
            return bad(&format!("provenance.json {asset}: {issue}"));
        }
        let stored = |name: &str| stored_bytes(record[name].as_str().unwrap_or(""));
        if stored("prompt") > 4096 || stored("model") > 64 {
            return bad(&format!(
                "provenance.json {asset}: the prompt or model is too long as stored"
            ));
        }
    }
    Ok(())
}

fn provenance_member(manifest: &Value, members: &mut BTreeMap<&str, Member<'_>>) -> Checked<()> {
    let reference = &manifest["provenance"];
    if reference.as_object().map(Map::len) != Some(3)
        || reference["path"].as_str() != Some(PROVENANCE)
        || reference["sha256"].as_str().is_none()
        || reference["bytes"].as_i64().is_none()
    {
        return coded(
            Code::ProvenanceInvalid,
            "the manifest's provenance names provenance.json, its sha256 and its bytes",
        );
    }
    let Some(member) = members.remove(PROVENANCE) else {
        return coded(Code::ProvenanceInvalid, "provenance.json is missing");
    };
    validate_provenance_bytes(manifest, member.bytes, member.crc)
}

/// Every hash a binding names is its asset's own.
pub(crate) fn bindings(manifest: &Value) -> Checked<()> {
    let edits = field(manifest, "edits")?;
    let regions = list(edits, "repeatRegions")?;
    for row in std::iter::once(field(edits, "artistStay")?).chain(regions) {
        if !row.is_object() {
            return damage("a binding is not an object");
        }
        let pin = row["assetId"]
            .as_str()
            .and_then(|asset| manifest["assets"].get(asset));
        if pin.is_none_or(|pin| row.get("assetSha256") != pin.get("sha256")) {
            return coded(
                Code::AssetShaMismatch,
                format!(
                    "a binding names {} with a hash that is not its own",
                    row["assetId"]
                ),
            );
        }
    }
    Ok(())
}

/// The shape of every join: a fade's, an inserted bridge's or a silence edge's.
pub(crate) fn trims_by_lengths(manifest: &Value, lengths: &BTreeMap<String, u64>) -> Checked<()> {
    let scenes = object(field(manifest, "song")?, "scenes")?;
    let generated = lists(manifest, GENERATED_EDGES);
    let length = |asset: &str| match lengths.get(asset) {
        Some(&frames) => Ok(frames as i64),
        None => damage(format!("{asset} is not one of the song's assets")),
    };
    for row in list(field(manifest, "edits")?, "treatments")? {
        let (source, destination) = (endpoint(field(row, "from")?)?, endpoint(field(row, "to")?)?);
        let name = format!(
            "{}-to-{}",
            source.unwrap_or("silence"),
            destination.unwrap_or("silence")
        );
        let first = text(row, "overlapAsset")?;
        let others = alternates(row)?;
        if !others.is_empty() {
            if !lists(manifest, LARGE_ARCHIVE) {
                return damage(format!(
                    "{name}: alternateOverlapAssets needs the {LARGE_ARCHIVE} feature"
                ));
            }
            if source.is_none() || destination.is_none() {
                return damage(format!(
                    "{name}: only a way between two scenes has alternateOverlapAssets"
                ));
            }
            let mut seen = BTreeSet::from([first]);
            if !others.iter().all(|asset| seen.insert(asset)) {
                return damage(format!("{name}: a sound is named twice"));
            }
        }
        let end = match source {
            Some(scene) => match scenes.get(scene) {
                Some(scene) => length(text(scene, "asset")?)?,
                None => return damage(format!("{name}: no such scene")),
            },
            None => 0,
        };
        let pair = |trim: &[Value]| match trim {
            [first, last] => first.as_i64().zip(last.as_i64()),
            _ => None,
        };
        let edges = pair(list(row, "sourceTrim")?).zip(pair(list(row, "destinationTrim")?));
        let Some(((out, _), (_, lead))) = edges.filter(|((out, last), (first, lead))| {
            *last == end && *first == 0 && (0..=end).contains(out) && *lead >= 0
        }) else {
            return coded(
                Code::TrimNotAtSceneEdge,
                format!(
                    "{name}: a trim runs to the end of one scene and from the start of the next"
                ),
            );
        };
        let cut = end - out;
        for asset in std::iter::once(first).chain(others) {
            let join = length(asset)?;
            if cut.max(lead) > join {
                return coded(
                    Code::TrimLongerThanJoin,
                    format!(
                        "{name}: a trim of {} frames is longer than the {join}-frame join",
                        cut.max(lead)
                    ),
                );
            }
            if source.is_none() && lead != join && !generated {
                return coded(
                    Code::SilenceEntranceTrim,
                    format!("{name}: an entrance trims its {join}-frame join, not {lead}"),
                );
            }
            if destination.is_none() && (lead != 0 || (cut != join && !generated)) {
                return coded(
                    Code::SilenceExitTrim,
                    format!("{name}: an exit trims its {join}-frame join, not {cut}"),
                );
            }
            if source.is_some() && destination.is_some() {
                if (cut == join) != (lead == join) {
                    return coded(
                        Code::BridgeTrimsMixed,
                        format!("{name}: only one scene is trimmed by the whole {join}-frame join"),
                    );
                }
                if cut != lead {
                    return coded(
                        Code::BridgeTrimsUnequal,
                        format!(
                            "{name}: the bridge trims {cut} frames from one scene and {lead} from the other"
                        ),
                    );
                }
            }
        }
    }
    Ok(())
}

/// Checks that a version 3 archive stores its members in hands-off play order:
/// `manifest.json` first, then unique route entrances/scenes/joins, then remaining assets sorted by path,
/// and `provenance.json` last when present. Hands-off play needs none of a way's alternates, so they may lie anywhere
/// behind the manifest: right behind the way's first sound, or at the end.
pub(crate) fn play_order(manifest: &Value, actual: &[&str], has_provenance: bool) -> Checked<()> {
    let assets_obj = object(manifest, "assets")?;
    let mut joins: BTreeMap<(Option<&str>, Option<&str>), &str> = BTreeMap::new();
    let mut anywhere = BTreeSet::new();
    for row in list(field(manifest, "edits")?, "treatments")? {
        joins.insert(
            (endpoint(field(row, "from")?)?, endpoint(field(row, "to")?)?),
            text(row, "overlapAsset")?,
        );
        anywhere.extend(alternates(row)?);
    }
    let song = field(manifest, "song")?;
    let scenes = object(song, "scenes")?;
    let arrangement = list(song, "arrangement")?;
    let mut route: Vec<Option<&str>> = Vec::with_capacity(arrangement.len() + 2);
    route.push(None);
    for row in arrangement {
        route.push(Some(text(row, "scene")?));
    }
    route.push(None);

    let asset_path = |id: &str| -> Checked<&str> {
        let entry = assets_obj
            .get(id)
            .ok_or_else(|| Fault::Damage(format!("missing asset {id}")))?;
        text(entry, "path")
    };

    let mut expected: Vec<&str> = Vec::with_capacity(actual.len());
    expected.push("manifest.json");
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for pair in route.windows(2) {
        let (before, after) = (pair[0], pair[1]);
        if let Some(join_asset) = joins.get(&(before, after)) {
            let path = asset_path(join_asset)?;
            if seen.insert(path) {
                expected.push(path);
            }
        }
        if let Some(scene_id) = after {
            let scene_asset = text(
                scenes
                    .get(scene_id)
                    .ok_or_else(|| Fault::Damage(format!("missing scene {scene_id}")))?,
                "asset",
            )?;
            let path = asset_path(scene_asset)?;
            if seen.insert(path) {
                expected.push(path);
            }
        }
    }
    let mut rest: Vec<&str> = Vec::new();
    for entry in assets_obj.values() {
        let path = text(entry, "path")?;
        if seen.insert(path) {
            rest.push(path);
        }
    }
    rest.sort_unstable();
    expected.extend(rest);
    if has_provenance {
        expected.push(PROVENANCE);
    }
    let anywhere: Checked<BTreeSet<&str>> = anywhere.into_iter().map(asset_path).collect();
    let anywhere = anywhere?;
    let placed = |path: &&&str| !anywhere.contains(**path);
    let manifest_first = actual.first() == expected.first();
    if !manifest_first || !(actual.iter().filter(placed)).eq(expected.iter().filter(placed)) {
        return coded(
            Code::ArchiveNotInPlayOrder,
            "the archive's members are not stored in hands-off play order",
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{classify_assets, play_order, trims_by_lengths};
    use crate::{Code, Fault};
    use serde_json::json;

    #[test]
    fn play_order_accepts_route_order_and_rejects_sorted_order() {
        let manifest = json!({
            "assets": {
                "s1": { "path": "audio/s1.flac" },
                "s2": { "path": "audio/s2.flac" },
                "in": { "path": "audio/in.flac" },
                "mid": { "path": "audio/mid.flac" },
                "out": { "path": "audio/out.flac" },
                "alt": { "path": "audio/alt.flac" }
            },
            "song": {
                "scenes": {
                    "a": { "asset": "s1" },
                    "b": { "asset": "s2" }
                },
                "arrangement": [
                    { "instance": "v1", "scene": "a" },
                    { "instance": "v2", "scene": "b" }
                ]
            },
            "edits": {
                "treatments": [
                    { "from": { "kind": "silence" }, "to": { "kind": "scene", "sceneId": "a" }, "overlapAsset": "in" },
                    { "from": { "kind": "scene", "sceneId": "a" }, "to": { "kind": "scene", "sceneId": "b" }, "overlapAsset": "mid" },
                    { "from": { "kind": "scene", "sceneId": "b" }, "to": { "kind": "silence" }, "overlapAsset": "out" }
                ]
            }
        });
        let good = [
            "manifest.json",
            "audio/in.flac",
            "audio/s1.flac",
            "audio/mid.flac",
            "audio/s2.flac",
            "audio/out.flac",
            "audio/alt.flac",
            "provenance.json",
        ];
        assert!(play_order(&manifest, &good, true).is_ok());

        let bad = [
            "manifest.json",
            "audio/alt.flac",
            "audio/in.flac",
            "audio/mid.flac",
            "audio/out.flac",
            "audio/s1.flac",
            "audio/s2.flac",
            "provenance.json",
        ];
        assert!(matches!(
            play_order(&manifest, &bad, true),
            Err(Fault::Coded(Code::ArchiveNotInPlayOrder, _))
        ));
    }

    /// The rest of a song that is not large is refused before this is asked; the rule holds by itself too.
    #[test]
    fn alternates_need_a_large_song_and_are_no_stems() {
        let scene = |id: &str| json!({ "kind": "scene", "sceneId": id });
        let mut manifest = json!({
            "requiredFeatures": ["large-archive-v1"],
            "song": { "scenes": { "a": { "asset": "a" }, "b": { "asset": "b" } } },
            "edits": { "treatments": [{
                "from": scene("a"), "to": scene("b"), "overlapAsset": "mid", "alternateOverlapAssets": ["other"],
                "sourceTrim": [6, 10], "destinationTrim": [0, 4]
            }] }
        });
        let lengths = [("a", 10), ("b", 10), ("mid", 4), ("other", 4)];
        let lengths = lengths.map(|(asset, frames)| (asset.to_owned(), frames));
        let lengths = lengths.into_iter().collect();
        assert!(trims_by_lengths(&manifest, &lengths).is_ok());
        assert!(
            classify_assets(&manifest, true)
                .unwrap()
                .1
                .contains("other")
        );
        manifest["requiredFeatures"] = json!([]);
        assert!(matches!(
            trims_by_lengths(&manifest, &lengths),
            Err(Fault::Damage(_))
        ));
    }
}
