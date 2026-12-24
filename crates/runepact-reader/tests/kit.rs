//! The shared conformance kit: every song it plays gives the kit's audio, and every song it refuses gives the kit's
//! code. The kit is generated, not stored here: make it as `conformance/README.md` says, then run
//! `SASPLAY_KIT=<kit folder>` names the kit. They are marked ignored, because the kit has
//! to be made first: run them with `cargo test -p runepact-reader -- --include-ignored`. Without the kit they fail then;
//! they never pass by doing nothing.

use std::path::PathBuf;

use runepact_reader::{Edge, Limits, Song, Span, open, open_with};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn expected() -> (PathBuf, Value) {
    let folder =
        PathBuf::from(std::env::var_os("SASPLAY_KIT").expect(
            "SASPLAY_KIT names the kit's folder; conformance/README.md says how to make it",
        ));
    let expected = std::fs::read(folder.join("expected.json")).unwrap();
    (folder, serde_json::from_slice(&expected).unwrap())
}

fn kit() -> (PathBuf, Vec<Value>) {
    let (folder, expected) = expected();
    (folder, expected["songs"].as_array().unwrap().clone())
}

fn hex(digest: impl AsRef<[u8]>) -> String {
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn feed(digest: &mut Sha256, span: &Span) {
    for sample in &span.clip.samples()[span.frames.start * 2..span.frames.end * 2] {
        digest.update(sample.to_le_bytes());
    }
}

/// The kit's own listing: every step's digest and the chain over them.
fn route(song: &Song, steps: usize, stop: bool) -> Vec<(String, String, String)> {
    let (mut chain, mut before, mut rows) = (String::new(), None as Edge, Vec::new());
    let mut push = |scene: &str, digest: Sha256| {
        let digest = hex(digest.finalize());
        chain = hex(Sha256::digest(format!("{chain}{digest}")));
        rows.push((scene.to_owned(), digest, chain.clone()));
    };
    for number in 0..steps {
        let scene = song.order[number % song.order.len()];
        let after =
            (!(stop && number + 1 == steps)).then(|| song.order[(number + 1) % song.order.len()]);
        let step = song.step(before, scene, after).unwrap();
        let mut digest = Sha256::new();
        feed(&mut digest, &step.join);
        feed(&mut digest, &step.scene);
        push(&song.scenes[scene].id, digest);
        before = Some(scene);
    }
    if stop {
        let exit = song.join(before, None).unwrap().clip.clone();
        let mut digest = Sha256::new();
        feed(
            &mut digest,
            &Span {
                frames: 0..exit.frames(),
                clip: exit,
            },
        );
        push("silence", digest);
    }
    rows
}

fn expected_route(report: &Value) -> Vec<(String, String, String)> {
    let text = |row: &Value, name: &str| row[name].as_str().unwrap().to_owned();
    let rows = report["rows"].as_array().unwrap().iter();
    rows.map(|row| {
        (
            text(row, "scene"),
            text(row, "pcmSha256"),
            text(row, "chain"),
        )
    })
    .collect()
}

#[test]
#[ignore = "needs the conformance kit in SASPLAY_KIT"]
fn every_song_of_the_kit_plays_or_is_refused_as_it_says() {
    let (folder, songs) = kit();
    let (mut played, mut refused, mut wrong) = (0, 0, Vec::new());
    for song in &songs {
        let file = song["file"].as_str().unwrap();
        let bytes = std::fs::read(folder.join(file)).unwrap();
        assert_eq!(
            hex(Sha256::digest(&bytes)),
            song["sha256"].as_str().unwrap(),
            "{file}: not the kit's bytes"
        );
        match (song["expect"].as_str().unwrap(), open(&bytes)) {
            ("play", Ok(opened)) => {
                played += 1;
                assert_eq!(
                    u64::from(opened.format_version),
                    song["formatVersion"].as_u64().unwrap()
                );
                assert_eq!(
                    route(&opened, 6, false),
                    expected_route(&song["route"]),
                    "{file}"
                );
                assert_eq!(
                    route(&opened, 3, true),
                    expected_route(&song["stoppedRoute"]),
                    "{file} stopped"
                );
            }
            (code, Err(refusal)) if refusal.code.is_some_and(|found| found.as_str() == code) => {
                refused += 1
            }
            (expected, Ok(_)) => wrong.push(format!("{file}: expected {expected}, played")),
            (expected, Err(refusal)) => {
                wrong.push(format!("{file}: expected {expected}, got {refusal}"))
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let plays = songs.iter().filter(|song| song["expect"] == "play").count();
    assert!(plays > 0 && plays < songs.len());
    assert_eq!((played, refused), (plays, songs.len() - plays));
    println!("{played} played, {refused} refused as the kit says");
}

#[test]
#[ignore = "needs the conformance kit in SASPLAY_KIT"]
fn a_song_opens_at_each_limit_and_not_one_below_it() {
    let (folder, expected) = expected();
    let none = Limits {
        stored_bytes: u64::MAX,
        member_bytes: u64::MAX,
        decoded_frames: u64::MAX,
        scenes: u64::MAX,
    };
    let rows = expected["limits"].as_array().unwrap();
    assert!(!rows.is_empty());
    for row in rows {
        let bytes = std::fs::read(folder.join(row["file"].as_str().unwrap())).unwrap();
        let name = row["limit"].as_str().unwrap();
        let within = |value: u64| {
            let mut limits = none;
            *match name {
                "storedBytes" => &mut limits.stored_bytes,
                "memberBytes" => &mut limits.member_bytes,
                "decodedFrames" => &mut limits.decoded_frames,
                "scenes" => &mut limits.scenes,
                other => panic!("the kit has a limit this reader does not know: {other}"),
            } = value;
            open_with(&bytes, &limits)
        };
        let has = row["songHas"].as_u64().unwrap();
        assert!(within(has).is_ok(), "{row}");
        let refusal = within(has - 1).unwrap_err();
        let code = refusal.code.map(|code| code.as_str());
        assert_eq!(code, row["oneBelow"]["expect"].as_str(), "{row}");
        assert!(refusal.message.starts_with(name), "{refusal}");
    }
}

#[test]
#[ignore = "needs the conformance kit in SASPLAY_KIT"]
fn damage_anywhere_is_refused_without_a_panic() {
    let (folder, songs) = kit();
    let plays = songs
        .iter()
        .filter(|song| song["expect"] == "play" && song["bytes"].as_u64() < Some(400_000));
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };
    for song in plays {
        let whole = std::fs::read(folder.join(song["file"].as_str().unwrap())).unwrap();
        let tail = whole.len() - 4096;
        for round in 0..150 {
            let mut bytes = whole.clone();
            // Half the damage lands in the manifest and the directory, where the structure is.
            let at = match round % 4 {
                0 => random(12_000),
                1 => tail + random(4096),
                _ => random(whole.len()),
            };
            if round % 10 == 9 {
                bytes.truncate(at);
            } else {
                bytes[at] ^= 1 << random(8);
            }
            // A flip in a byte no rule covers (a timestamp, an unused directory field) may still play.
            if let Ok(opened) = open(&bytes) {
                assert_eq!(
                    route(&opened, 3, true),
                    route(&open(&whole).unwrap(), 3, true),
                    "{at}"
                );
            }
        }
    }
}
