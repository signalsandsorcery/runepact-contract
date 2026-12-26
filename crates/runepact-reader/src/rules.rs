//! The rules of format versions 2 and 3, in the order every reader judges them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use scriptorium_flac::{FlacError, decode_stereo_16};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::archive::{self, LARGE, Member, PLAIN};
use crate::song::{Clip, RATE, Song};
use crate::{Checked, Code, Fault, Limits, coded, damage};

const LARGE_ARCHIVE: &str = "large-archive-v1";
/// The most scenes of a large song.
const LARGE_SCENES: usize = 15;
const GENERATED_EDGES: &str = "generated-entrances-v1";
const FLAC_MEMBERS: &str = "flac-members-v1";
const V2: [&str; 3] = [
    "artist-stay-v1",
    "edited-transitions-v1",
    "one-sided-fades-v1",
];

/// A scene's longest length, in a plain and in a large song.
const SCENE_FRAMES: i64 = 1_536_000;
const LARGE_SCENE_FRAMES: i64 = 5_760_000;
/// A join's longest length.
const JOIN_FRAMES: i64 = 499_999;
/// The longest hands-off route of a plain song.
const ROUTE_FRAMES: u64 = 5_000_000;

const CHUNK_BYTES: i64 = 1 << 20;
const FLAC_BLOCK: i64 = 4096;
const CHUNK_SPAN: i64 = 128 * FLAC_BLOCK;
const PROVENANCE: &str = "provenance.json";
const MAX_PROVENANCE: usize = 2 * 1024 * 1024;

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

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn is_hash(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn lists(manifest: &Value, feature: &str) -> bool {
    manifest["requiredFeatures"]
        .as_array()
        .is_some_and(|features| features.iter().any(|name| name == feature))
}

pub(crate) fn read(bytes: &[u8], limits: &Limits, version: &mut Option<i64>) -> Checked<Song> {
    let peeked = archive::peek(bytes);
    let large = peeked
        .as_ref()
        .is_some_and(|manifest| lists(manifest, LARGE_ARCHIVE));
    if !large {
        // A song from a later format says so, whatever its archive looks like.
        if let Some(manifest) = peeked.filter(|_| !archive::is_plain(bytes)) {
            format_gate(&manifest, version)?;
        }
    }
    let (manifest, order, members) = archive::read(bytes, if large { &LARGE } else { &PLAIN })?;
    let format = format_gate(&manifest, version)?;
    if !large && lists(&manifest, LARGE_ARCHIVE) {
        return damage("expected a bounded stored ZIP directory");
    }
    let has_provenance = members.contains_key(PROVENANCE);
    let clips = assets(&manifest, members, format, large, limits)?;
    bindings(&manifest)?;
    trims(&manifest, &clips)?;
    if format == 3 {
        play_order(&manifest, &order, has_provenance)?;
    }
    Song::build(&manifest, format, &clips, (!large).then_some(ROUTE_FRAMES))
}

/// The format version and required features, judged before anything else is read.
fn format_gate(manifest: &Value, version: &mut Option<i64>) -> Checked<u8> {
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
        for feature in [FLAC_MEMBERS, V2[0], V2[1], V2[2]] {
            if !lists(manifest, feature) {
                return coded(
                    Code::MissingRequiredFeature,
                    format!("a version 3 song lists {feature}"),
                );
            }
        }
        fixed_values(manifest)?;
        scene_count(manifest)?;
    }
    Ok(format)
}

