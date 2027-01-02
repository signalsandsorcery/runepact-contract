//! What the writer writes is what the reader plays, and what it cannot write it refuses with a reason.

use runepact_reader::{Limits, open, open_with};
use runepact_writer::{
    CHANNELS, Edge, Error, Join, QUIET_FRAMES, RATE, Scene, Song, Stay, quiet_ends, write,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

const STAY: std::ops::Range<usize> = 96_000..192_000;

/// A sound of whole numbers, another one for each `seed`: a program in any language makes the same.
fn sound(seed: usize, frames: usize) -> Vec<i16> {
    let mut samples: Vec<i16> = (0..frames)
        .flat_map(|n| {
            let left = (n * (seed * 7 + 13)) % 12_000;
            let right = (n * (seed * 5 + 31)) % 9_000;
            [left as i16 - 6_000, 4_500 - right as i16]
        })
        .collect();
    quiet_ends(&mut samples, &STAY);
    samples
}

fn sounds(count: usize) -> Vec<Vec<i16>> {
    (1..=count)
        .map(|seed| sound(seed, 192_000 + seed * 24_000))
        .collect()
}

const NAMES: [(&str, &str); 4] = [
    ("a", "Loop A"),
    ("b", "Loop B"),
    ("c", "Loop C"),
    ("d", "Hörst du „das“?"),
];

/// Every scene once, plain fades, and the Stay in the first.
fn song(sounds: &[Vec<i16>]) -> Song<'_> {
    Song {
        id: "a-song",
        scenes: (sounds.iter().zip(NAMES))
            .map(|(samples, (id, name))| Scene {
                id,
                name,
                bpm: 120,
                samples,
            })
            .collect(),
        order: (0..sounds.len()).collect(),
        joins: vec![],
        stay: Stay {
            place: 0,
            frames: STAY,
        },
        final_silence_frames: 12_000,
    }
}

/// The manifest and the names of all members, in the order of the file.
fn parts(bytes: &[u8]) -> (Value, Vec<String>) {
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let (mut at, mut manifest, mut names) = (0, Value::Null, vec![]);
    while bytes[at..].starts_with(b"PK\x03\x04") {
        let (size, name) = (word(at + 18), word(at + 26) & 0xffff);
        let body = at + 30 + name;
        names.push(String::from_utf8(bytes[at + 30..body].to_vec()).unwrap());
        if at == 0 {
            manifest = serde_json::from_slice(&bytes[body..body + size]).unwrap();
        }
        at = body + size;
    }
    (manifest, names)
}

