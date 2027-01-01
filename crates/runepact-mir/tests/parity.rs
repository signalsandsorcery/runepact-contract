//! Against what is known of the test song, and against what Athanor measures in it.

mod song;

use runepact_mir::{ChordEvent, Measured, Scene, Stems, axes, measure};
use serde_json::Value;
use song::{Made, TICKS};

const SIXTEENTH: u64 = 240;

fn measured(song: &[Made], rate: u32) -> Vec<Measured> {
    song.iter()
        .map(|made| measure(&made.scene(rate)).unwrap())
        .collect()
}

#[track_caller]
fn strikes(found: &[u64], played: &[u64]) {
    let wanted: Vec<u64> = played.iter().map(|at| at * SIXTEENTH).collect();
    assert_eq!(found.len(), wanted.len(), "{found:?} {wanted:?}");
    for (found, wanted) in found.iter().zip(&wanted) {
        assert!(found.abs_diff(*wanted) <= 1, "{found} {wanted}");
    }
}

#[test]
fn every_strike_is_on_its_tick_at_every_rate() {
    for rate in [32_000, 44_100, 48_000, 96_000] {
        let song = song::song(rate);
        for (made, measured) in song.iter().zip(measured(&song, rate)) {
            let found = measured.occupancy;
            strikes(&found.kick_ticks, &made.kicks);
            strikes(&found.snare_ticks, &made.snares);
            strikes(&found.hat_ticks, &made.hats);
            let mut any = [&made.kicks[..], &made.snares, &made.hats].concat();
            any.sort_unstable();
            any.dedup();
            strikes(&found.drum_transient_ticks, &any);
        }
    }
}

#[test]
fn the_voice_and_the_sub_bass_are_where_they_sound() {
    for rate in [44_100, 48_000] {
        let [verse, chorus, rest] =
            <[Measured; 3]>::try_from(measured(&song::song(rate), rate)).unwrap();
        assert_eq!(verse.occupancy.vocal_windows, [[3_840, 7_680]]);
        assert_eq!(chorus.occupancy.vocal_windows, [[0, 5_760], [8_640, TICKS]]);
        assert!(rest.occupancy.vocal_windows.is_empty());
        assert_eq!(chorus.occupancy.sub_bass_windows, [[0, TICKS]]);
        assert!(rest.occupancy.sub_bass_windows.is_empty());
    }
}

#[test]
fn athanor_says_much_the_same() {
    let athanor: Value = serde_json::from_str(include_str!("athanor/athanor.json")).unwrap();
    let mut song = song::song(48_000);
    for (made, theirs) in song
        .iter_mut()
        .zip(athanor["withStems"].as_array().unwrap())
    {
        // Athanor finds its chords in the sound. Here they are given, so it is asked for them.
        made.chords = theirs["sevenths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|span| seventh(ticks(span)))
            .collect();
    }
    let with_stems: Vec<Measured> = measured(&song, 48_000);
    let mix_only: Vec<Measured> = song
        .iter()
        .map(|made| {
            measure(&Scene {
                stems: Stems::default(),
                ..made.scene(48_000)
            })
            .unwrap()
        })
        .collect();
    for (name, ours) in [("withStems", &with_stems), ("mixOnly", &mix_only)] {
        for (n, (ours, axes)) in ours.iter().zip(axes(ours)).enumerate() {
            let theirs = &athanor[name][n];
            let near = |key: &str, ours: f64, far: f64| {
                let theirs = theirs[key].as_f64().unwrap();
                assert!(
                    (ours - theirs).abs() <= far,
                    "{name} {n} {key}: {ours} {theirs}"
                );
            };
            near("lufs", ours.loudness_lufs, 0.01);
            near("energy", axes.energy.into(), 0.02);
            near("density", axes.density.into(), 0.03);
            near("tension", axes.tension.into(), 0.04);
            // It halves the sample rate without a filter, so what is over 12 kHz folds down and the sound seems brighter.
            near("warmth", axes.warmth.into(), 0.08);
            let windows: Vec<[u64; 2]> = theirs["vocalWindows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|span| ticks(span).try_into().unwrap())
                .collect();
            assert_eq!(ours.occupancy.vocal_windows, windows, "{name} {n}");
        }
    }
    // Its strikes are in steps of 5 ms, some 6 ms late, and it does not hear one on the first frame.
    for (ours, theirs) in with_stems
        .iter()
        .zip(athanor["withStems"].as_array().unwrap())
    {
        for (ours, theirs) in [
            (&ours.occupancy.kick_ticks, &theirs["kick"]),
            (&ours.occupancy.hat_ticks, &theirs["hat"]),
        ] {
            let on_ours = |at: u64| ours.iter().any(|ours| at >= *ours && at - ours <= 30);
            let heard = ticks(theirs).into_iter().filter(|at| on_ours(*at)).count();
            assert!(
                heard >= ours.iter().filter(|at| **at > 0).count(),
                "{ours:?} {theirs}"
            );
        }
    }
}

fn ticks(of: &Value) -> Vec<u64> {
    of.as_array()
        .unwrap()
        .iter()
        .map(|tick| tick.as_u64().unwrap())
        .collect()
}

fn seventh(span: Vec<u64>) -> ChordEvent {
    ChordEvent {
        start_tick: span[0],
        end_tick: span[1],
        root_pitch_class: 7,
        bass_pitch_class: 7,
        interval_mask: 1 | 1 << 4 | 1 << 7 | 1 << 10,
        symbol: "G7".into(),
        function_tension: 0.0,
    }
}

#[test]
#[ignore = "writes the song for tests/athanor/measure.py"]
fn write_the_song() {
    let folder = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("../athanor-song");
    std::fs::create_dir_all(&folder).unwrap();
    for (n, made) in song::song(48_000).iter().enumerate() {
        let parts = [
            ("mix", &made.mix),
            ("drums", &made.drums),
            ("bass", &made.bass),
            ("harmony", &made.harmony),
            ("vocals", &made.vocals),
        ];
        for (name, samples) in parts {
            let bytes: Vec<u8> = samples.iter().flat_map(|x| x.to_le_bytes()).collect();
            std::fs::write(folder.join(format!("{n}-{name}.f32")), bytes).unwrap();
        }
    }
}
