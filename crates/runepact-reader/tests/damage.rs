//! Damaged songs are refused with an error, never with a panic.
//!
//! The song is the smallest there is: one scene of 16 frames, a way in and a way out of 4 frames each. The tests write
//! it themselves, so they can also damage it as somebody would who puts every hash and checksum right afterwards.
//! A hash only tells that a song changed on its way; it says nothing about who made it.

use runepact_reader::{Code, Refusal, Song, open, open_streaming, open_streaming_lazy};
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

/// The small song with a second scene behind the first. Three sounds lead there: `a-b`, and the alternates `a-b-2` and
/// `a-b-3` of 6 and 9 frames.
fn several() -> (Value, Vec<(&'static str, Vec<u8>)>) {
    let tone = |frames: usize, value: i32, md5| flac(&vec![value; frames * 2], md5);
    let [way_in, scene, way_out] = members();
    let second = ("scene-b", scene.1.clone());
    let all = vec![
        way_in,
        scene,
        ("a-b", tone(4, 3, 0x658c_c5e9_d4ad_4fc6_0444_1238_591e_18e7)),
        second,
        way_out,
        (
            "a-b-2",
            tone(6, 5, 0x6bd9_78fb_b2cf_c0c5_c8e0_2237_1bb6_b029),
        ),
        (
            "a-b-3",
            tone(9, 7, 0xc76a_0366_5b2a_800b_613b_4a9d_01d3_e1b3),
        ),
    ];
    let mut song = manifest(&members());
    for ((name, bytes), frames) in all.iter().zip([4, 16, 4, 16, 4, 6, 9]) {
        let hash = sha256(bytes);
        song["assets"][*name] = json!({
            "path": format!("audio/{name}.flac"), "codec": "flac", "frames": frames, "sha256": hash,
            "chunks": [[hash, 0, bytes.len()]],
        });
    }
    song["song"]["scenes"]["b"] = json!({"asset": "scene-b", "displayName": "B", "bpm": 120});
    let order = song["song"]["arrangement"].as_array_mut().unwrap();
    order.push(json!({"instance": "second", "scene": "b"}));
    let ways = song["edits"]["treatments"].as_array_mut().unwrap();
    ways[1]["from"]["sceneId"] = json!("b");
    ways.push(json!({
        "kind": "fade", "from": {"kind": "scene", "sceneId": "a"}, "to": {"kind": "scene", "sceneId": "b"},
        "overlapAsset": "a-b", "alternateOverlapAssets": ["a-b-3", "a-b-2"],
        "sourceTrim": [13, 16], "destinationTrim": [0, 3],
    }));
    (song, all)
}

#[test]
fn a_way_has_its_first_join_and_its_alternates_in_the_song_s_order() {
    let (manifest, members) = several();
    let bytes = song(&manifest, &members);
    let whole = try_open(&bytes).unwrap();
    let way = (Some(0), Some(1));
    let first = whole.join(way.0, way.1).unwrap();
    assert_eq!(first.clip.samples(), [3; 8]);
    let sounds: Vec<_> = whole.alternates(way.0, way.1).iter().collect();
    assert_eq!(sounds.len(), 2);
    assert_eq!(sounds[0].clip.samples(), [7; 18]);
    assert_eq!(sounds[1].clip.samples(), [5; 12]);
    for join in &sounds {
        assert_eq!((join.leave_at, join.enter_at), (13, 3));
    }
    for (from, to) in [(None, Some(0)), (Some(1), None), (Some(1), Some(0))] {
        assert!(whole.alternates(from, to).is_empty());
    }

    for streamed in [
        open_streaming(&bytes[..], 1 << 20),
        open_streaming_lazy(&bytes[..], 1 << 20),
    ] {
        let mut streamed = streamed.unwrap();
        assert_eq!(streamed.join(way.0, way.1).unwrap().frames, 4);
        let others = streamed.alternates(way.0, way.1).to_vec();
        assert_eq!(others.len(), 2);
        for (number, (other, join)) in others.iter().zip(&sounds).enumerate() {
            assert_eq!((other.leave_at, other.enter_at), (13, 3));
            assert_eq!(other.frames as usize, join.clip.frames());
            let mut out = vec![0.0; join.clip.samples().len() + 2];
            let got = streamed.read_alternate_frames(way.0, way.1, number, 0, &mut out);
            assert_eq!(got.unwrap(), join.clip.frames());
            let wanted = f32::from(join.clip.samples()[0]) / 32_768.0;
            assert!(
                out[..join.clip.samples().len()]
                    .iter()
                    .all(|s| *s == wanted)
            );
        }
        assert!(
            streamed
                .read_alternate_frames(way.0, way.1, 2, 0, &mut [0.0; 2])
                .is_err()
        );
        assert!(streamed.alternates(Some(1), None).is_empty());
    }
}

/// An exporter may put them in front of the scene they lead to, where a player that streams wants them, or at the end.
#[test]
fn alternates_may_lie_anywhere_behind_the_manifest_and_nothing_else_may() {
    let (manifest, members) = several();
    let place = |name: &str| {
        members
            .iter()
            .position(|(other, _)| *other == name)
            .unwrap()
    };
    let opens = |order: [&str; 7]| {
        let members: Vec<_> = order.map(|name| members[place(name)].clone()).to_vec();
        let bytes = song(&manifest, &members);
        let lazy = open_streaming_lazy(&bytes[..], 0).map(|_| ());
        let code = open(&bytes).map(|_| ()).map_err(|refusal| refusal.code);
        assert_eq!(lazy.map_err(|refusal| refusal.code), code);
        code
    };
    let wrong = Err(Some(Code::ArchiveNotInPlayOrder));
    assert_eq!(
        opens([
            "way-in", "scene", "a-b", "a-b-2", "a-b-3", "scene-b", "way-out"
        ]),
        Ok(())
    );
    assert_eq!(
        opens([
            "way-in", "scene", "a-b", "scene-b", "way-out", "a-b-3", "a-b-2"
        ]),
        Ok(())
    );
    assert_eq!(
        opens([
            "way-in", "scene", "a-b-2", "scene-b", "a-b", "way-out", "a-b-3"
        ]),
        wrong
    );
    assert_eq!(
        opens([
            "scene", "way-in", "a-b", "a-b-2", "a-b-3", "scene-b", "way-out"
        ]),
        wrong
    );

    let files: Vec<_> = (members.iter())
        .map(|(name, bytes)| (format!("audio/{name}.flac"), bytes))
        .collect();
    let text = manifest.to_string();
    let mut files: Vec<(&str, &[u8])> = (files.iter())
        .map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
        .collect();
    files.insert(0, files[place("a-b-2")]);
    files.remove(1 + place("a-b-2"));
    files.insert(1, (MANIFEST, text.as_bytes()));
    let code = open(&pack(&files, |_, size| size)).unwrap_err().code;
    assert_eq!(code, Some(Code::ArchiveNotInPlayOrder));
}

/// Changes the song with alternates, and gives the code that every way to open it refuses with.
fn refused(change: impl Fn(&mut Value)) -> Option<Code> {
    let (mut manifest, members) = several();
    change(&mut manifest);
    let bytes = song(&manifest, &members);
    let code = open(&bytes).unwrap_err().code;
    for streamed in [
        open_streaming(&bytes[..], 1 << 20),
        open_streaming_lazy(&bytes[..], 1 << 20),
    ] {
        assert_eq!(streamed.unwrap_err().code, code);
    }
    code
}

#[test]
fn a_list_of_alternates_that_breaks_a_rule_is_refused() {
    let lists = [
        json!([]),
        json!(null),
        json!("a-b-2"),
        json!([7]),
        json!(["a-b-2", "a-b-4"]),
        json!(["a-b-2", "a-b-2"]),
        json!(["a-b-2", "a-b"]),
    ];
    for list in lists {
        let code = refused(|song| {
            song["edits"]["treatments"][2]["alternateOverlapAssets"] = list.clone();
        });
        assert_eq!(code, Some(Code::ArchiveMalformed), "{list}");
    }
    for silent in [0, 1] {
        let code = refused(|song| {
            song["edits"]["treatments"][silent]["alternateOverlapAssets"] = json!(["a-b-2"]);
        });
        assert_eq!(code, Some(Code::ArchiveMalformed));
    }
}

/// An alternate may have a record of how it was made, as any join. A scene may not.
#[test]
fn an_alternate_may_have_a_provenance_record() {
    let (manifest, members) = several();
    let with_record = |asset: &str| {
        let hash = "0".repeat(64);
        let record = json!({
            "model": "m", "prompt": "p", "generatedAt": "2026-01-01T00:00:00Z", "sourceOptionSha256": hash,
            "approvedBridgeSha256": hash,
        });
        let records = json!({"version": 1, "assets": {asset: record}}).to_string();
        let mut manifest = manifest.clone();
        manifest["provenance"] = json!({
            "path": "provenance.json", "sha256": sha256(records.as_bytes()), "bytes": records.len(),
        });
        let text = manifest.to_string();
        let paths: Vec<_> = members
            .iter()
            .map(|(name, _)| format!("audio/{name}.flac"))
            .collect();
        let mut files = vec![(MANIFEST, text.as_bytes())];
        files.extend(
            paths
                .iter()
                .zip(&members)
                .map(|(path, (_, bytes))| (path.as_str(), &bytes[..])),
        );
        files.push(("provenance.json", records.as_bytes()));
        open(&pack(&files, |_, size| size))
            .map(|_| ())
            .map_err(|refusal| refusal.message)
    };
    assert_eq!(with_record("a-b"), Ok(()));
    assert_eq!(with_record("a-b-2"), Ok(()));
    assert!(with_record("scene").unwrap_err().contains("not a join"));
}

/// The trims of a way hold for each of its sounds: the last one here is shorter than they are.
#[test]
fn an_alternate_that_does_not_fit_the_trims_is_refused_with_the_trims_code() {
    let found = refused(|song| {
        let way = &mut song["edits"]["treatments"][2];
        way["overlapAsset"] = json!("a-b-3");
        way["alternateOverlapAssets"] = json!(["a-b-2", "a-b"]);
        way["sourceTrim"] = json!([11, 16]);
        way["destinationTrim"] = json!([0, 5]);
    });
    assert_eq!(found, Some(Code::TrimLongerThanJoin));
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