/// The digest of all that sounds from the first join to the last, without the Stay.
fn heard(bytes: &[u8]) -> String {
    let song = open(bytes).unwrap();
    let mut digest = Sha256::new();
    let mut feed = |samples: &[i16]| samples.iter().for_each(|s| digest.update(s.to_le_bytes()));
    let mut before: Edge = None;
    for (place, &scene) in song.order.iter().enumerate() {
        let step = song
            .step(before, scene, song.order.get(place + 1).copied())
            .unwrap();
        for span in [step.join, step.scene] {
            feed(&span.clip.samples()[span.frames.start * CHANNELS..span.frames.end * CHANNELS]);
        }
        before = Some(scene);
    }
    feed(song.join(before, None).unwrap().clip.samples());
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn a_song_of_any_size_comes_back_as_it_was_given() {
    for count in 1..=4 {
        let sounds = sounds(count);
        let given = song(&sounds);
        let bytes = write(&given).unwrap();
        assert_eq!(
            bytes,
            write(&given).unwrap(),
            "the same song, the same bytes"
        );
        let back = open(&bytes).unwrap();
        assert_eq!((back.id.as_str(), &back.order), ("a-song", &given.order));
        assert_eq!(back.scenes.len(), count);
        for (scene, given) in back.scenes.iter().zip(&given.scenes) {
            assert_eq!(
                (scene.id.as_str(), scene.name.as_str()),
                (given.id, given.name)
            );
            assert_eq!(scene.bpm, Some(120.0));
            assert!(scene.clip.samples() == given.samples);
        }
        let stay = back.stay.unwrap();
        assert_eq!((stay.place, stay.frames), (0, STAY));
        assert_eq!(back.final_silence_frames, 12_000);
        // Three short scenes are a plain song; every other number needs the large archive.
        let (manifest, names) = parts(&bytes);
        let features = manifest["requiredFeatures"].as_array().unwrap();
        assert_eq!(features.iter().any(|f| f == "large-archive-v1"), count != 3);
        assert_eq!(
            names.len(),
            (count + 1) * (count + 1),
            "a join for every way"
        );
    }
}

/// The digest is of the same song packaged by the kit's own generator (`large_archive.py`), read by its own reader.
#[test]
fn the_plain_fades_sound_as_the_kits_do() {
    let sounds = sounds(2);
    let mut given = song(&sounds);
    given.order = vec![0, 1, 0];
    assert_eq!(
        heard(&write(&given).unwrap()),
        "a5cd26a810243fb320fc4a8f04e6e84338f0ffcd032851a05cc0e54c614a7f6a"
    );
}

#[test]
fn joins_that_are_given_sound_in_their_place() {
    let sounds = sounds(3);
    let (into, bridge) = (sound(8, 9_600), sound(9, 48_000));
    let mut given = song(&sounds);
    given.order = vec![2, 0, 1];
    given.stay.place = 1;
    given.joins = vec![
        Join {
            from: None,
            to: Some(2),
            samples: &into,
            trim: 0,
        },
        Join {
            from: Some(2),
            to: Some(0),
            samples: &bridge,
            trim: 96,
        },
    ];
    let bytes = write(&given).unwrap();
    let back = open(&bytes).unwrap();
    let first = back.step(None, 2, Some(0)).unwrap();
    assert_eq!(first.join.clip.samples(), into);
    assert_eq!(first.scene.frames, 0..264_000 - 96);
    let second = back.step(Some(2), 0, Some(1)).unwrap();
    assert_eq!(second.join.clip.samples(), bridge);
    assert_eq!(second.scene.frames, 96..216_000 - 480);
    let (manifest, names) = parts(&bytes);
    assert!(
        manifest["requiredFeatures"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "generated-entrances-v1")
    );
    // A player hears the song's start from the first bytes.
    let first = [
        "manifest.json",
        "audio/silence-to-c.flac",
        "audio/clip-c.flac",
        "audio/c-to-a.flac",
        "audio/clip-a.flac",
    ];
    assert_eq!(names[..5], first);
}

/// A scene over 1,536,000 frames makes a song of three a large one. It has more than 128 FLAC blocks, so several chunks.
#[test]
fn a_long_song_is_a_large_one() {
    let long = [sound(1, 1_560_000), sound(2, 240_000), sound(3, 264_000)];
    let bytes = write(&song(&long)).unwrap();
    let (manifest, _) = parts(&bytes);
    assert_eq!(
        manifest["assets"]["clip-a"]["chunks"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let limits = Limits {
        decoded_frames: u64::MAX,
        ..Limits::default()
    };
    assert!(open_with(&bytes, &limits).unwrap().scenes[0].clip.samples() == long[0]);
}

/// Up to 20 seconds, whatever else the song is. Over 499,999 frames only a large song can hold it.
#[test]
fn a_long_join_makes_a_song_a_large_one() {
    let sounds = sounds(3);
    for (frames, large) in [(499_999, false), (500_000, true), (960_000, true)] {
        let bridge = vec![100i16; frames * CHANNELS];
        let mut given = song(&sounds);
        given.joins.push(Join {
            from: Some(1),
            to: Some(2),
            samples: &bridge,
            trim: 24_000,
        });
        let bytes = write(&given).unwrap_or_else(|error| panic!("{frames}: {error}"));
        let (manifest, _) = parts(&bytes);
        let features = manifest["requiredFeatures"].as_array().unwrap();
        assert_eq!(features.iter().any(|f| f == "large-archive-v1"), large);
    }
    let bridge = vec![100i16; 960_001 * CHANNELS];
    let mut given = song(&sounds);
    given.joins.push(Join {
        from: Some(1),
        to: Some(2),
        samples: &bridge,
        trim: 24_000,
    });
    assert!(matches!(write(&given), Err(Error::Refused(_))));
}

#[test]
fn a_length_that_no_tempo_has_is_refused_with_the_nearest() {
    // Two bars at 105 beats a minute are 219,428.57 frames: either neighbour will do.
    for (frames, bpm, good) in [
        (219_428, 105, true),
        (219_429, 105, true),
        (219_430, 105, false),
        (216_001, 120, false),
    ] {
        let sounds = [sound(1, frames)];
        let mut given = song(&sounds);
        given.scenes[0].bpm = bpm;
        match write(&given) {
            Ok(_) => assert!(good, "{frames} at {bpm}"),
            Err(error) => assert!(
                !good && error.to_string().contains("whole number of ticks"),
                "{error}"
            ),
        }
    }
}

#[test]
fn what_the_format_does_not_hold_is_refused() {
    type Change = fn(&mut Song<'_>);
    let sounds = sounds(3);
    let cases: [(&str, Change); 21] = [
        ("1 to 15 scenes", |s| s.scenes.clear()),
        ("not an id", |s| s.scenes[1].id = "Loop B"),
        ("not an id", |s| s.scenes[1].id = "silence"),
        ("not an id", |s| s.id = ""),
        ("would both be called clip-a", |s| s.scenes[1].id = "a"),
        ("no right side", |s| {
            s.scenes[1].samples = &s.scenes[1].samples[1..]
        }),
        ("a tempo is", |s| s.scenes[1].bpm = 0),
        ("at most 32", |s| s.order = [0, 1, 2].repeat(11)),
        ("which is not there", |s| s.order.push(3)),
        ("leaves out c", |s| s.order = vec![0, 1]),
        ("twice in a row", |s| s.order = vec![0, 1, 1, 2]),
        ("no place 3", |s| s.stay.place = 3),
        ("not a part of its scene", |s| s.stay.frames.end = 216_001),
        ("is not silent", |s| s.stay.frames.start += 1),
        ("the Stay sits outside", |s| {
            static LONG: [i16; 240_000] = [0; 240_000];
            s.joins.push(Join {
                from: Some(0),
                to: Some(1),
                samples: &LONG,
                trim: 120_000,
            });
        }),
        ("no join goes from", |s| {
            s.joins.push(Join {
                from: Some(1),
                to: Some(1),
                samples: &[0; 4],
                trim: 0,
            })
        }),
        ("two joins", |s| {
            let join = Join {
                from: Some(1),
                to: Some(2),
                samples: &[0; 4],
                trim: 0,
            };
            s.joins = vec![join, join];
        }),
        ("is shorter", |s| {
            s.joins.push(Join {
                from: Some(1),
                to: None,
                samples: &[0; 4],
                trim: 300_000,
            })
        }),
        ("leave no sound", |s| {
            s.joins.push(Join {
                from: Some(0),
                to: Some(1),
                samples: &[0; 4],
                trim: 216_000,
            });
        }),
        ("TRIM_LONGER_THAN_JOIN", |s| {
            s.joins.push(Join {
                from: Some(1),
                to: Some(2),
                samples: &[0; 4],
                trim: 3,
            });
        }),
        ("finalSilenceFrames", |s| s.final_silence_frames = 500_000),
    ];
    for (why, change) in cases {
        let mut given = song(&sounds);
        change(&mut given);
        let error = write(&given).expect_err(why);
        assert!(error.to_string().contains(why), "{why}: {error}");
        let last = [
            "the Stay sits outside",
            "TRIM_LONGER_THAN_JOIN",
            "finalSilenceFrames",
        ]
        .contains(&why);
        assert_eq!(matches!(error, Error::Refused(_)), last, "{error:?}");
    }
}

#[test]
fn the_ends_of_a_stay_are_silent_without_a_click() {
    let mut samples = vec![9_600i16; 1_000 * CHANNELS];
    quiet_ends(&mut samples, &(0..700));
    let left: Vec<i16> = samples.iter().step_by(CHANNELS).copied().collect();
    assert_eq!(
        (left[0], left[699], left[96], left[350], left[999]),
        (0, 0, 9_600, 9_600, 9_600)
    );
    assert!(left.windows(2).all(|two| (two[0] - two[1]).abs() <= 100));
}

#[test]
fn quiet_ends_reaches_as_far_as_it_says() {
    // 2 ms.
    assert_eq!(QUIET_FRAMES, RATE as usize / 500);
    let before = vec![9_600i16; 4_000 * CHANNELS];
    let stay = 1_000..3_000;
    let mut samples = before.clone();
    quiet_ends(&mut samples, &stay);
    for frame in 0..4_000 {
        let pair = frame * CHANNELS..(frame + 1) * CHANNELS;
        let far = frame.abs_diff(stay.start).min(frame.abs_diff(stay.end - 1));
        assert_eq!(
            samples[pair.clone()] != before[pair],
            far < QUIET_FRAMES,
            "frame {frame}, {far} from an end of the Stay"
        );
    }
    // An app that keeps its own sounds this far away from both ends finds them as they were.
    let untouched = stay.start + QUIET_FRAMES..stay.end - QUIET_FRAMES;
    let pairs = untouched.start * CHANNELS..untouched.end * CHANNELS;
    assert_eq!(samples[pairs.clone()], before[pairs]);
}

#[test]
fn third_party_scene_metadata_auto_stay_equal_power_and_duration_cut_round_trip() {
    use runepact_writer::{
        FADE_FRAMES, SceneMeta, SongMeta, auto_stay, equal_power_join, render_for_duration,
        write_with_meta,
    };
    use serde_json::json;

    // Two scenes of raw audio without pre-calculated Stay frames.
    let mut explore: Vec<i16> = (0..192_000 * CHANNELS)
        .map(|i| ((i as i32 * 37 % 8_000) - 4_000) as i16)
        .collect();
    let combat: Vec<i16> = (0..192_000 * CHANNELS)
        .map(|i| ((i as i32 * 53 % 10_000) - 5_000) as i16)
        .collect();

    let stay_frames = auto_stay(&explore, 120, FADE_FRAMES, FADE_FRAMES).expect("auto_stay window");
    quiet_ends(&mut explore, &stay_frames);
    let crossfade = equal_power_join(&explore, &combat, 24_000);
    assert_eq!(crossfade.len(), 24_000 * CHANNELS);

    let given = Song {
        id: "neon-chase",
        scenes: vec![
            Scene {
                id: "explore",
                name: "Explore",
                bpm: 120,
                samples: &explore,
            },
            Scene {
                id: "combat",
                name: "Combat",
                bpm: 120,
                samples: &combat,
            },
        ],
        order: vec![0, 1],
        joins: vec![Join {
            from: Some(0),
            to: Some(1),
            samples: &crossfade,
            trim: 24_000,
        }],
        stay: Stay {
            place: 0,
            frames: stay_frames.clone(),
        },
        final_silence_frames: 12_000,
    };

    let scene_metas = [
        SceneMeta {
            tags: &["intro", "explore"],
            energy: Some(0.35),
            valence: Some(0.65),
            beat_frames: &[0, 24_000, 48_000, 72_000],
            pickup_frames: 0,
            tail_frames: 4_800,
            vendor: Some(json!({"google.lyria": {"seed": 42}})),
        },
        SceneMeta {
            tags: &["combat"],
            energy: Some(0.92),
            valence: Some(0.25),
            beat_frames: &[0, 24_000, 48_000],
            pickup_frames: 1_200,
            tail_frames: 0,
            vendor: None,
        },
    ];
    let meta = SongMeta {
        extensions_used: &["runepact.scene-tags.v1", "runepact.beat-grid.v1"],
        vendor: Some(json!({"org.example": {"generator": "third-party"}})),
        scenes: &scene_metas,
    };

    let bytes = write_with_meta(&given, &meta).expect("write_with_meta");
    let opened = open(&bytes).expect("open song with metadata");
    // Scenes are sorted by id: "combat" (0), "explore" (1).
    assert_eq!(opened.scenes_with_tag("combat"), vec![0]);
    assert_eq!(opened.scenes_with_tag("explore"), vec![1]);
    assert_eq!(opened.scenes[0].energy(), Some(0.92));
    assert_eq!(opened.scenes[0].pickup_frames(), 1_200);
    assert_eq!(opened.scenes[1].beat_frames(), &[0, 24_000, 48_000, 72_000]);
    assert_eq!(opened.scenes[1].tail_frames(), 4_800);

    // Short video cut (2.5 s = 120,000 frames) and extended cut (12 s = 576,000 frames).
    let short_cut = render_for_duration(&opened, 120_000);
    assert_eq!(short_cut.len(), 120_000 * CHANNELS);
    assert_eq!(&short_cut[short_cut.len() - CHANNELS..], &[0, 0]);
    let long_cut = render_for_duration(&opened, 576_000);
    assert_eq!(long_cut.len(), 576_000 * CHANNELS);
}