/// A plain version 3 song has three scenes; a large one has 1 to [`LARGE_SCENES`].
fn scene_count(manifest: &Value) -> Checked<()> {
    let Some(scenes) = manifest["song"]["scenes"].as_object() else {
        return Ok(()); // damage, found where the scenes are read
    };
    let (allowed, says) = if lists(manifest, LARGE_ARCHIVE) {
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

/// Every audio member, checked and decoded, by asset id.
fn assets(
    manifest: &Value,
    mut members: BTreeMap<&str, Member<'_>>,
    format: u8,
    large: bool,
    limits: &Limits,
) -> Checked<BTreeMap<String, Clip>> {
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
    let mut scenes = BTreeSet::new();
    for scene in listed.values() {
        scenes.insert(text(scene, "asset")?);
    }
    let (mut clips, mut decoded) = (BTreeMap::new(), 0);
    for (asset, pin) in object(manifest, "assets")? {
        if !pin.is_object() {
            return damage(format!("{asset}: its pin is not an object"));
        }
        member_rules(asset, pin, format, large)?;
        let path = text(pin, "path")?;
        let Some(member) = members.remove(path) else {
            return damage(format!("{asset}: its member is missing"));
        };
        let frames = whole(pin, "frames")?;
        let most = match (scenes.contains(asset.as_str()), large) {
            (false, _) => JOIN_FRAMES,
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
        let clip = if format == 2 {
            wav(asset, pin, member, frames)?
        } else {
            flac(asset, pin, member, frames, large)?
        };
        clips.insert(asset.clone(), Clip::new(Arc::from(clip)));
    }
    if large && manifest.get("provenance").is_some() {
        provenance_member(manifest, &mut members)?;
    }
    if !members.is_empty() {
        return damage("the archive holds members the manifest does not name");
    }
    Ok(clips)
}

/// The file extension, as in `audio/a.flac` → `.flac`.
fn extension(path: &str) -> &str {
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    match name.rfind('.') {
        Some(at) if at > 0 && at + 1 < name.len() => &name[at..],
        _ => "",
    }
}

fn member_rules(asset: &str, pin: &Value, format: u8, large: bool) -> Checked<()> {
    let extension = extension(text(pin, "path")?);
    let codec = pin.get("codec");
    let right = match format {
        2 => codec.is_none() && extension == ".wav",
        _ => codec.is_some_and(|codec| codec == "flac") && extension == ".flac",
    };
    if !right {
        return coded(
            Code::MemberCodecMismatch,
            format!(
                "{asset}: {} does not store the audio as version {format} does",
                pin["path"]
            ),
        );
    }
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
    Ok(())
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

fn wav(asset: &str, pin: &Value, member: Member<'_>, frames: i64) -> Checked<Vec<i16>> {
    let payload = frames as usize * 4;
    if member.bytes.len() != 44 + payload {
        return damage(format!("{asset}: invalid WAV or frame count"));
    }
    check_hash(asset, pin, member)?;
    let mut header = Vec::with_capacity(44);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&(payload as u32 + 36).to_le_bytes());
    header.extend_from_slice(b"WAVEfmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes());
    header.extend_from_slice(&2u16.to_le_bytes());
    header.extend_from_slice(&RATE.to_le_bytes());
    header.extend_from_slice(&(RATE * 4).to_le_bytes());
    header.extend_from_slice(&4u16.to_le_bytes());
    header.extend_from_slice(&16u16.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&(payload as u32).to_le_bytes());
    if member.bytes[..44] != header[..] {
        return damage(format!("{asset}: changed or incompatible WAV"));
    }
    Ok(member.bytes[44..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|two| i16::from_le_bytes(*two))
        .collect())
}

/// What a decoder's refusal means in a song.
fn flac_fault(asset: &str, error: &FlacError) -> Fault {
    let code = match error {
        FlacError::BadMagic | FlacError::MissingStreamInfo => Code::FlacMemberInvalid,
        _ => Code::FlacDecodeMismatch,
    };
    Fault::Coded(code, format!("{asset}: {error}"))
}

fn flac(
    asset: &str,
    pin: &Value,
    member: Member<'_>,
    frames: i64,
    large: bool,
) -> Checked<Vec<i16>> {
    let data = member.bytes;
    let chunks = if large {
        chunk_table(asset, pin, data)?
    } else {
        Vec::new()
    };
    check_hash(asset, pin, member)?;
    if let Err(error) = scriptorium_flac::parse_stream_info(data) {
        return coded(Code::FlacMemberInvalid, format!("{asset}: {error}"));
    }
    let most = if large {
        LARGE_SCENE_FRAMES
    } else {
        SCENE_FRAMES
    };
    let decoded = decode_stereo_16(data, most as u64).map_err(|error| flac_fault(asset, &error))?;
    let starts: BTreeMap<usize, u64> = decoded.frame_starts.iter().copied().collect();
    let mut at = 0;
    for (index, (first, count)) in chunks.iter().enumerate() {
        let from = if index == 0 { decoded.audio_offset } else { at };
        if starts.get(&from) != Some(first) {
            return coded(
                Code::ChunkTableInvalid,
                format!("{asset} chunk {index} does not start on the frame holding sample {first}"),
            );
        }
        at += count;
    }
    // STREAMINFO alone is 42 bytes: the profile allows no other metadata.
    if decoded.audio_offset != 42
        || decoded.info.total_samples != frames as u64
        || decoded.info.sample_rate != RATE
    {
        return coded(
            Code::FlacMemberInvalid,
            format!(
                "{asset}: {} frames of {} Hz with metadata up to byte {}; the profile is {frames} frames of {RATE} \
                 Hz with STREAMINFO only",
                decoded.info.total_samples, decoded.info.sample_rate, decoded.audio_offset
            ),
        );
    }
    decoded
        .verify()
        .map_err(|error| flac_fault(asset, &error))?;
    Ok(decoded.samples)
}

/// A large song's chunks as (first sample, bytes), each checked against its hash.
fn chunk_table(asset: &str, pin: &Value, data: &[u8]) -> Checked<Vec<(u64, usize)>> {
    let bad = |why: &str| coded(Code::ChunkTableInvalid, format!("{asset}: {why}"));
    let Some(rows) = pin["chunks"].as_array().filter(|rows| !rows.is_empty()) else {
        return bad("every audio member of a large song lists its chunks");
    };
    let frames = whole(pin, "frames")?;
    let (mut table, mut total, mut previous) = (Vec::with_capacity(rows.len()), 0, None);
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
        if !rises || first % FLAC_BLOCK != 0 || first >= frames {
            return bad("chunks start at sample 0 and rise by whole FLAC blocks within the member");
        }
        if previous.is_some_and(|before| first - before > CHUNK_SPAN) {
            return bad("a chunk holds at most 128 FLAC frames");
        }
        previous = Some(first);
        total += count;
        table.push((hash, first as u64, count as usize));
    }
    if frames - previous.unwrap_or(0) > CHUNK_SPAN {
        return bad("a chunk holds at most 128 FLAC frames");
    }
    if total != data.len() as i64 {
        return bad("the chunks do not add up to the member");
    }
    let mut at = 0;
    for (index, (hash, _, count)) in table.iter().enumerate() {
        if hex(&data[at..at + count]) != **hash {
            return coded(
                Code::ChunkHashMismatch,
                format!("{asset} chunk {index} does not match its sha256"),
            );
        }
        at += count;
    }
    Ok(table
        .into_iter()
        .map(|(_, first, count)| (first, count))
        .collect())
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

fn provenance_member(manifest: &Value, members: &mut BTreeMap<&str, Member<'_>>) -> Checked<()> {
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
    let Some(member) = members.remove(PROVENANCE) else {
        return bad("provenance.json is missing");
    };
    if member.bytes.len() as i64 != size || member.bytes.len() > MAX_PROVENANCE {
        return bad("provenance.json is not the size the manifest says");
    }
    if hex(member.bytes) != hash {
        return bad("provenance.json does not match its sha256");
    }
    member.check_crc()?;
    let mut joins = BTreeSet::new();
    for row in list(field(manifest, "edits")?, "treatments")? {
        joins.insert(text(row, "overlapAsset")?);
    }
    let records = archive::json(member.bytes, true).unwrap_or(Value::Null);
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

/// Every hash a binding names is its asset's own.
fn bindings(manifest: &Value) -> Checked<()> {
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
fn trims(manifest: &Value, clips: &BTreeMap<String, Clip>) -> Checked<()> {
    let scenes = object(field(manifest, "song")?, "scenes")?;
    let generated = lists(manifest, GENERATED_EDGES);
    let length = |asset: &str| match clips.get(asset) {
        Some(clip) => Ok(clip.frames() as i64),
        None => damage(format!("{asset} is not one of the song's assets")),
    };
    for row in list(field(manifest, "edits")?, "treatments")? {
        let (source, destination) = (endpoint(field(row, "from")?)?, endpoint(field(row, "to")?)?);
        let name = format!(
            "{}-to-{}",
            source.unwrap_or("silence"),
            destination.unwrap_or("silence")
        );
        let join = length(text(row, "overlapAsset")?)?;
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
    Ok(())
}

/// Checks that a version 3 archive stores its members in hands-off play order:
/// `manifest.json` first, then unique route entrances/scenes/joins, then remaining assets sorted by path,
/// and `provenance.json` last when present.
fn play_order(manifest: &Value, actual: &[&str], has_provenance: bool) -> Checked<()> {
    let assets_obj = object(manifest, "assets")?;
    let mut joins: BTreeMap<(Option<&str>, Option<&str>), &str> = BTreeMap::new();
    for row in list(field(manifest, "edits")?, "treatments")? {
        joins.insert(
            (endpoint(field(row, "from")?)?, endpoint(field(row, "to")?)?),
            text(row, "overlapAsset")?,
        );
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
    if actual != expected.as_slice() {
        return coded(
            Code::ArchiveNotInPlayOrder,
            "the archive's members are not stored in hands-off play order",
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::play_order;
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
}
