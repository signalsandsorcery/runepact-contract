//! The shared conformance kit: every song it plays gives the kit's audio, and every song it refuses gives the kit's
//! code. The kit is generated, not stored here: make it as `conformance/README.md` says, then run
//! `SASPLAY_KIT=<kit folder> cargo test -p runepact-reader -- --include-ignored`.
//!
//! The tests are marked ignored because the kit has to be made first. Run without it, they fail: they never pass by
//! doing nothing.

use std::collections::BTreeMap;
use std::path::PathBuf;

use runepact_reader::{
    CHANNELS, Edge, Limits, Refusal, Song, Span, StreamingSong, open, open_streaming,
    open_streaming_lazy, open_streaming_with, open_with,
};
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

/// The same songs opened lazily, as one that is still arriving: all of their sound read in order is the sound of the
/// whole song, and a song that is refused is refused with the same code by the end.
#[test]
#[ignore = "needs the conformance kit in SASPLAY_KIT"]
fn every_song_of_the_kit_reads_alike_a_piece_at_a_time() {
    let (folder, songs) = kit();
    let (mut played, mut refused, mut wrong) = (0, 0, Vec::new());
    for row in &songs {
        let file = row["file"].as_str().unwrap();
        let bytes = std::fs::read(folder.join(file)).unwrap();
        let expect = row["expect"].as_str().unwrap();
        let result = open_streaming_lazy(&bytes[..], 1 << 20).and_then(|mut song| {
            let paths: Vec<_> = song.entries().iter().map(|e| e.path.clone()).collect();
            let (mut sound, mut piece) = (BTreeMap::new(), vec![0.0f32; 2 * 3_001]);
            for path in paths {
                let mut all: Vec<f32> = Vec::new();
                loop {
                    match song.read_audio_frames(&path, all.len() as u64 / 2, &mut piece)? {
                        0 => break,
                        frames => all.extend(&piece[..frames * 2]),
                    }
                }
                sound.insert(path, all);
            }
            Ok((song, sound))
        });
        match (expect, result) {
            ("play", Ok((lazy, sound))) => {
                played += 1;
                let whole = open(&bytes).unwrap();
                for (scene, streamed) in whole.scenes.iter().zip(lazy.scenes()) {
                    let want = scene
                        .clip
                        .samples()
                        .iter()
                        .map(|s| f32::from(*s) / 32_768.0);
                    assert!(want.eq(sound[&streamed.path].iter().copied()), "{file}");
                }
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
    println!("{played} played, {refused} refused as the kit says");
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

fn stream_range_into_digest<R: runepact_reader::ReadAt>(
    song: &mut StreamingSong<R>,
    entry_index: usize,
    frames: std::ops::Range<usize>,
    digest: &mut Sha256,
) -> Result<(), Refusal> {
    let mut cursor = frames.start as u64;
    let end = frames.end as u64;
    let mut buf = [0.0f32; 1024 * CHANNELS];
    while cursor < end {
        let take = ((end - cursor) as usize).min(1024);
        let n = song.read_audio_frames(entry_index, cursor, &mut buf[..take * CHANNELS])?;
        assert!(n > 0);
        for &f in &buf[..n * CHANNELS] {
            let s = (f * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16;
            digest.update(s.to_le_bytes());
        }
        cursor += n as u64;
    }
    Ok(())
}

fn stream_join_into_digest<R: runepact_reader::ReadAt>(
    song: &mut StreamingSong<R>,
    from: Edge,
    to: Edge,
    join_frames: u64,
    digest: &mut Sha256,
) -> Result<(), Refusal> {
    let mut cursor = 0u64;
    let mut buf = [0.0f32; 1024 * CHANNELS];
    while cursor < join_frames {
        let take = ((join_frames - cursor) as usize).min(1024);
        let n = song.read_join_frames(from, to, cursor, &mut buf[..take * CHANNELS])?;
        assert!(n > 0);
        for &f in &buf[..n * CHANNELS] {
            let s = (f * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16;
            digest.update(s.to_le_bytes());
        }
        cursor += n as u64;
    }
    Ok(())
}

fn streaming_route<R: runepact_reader::ReadAt>(
    song: &mut StreamingSong<R>,
    steps: usize,
    stop: bool,
) -> Result<Vec<(String, String, String)>, Refusal> {
    let (mut chain, mut before, mut rows) = (String::new(), None as Edge, Vec::new());
    let mut push = |scene: &str, digest: Sha256| {
        let digest = hex(digest.finalize());
        chain = hex(Sha256::digest(format!("{chain}{digest}")));
        rows.push((scene.to_owned(), digest, chain.clone()));
    };
    let order = song.order().to_vec();
    for number in 0..steps {
        let scene = order[number % order.len()];
        let after = (!(stop && number + 1 == steps)).then(|| order[(number + 1) % order.len()]);
        let into = song.join(before, Some(scene)).unwrap();
        let join_frames = into.frames;
        let enter_at = into.enter_at;
        let leave_at = song.join(Some(scene), after).unwrap().leave_at;
        let scene_entry = song.scenes()[scene].entry_index;
        let scene_id = song.scenes()[scene].id.clone();

        let mut digest = Sha256::new();
        stream_join_into_digest(song, before, Some(scene), join_frames, &mut digest)?;
        stream_range_into_digest(song, scene_entry, enter_at..leave_at, &mut digest)?;
        push(&scene_id, digest);
        before = Some(scene);
    }
    if stop {
        let exit_frames = song.join(before, None).unwrap().frames;
        let mut digest = Sha256::new();
        stream_join_into_digest(song, before, None, exit_frames, &mut digest)?;
        push("silence", digest);
    }
    Ok(rows)
}

fn stream_all_entries_check<R: runepact_reader::ReadAt>(
    song: &mut StreamingSong<R>,
) -> Result<(), Refusal> {
    let count = song.entries().len();
    let mut buf = [0.0f32; 2048 * CHANNELS];
    for idx in 0..count {
        let total = song.entries()[idx].frames;
        let mut pos = 0u64;
        while pos < total {
            let n = song.read_audio_frames(idx, pos, &mut buf)?;
            if n == 0 {
                break;
            }
            pos += n as u64;
        }
    }
    Ok(())
}

#[test]
#[ignore = "needs the conformance kit in SASPLAY_KIT"]
fn streaming_reader_plays_or_is_refused_as_the_kit_says() {
    let (folder, expected_root) = expected();
    let songs = expected_root["songs"].as_array().unwrap();
    let mut wrong = Vec::new();
    for song in songs {
        let file = song["file"].as_str().unwrap();
        let bytes = std::fs::read(folder.join(file)).unwrap();
        let outcome: Result<(_, _), Refusal> = (|| {
            let mut opened = open_streaming(&bytes[..], 256 * 1024)?;
            stream_all_entries_check(&mut opened)?;
            assert!(opened.cache_bytes() <= 256 * 1024);
            let r6 = streaming_route(&mut opened, 6, false)?;
            let r3 = streaming_route(&mut opened, 3, true)?;
            assert!(opened.cache_bytes() <= 256 * 1024);
            Ok((opened.format_version(), (r6, r3)))
        })();
        match (song["expect"].as_str().unwrap(), outcome) {
            ("play", Ok((ver, (r6, r3)))) => {
                assert_eq!(u64::from(ver), song["formatVersion"].as_u64().unwrap());
                assert_eq!(r6, expected_route(&song["route"]), "{file}");
                assert_eq!(r3, expected_route(&song["stoppedRoute"]), "{file} stopped");
            }
            (code, Err(refusal)) if refusal.code.is_some_and(|found| found.as_str() == code) => {}
            (exp, Ok(_)) => wrong.push(format!("{file}: expected {exp}, played")),
            (exp, Err(refusal)) => wrong.push(format!("{file}: expected {exp}, got {refusal}")),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    let none = Limits {
        stored_bytes: u64::MAX,
        member_bytes: u64::MAX,
        decoded_frames: u64::MAX,
        scenes: u64::MAX,
    };
    for row in expected_root["limits"].as_array().unwrap() {
        let bytes = std::fs::read(folder.join(row["file"].as_str().unwrap())).unwrap();
        let name = row["limit"].as_str().unwrap();
        let within = |value: u64| {
            let mut limits = none;
            *match name {
                "storedBytes" => &mut limits.stored_bytes,
                "memberBytes" => &mut limits.member_bytes,
                "decodedFrames" => &mut limits.decoded_frames,
                "scenes" => &mut limits.scenes,
                other => panic!("unknown limit {other}"),
            } = value;
            open_streaming_with(&bytes[..], 128 * 1024, &limits)
        };
        let has = row["songHas"].as_u64().unwrap();
        assert!(within(has).is_ok(), "{row}");
        let refusal = within(has - 1).unwrap_err();
        assert_eq!(
            refusal.code.map(|c| c.as_str()),
            row["oneBelow"]["expect"].as_str(),
            "{row}"
        );
    }
}
