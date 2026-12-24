//! Damaged songs are refused with an error, never with a panic.
//!
//! The song is the smallest there is: one scene of 16 frames, a way in and a way out of 4 frames each. The tests write
//! it themselves, so they can also damage it as somebody would who puts every hash and checksum right afterwards.
//! A hash only tells that a song changed on its way; it says nothing about who made it.

use runepact_reader::{Code, Refusal, Song, open};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const MANIFEST: &str = "manifest.json";

/// Small steps up and down on the left, silence on the right.
fn scene() -> Vec<i32> {
    (0..16).flat_map(|n| [n * 7 % 5 - 2, 0]).collect()
}

/// A FLAC file as a song holds it. The encoder leaves the MD5 out, so it comes from another program.
fn flac(sound: &[i32], md5: u128) -> Vec<u8> {
    let mut bytes = scriptorium_flac::encode_stereo(sound, 48_000, 16, 4096).unwrap();
    bytes[26..42].copy_from_slice(&md5.to_be_bytes());
    bytes
}

fn members() -> [(&'static str, Vec<u8>); 3] {
    let silence = || flac(&[0; 8], SILENCE_MD5);
    [
        ("way-in", silence()),
        ("scene", flac(&scene(), SCENE_MD5)),
        ("way-out", silence()),
    ]
}

const SCENE_MD5: u128 = 0x680e_9932_8026_a887_47cf_3678_8a6f_4c20;
const SILENCE_MD5: u128 = 0x4ae7_1336_e44b_f9bf_79d2_752e_2348_18a5;

fn sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The manifest for these members, with the hashes they have.
fn manifest(members: &[(&str, Vec<u8>)]) -> Value {
    let pin = |at: usize, frames: u32| {
        let (name, bytes) = &members[at];
        let hash = sha256(bytes);
        json!({
            "path": format!("audio/{name}.flac"), "codec": "flac", "frames": frames, "sha256": hash,
            "chunks": [[hash, 0, bytes.len()]],
        })
    };
    let (silence, scene) = (
        json!({"kind": "silence"}),
        json!({"kind": "scene", "sceneId": "a"}),
    );
    json!({
        "proposalVersion": 3,
        "requiredFeatures": [
            "artist-stay-v1", "edited-transitions-v1", "one-sided-fades-v1", "flac-members-v1", "large-archive-v1",
        ],
        "sampleRateHz": 48_000,
        "assets": {"way-in": pin(0, 4), "scene": pin(1, 16), "way-out": pin(2, 4)},
        "song": {
            "id": "small",
            "scenes": {"a": {"asset": "scene", "displayName": "A", "bpm": 120}},
            "arrangement": [{"instance": "first", "scene": "a"}],
        },
        "edits": {
            "version": 1,
            "finalSilenceFrames": 10,
            "artistStay": {
                "occurrenceId": "first", "assetId": "scene", "assetSha256": sha256(&members[1].1), "localFrames": [6, 8],
            },
            "repeatRegions": [],
            "treatments": [
                {
                    "kind": "fade", "from": silence, "to": scene, "overlapAsset": "way-in",
                    "sourceTrim": [0, 0], "destinationTrim": [0, 4],
                },
                {
                    "kind": "fade", "from": scene, "to": silence, "overlapAsset": "way-out",
                    "sourceTrim": [12, 16], "destinationTrim": [0, 0],
                },
            ],
        },
    })
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

/// The end record of an archive.
fn end(members: u16, directory: u32, start: u32) -> Vec<u8> {
    let mut out = b"PK\x05\x06\0\0\0\0".to_vec();
    out.extend([members.to_le_bytes(), members.to_le_bytes()].concat());
    out.extend([directory.to_le_bytes(), start.to_le_bytes()].concat());
    out.extend([0, 0]);
    out
}

/// The archive, with every checksum and offset right. `claims` may say another size for a member than it has.
fn pack(files: &[(&str, &[u8])], claims: impl Fn(&str, u32) -> u32) -> Vec<u8> {
    let (mut out, mut directory) = (Vec::new(), Vec::new());
    for (name, bytes) in files {
        let size = claims(name, bytes.len() as u32).to_le_bytes();
        // What the local header and the directory both say: versions, flags, method, time, checksum, sizes, lengths.
        let mut same = vec![20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0];
        same.extend([crc32(bytes).to_le_bytes(), size, size].concat());
        same.extend([(name.len() as u16).to_le_bytes(), [0, 0]].concat());
        directory.extend(b"PK\x01\x02\x14\0");
        directory.extend(&same);
        directory.extend([0; 10]);
        directory.extend((out.len() as u32).to_le_bytes());
        directory.extend(name.as_bytes());
        out.extend(b"PK\x03\x04");
        out.extend(&same);
        out.extend(name.as_bytes());
        out.extend(*bytes);
    }
    let end = end(files.len() as u16, directory.len() as u32, out.len() as u32);
    [out, directory, end].concat()
}

fn song(manifest: &Value, members: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let manifest = manifest.to_string();
    let paths = members
        .iter()
        .map(|(name, _)| format!("audio/{name}.flac"))
        .collect::<Vec<_>>();
    let mut files = vec![(MANIFEST, manifest.as_bytes())];
    files.extend(
        paths
            .iter()
            .zip(members)
            .map(|(path, (_, bytes))| (path.as_str(), bytes.as_slice())),
    );
    pack(&files, |_, size| size)
}

fn good() -> Vec<u8> {
    let members = members();
    song(&manifest(&members), &members)
}

/// Goes through the whole arrangement as a player does. Every span has to lie inside its audio.
fn walk(song: &Song) -> usize {
    let (mut frames, mut before) = (0, None);
    for (at, &scene) in song.order.iter().enumerate() {
        let step = song
            .step(before, scene, song.order.get(at + 1).copied())
            .unwrap();
        for span in [step.join, step.scene] {
            frames += span.clip.samples()[span.frames.start * 2..span.frames.end * 2].len() / 2;
        }
        before = Some(scene);
    }
    frames
}

/// Opens what may be damaged, and plays it if it is a song after all.
fn try_open(bytes: &[u8]) -> Result<Song, Refusal> {
    let song = open(bytes)?;
    walk(&song);
    Ok(song)
}

#[test]
fn the_small_song_opens() {
    let song = try_open(&good()).unwrap();
    assert_eq!(walk(&song), 4 + 8);
    assert_eq!(song.scenes[0].clip.samples()[..4], [-2, 0, 0, 0]);
    assert_eq!(song.stay.unwrap().frames, 6..8);
}

/// Damage on the way: one byte, in every place.
#[test]
fn no_changed_byte_of_the_file_makes_the_reader_panic() {
    let good = good();
    let whole = open(&good).unwrap();
    let audio = good.windows(4).position(|four| four == b"fLaC").unwrap();
    let mut damaged = good.clone();
    for at in 0..good.len() {
        // The manifest is text: a few values show what a byte there can do. The rest is structure.
        let step = if at < audio { 51 } else { 5 };
        for value in (0..=255u8)
            .step_by(step)
            .chain([good[at] ^ 1, good[at] ^ 0x80])
        {
            damaged[at] = value;
            if let Ok(song) = try_open(&damaged) {
                // Not every byte is judged, a member's time for one. The audio always is.
                assert_eq!(song.scenes[0].clip, whole.scenes[0].clip, "byte {at}");
            }
        }
        damaged[at] = good[at];
    }
}

#[test]
fn a_song_cut_short_is_refused_at_every_length() {
    let good = good();
    for length in 0..good.len() {
        assert!(try_open(&good[..length]).is_err(), "{length} bytes");
    }
}

/// Every byte of the scene's audio with every value it can have, and the hashes of what came out.
#[test]
fn no_changed_byte_of_the_audio_makes_the_reader_panic() {
    let mut members = members();
    let good = members[1].1.clone();
    for (at, own) in good.iter().enumerate() {
        for value in 0..=255 {
            members[1].1[at] = value;
            let read = try_open(&song(&manifest(&members), &members));
            // The smallest and largest block and frame of STREAMINFO are hints that no reader needs.
            assert!(
                value == *own || (8..18).contains(&at) || read.is_err(),
                "byte {at}"
            );
        }
        members[1].1[at] = *own;
    }
}

/// The same with more bytes behind the sound, so that a damaged frame can go on reading.
#[test]
fn no_changed_byte_of_audio_with_more_behind_it_makes_the_reader_panic() {
    let mut members = members();
    members[1].1.extend([0; 64]);
    let frame = 42..members[1].1.len() - 64;
    for at in frame {
        let good = members[1].1[at];
        for value in 0..=255 {
            members[1].1[at] = value;
            assert!(
                try_open(&song(&manifest(&members), &members)).is_err(),
                "byte {at}"
            );
        }
        members[1].1[at] = good;
    }
}

/// Calls `change` once for every value in the tree, one at a time, and puts the old value back.
fn each_value(root: &mut Value, change: &mut dyn FnMut(&mut Value, &str)) {
    fn paths(value: &Value, at: String, all: &mut Vec<String>) {
        match value {
            Value::Array(rows) => {
                for (index, row) in rows.iter().enumerate() {
                    paths(row, format!("{at}/{index}"), all);
                }
            }
            Value::Object(fields) => {
                for (name, field) in fields {
                    paths(field, format!("{at}/{name}"), all);
                }
            }
            _ => {}
        }
        all.push(at);
    }
    let mut all = Vec::new();
    paths(root, String::new(), &mut all);
    for path in all {
        let old = root.pointer(&path).unwrap().clone();
        change(root, &path);
        *root.pointer_mut(&path).unwrap() = old;
    }
}

/// Every value of the manifest replaced by the numbers and shapes that break a sum, an index or a reservation.
#[test]
fn no_changed_value_of_the_manifest_makes_the_reader_panic() {
    let members = members();
    let mut manifest = manifest(&members);
    let wrong = [
        json!(0),
        json!(1),
        json!(-1),
        json!(17),
        json!(4096),
        json!(499_999),
        json!(1u64 << 31),
        // With a 32-bit `usize` this would be 6, the Stay's own first frame.
        json!((1u64 << 32) + 6),
        json!(i64::MAX),
        json!(i64::MIN),
        json!(u64::MAX),
        json!(1e300),
        json!(0.5),
        json!(null),
        json!(true),
        json!(""),
        json!("a"),
        json!("silence"),
        json!([]),
        json!([0]),
        json!([u64::MAX, u64::MAX]),
        json!({}),
        json!({"a": {}}),
    ];
    each_value(&mut manifest, &mut |manifest, path| {
        for value in &wrong {
            *manifest.pointer_mut(path).unwrap() = value.clone();
            let _ = try_open(&song(manifest, &members));
        }
    });
}

/// A list in a list in a list: a reader that calls itself for each would run out of stack.
#[test]
fn a_manifest_of_a_hundred_thousand_open_brackets_is_refused() {
    let deep = "[".repeat(100_000);
    let files = [
        (MANIFEST, deep.as_bytes()),
        ("a", b""),
        ("b", b""),
        ("c", b""),
    ];
    let refused = open(&pack(&files, |_, size| size)).unwrap_err();
    assert_eq!(refused.code, Some(Code::ArchiveMalformed));
}

/// Offsets and sizes near 4 GiB: their sums do not fit where a `usize` has 32 bits, as in a browser.
#[test]
fn sizes_that_add_up_past_the_end_of_a_32_bit_number_are_refused() {
    let damage =
        |bytes: &[u8]| assert_eq!(open(bytes).unwrap_err().code, Some(Code::ArchiveMalformed));
    // The end record alone.
    damage(&end(16, 1, u32::MAX));
    let members = members();
    let text = manifest(&members).to_string();
    for size in [u32::MAX, u32::MAX - 100, 1 << 31] {
        let mut files = vec![(MANIFEST, text.as_bytes())];
        files.extend([
            ("audio/way-in.flac", &members[0].1[..]),
            ("audio/scene.flac", &members[1].1),
            ("audio/way-out.flac", &members[2].1),
        ]);
        damage(&pack(&files, |name, own| {
            if name == "audio/way-out.flac" {
                size
            } else {
                own
            }
        }));
        damage(&pack(
            &files,
            |name, own| if name == MANIFEST { size } else { own },
        ));
    }
}
