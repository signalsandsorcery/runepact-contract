//! What is refused, what is not claimed, and that the numbers are the same everywhere.

mod song;

use runepact_mir::{ChordEvent, Error, Measured, Scene, Stems, axes, measure};
use song::{MILLI_BPM, PPQ, TICKS};

const RATE: u32 = 48_000;

fn plain(mix: &[f32]) -> Scene<'_> {
    Scene {
        mix,
        sample_rate_hz: RATE,
        milli_bpm: MILLI_BPM,
        ticks_per_quarter: PPQ,
        length_ticks: TICKS,
        ..Scene::default()
    }
}

#[test]
fn the_mix_alone_claims_no_voice_and_no_drum() {
    let [_, chorus, _] = song::song(RATE);
    let found = measure(&plain(&chorus.mix)).unwrap();
    assert_eq!(found.parts_playing, None);
    assert_eq!(found.occupancy.sub_bass_windows, [[0, TICKS]]);
    let claimed = found.occupancy;
    assert!(claimed.vocal_windows.is_empty() && claimed.drum_transient_ticks.is_empty());
    assert!(
        claimed.kick_ticks.is_empty()
            && claimed.snare_ticks.is_empty()
            && claimed.hat_ticks.is_empty()
    );
}

#[test]
fn a_part_the_song_does_not_have_is_not_one_that_was_not_given() {
    let [verse, ..] = song::song(RATE);
    let scene = verse.scene(RATE);
    let playing = |vocals| {
        measure(&Scene {
            stems: Stems {
                vocals,
                ..scene.stems
            },
            ..scene
        })
        .unwrap()
        .parts_playing
    };
    assert_eq!(playing(scene.stems.vocals), Some(4));
    assert_eq!(playing(Some(&[])), Some(3));
    assert_eq!(playing(None), None);
}

#[test]
fn what_cannot_be_measured_is_refused() {
    let mix = vec![0.1f32; 9_600];
    let refused = |scene: Scene<'_>| measure(&scene).unwrap_err();
    assert!(measure(&plain(&mix)).is_ok());
    assert_eq!(refused(plain(&[])), Error::Empty);
    assert_eq!(refused(plain(&mix[1..])), Error::Length);
    let stems = Stems {
        bass: Some(&mix[2..]),
        ..Stems::default()
    };
    assert_eq!(
        refused(Scene {
            stems,
            ..plain(&mix)
        }),
        Error::Length
    );
    for sample_rate_hz in [0, 7_999, 384_001] {
        assert_eq!(
            refused(Scene {
                sample_rate_hz,
                ..plain(&mix)
            }),
            Error::Rate
        );
    }
    assert_eq!(
        refused(Scene {
            milli_bpm: 0,
            ..plain(&mix)
        }),
        Error::Time
    );
    assert_eq!(
        refused(Scene {
            ticks_per_quarter: 0,
            ..plain(&mix)
        }),
        Error::Time
    );
    assert_eq!(
        refused(Scene {
            length_ticks: 0,
            ..plain(&mix)
        }),
        Error::Time
    );
    for bad in [f32::NAN, f32::INFINITY, -1_001.0] {
        let mut mix = mix.clone();
        mix[77] = bad;
        assert_eq!(refused(plain(&mix)), Error::Sample);
        let stems = Stems {
            drums: Some(&mix),
            ..Stems::default()
        };
        assert_eq!(
            refused(Scene {
                stems,
                ..plain(&vec![0.1; 9_600])
            }),
            Error::Sample
        );
    }
}

#[test]
fn silence_and_very_short_scenes_are_measured() {
    for frames in [1, 100, 4_799, 19_199, 96_000] {
        let silence = vec![0.0f32; frames * 2];
        let all = Some(&silence[..]);
        let stems = Stems {
            drums: all,
            bass: all,
            harmony: all,
            vocals: all,
        };
        let found = measure(&Scene {
            stems,
            ..plain(&silence)
        })
        .unwrap();
        assert_eq!(found.loudness_lufs, -70.0);
        assert_eq!(
            (
                found.brightness_hz,
                found.onset_strength,
                found.parts_playing
            ),
            (0.0, 0.0, Some(0))
        );
        assert_eq!(found.occupancy, Default::default());
        let axes = axes(&[found]);
        assert_eq!(
            (axes[0].energy, axes[0].density, axes[0].warmth),
            (0.0, 0.0, 0.98)
        );
    }
    assert!(axes(&[]).is_empty());
}

#[test]
fn the_tail_after_the_scene_gets_no_ticks() {
    let [_, chorus, _] = song::song(RATE);
    let half = measure(&Scene {
        length_ticks: TICKS / 2,
        ..chorus.scene(RATE)
    })
    .unwrap()
    .occupancy;
    assert_eq!(half.vocal_windows, [[0, 5_760]]);
    assert_eq!(half.sub_bass_windows, [[0, TICKS / 2]]);
    assert!(
        half.drum_transient_ticks
            .iter()
            .all(|tick| *tick < TICKS / 2)
    );
    assert_eq!(half.kick_ticks.len(), chorus.kicks.len() / 2);
}

#[test]
fn only_a_dominant_seventh_adds_tension_and_only_for_as_long_as_it_sounds() {
    let [verse, ..] = song::song(RATE);
    let share = |interval_mask, end_tick| {
        let chords = [ChordEvent {
            start_tick: TICKS / 2,
            end_tick,
            root_pitch_class: 0,
            bass_pitch_class: 0,
            interval_mask,
            symbol: String::new(),
            function_tension: 0.0,
        }];
        let found = measure(&Scene {
            chords: &chords,
            ..plain(&verse.mix)
        })
        .unwrap();
        (found.dominant_share, axes(&[found])[0].tension)
    };
    let (triad, minor, seventh) = (0b1001_0001, 0b100_1000_1001, 0b100_1001_0001);
    let (none, calm) = share(triad, TICKS);
    assert_eq!((none, share(minor, TICKS).0), (0.0, 0.0));
    assert_eq!(share(seventh, TICKS / 4 * 3).0, 0.25);
    assert_eq!(share(seventh, TICKS * 9).0, 0.5);
    assert!((share(seventh, TICKS).1 - calm - 0.25).abs() < 0.002);
}

/// A sine of 997 Hz in both channels: its loudness in LUFS is its peak in dBFS.
fn tone(seconds: f64, level: f64) -> Vec<f32> {
    (0..(seconds * f64::from(RATE)) as usize)
        .flat_map(|n| {
            let turns = 997.0 * n as f64 / f64::from(RATE);
            [(level * libm::sin(std::f64::consts::TAU * turns)) as f32; 2]
        })
        .collect()
}

#[test]
fn loudness_is_that_of_the_standard() {
    let loudness = |mix: &[f32]| measure(&plain(mix)).unwrap().loudness_lufs;
    for (level, lufs) in [(1.0, 0.0), (0.1, -20.0)] {
        // The last one ends in the middle of a step, and the first is shorter than a block.
        for seconds in [0.3, 4.0, 0.45] {
            let found = loudness(&tone(seconds, level));
            assert!((found - lufs).abs() < 0.1, "{seconds} {level}: {found}");
        }
    }
    // What is far quieter than the rest does not count: as long again at -25 dB.
    let gated = loudness(&[tone(4.0, 0.1), tone(4.0, 0.1 * 0.056)].concat());
    assert!((gated + 20.0).abs() < 0.2, "{gated}");
}

#[test]
fn a_part_that_is_buried_does_not_count() {
    let (mix, buried, heard) = (tone(4.0, 0.9), tone(4.0, 0.05), tone(4.0, 0.3));
    let of = |part| {
        let stems = Stems {
            drums: Some(&[]),
            bass: Some(&[]),
            harmony: Some(&mix),
            vocals: Some(part),
        };
        let found = measure(&Scene {
            stems,
            ..plain(&mix)
        })
        .unwrap();
        (found.parts_playing, found.occupancy.vocal_windows.len())
    };
    assert_eq!(of(&buried), (Some(1), 0));
    assert_eq!(of(&heard), (Some(2), 1));
}

/// Bursts of 10 kHz, each `(seconds, level)`, and one of 60 Hz at `kick`.
fn bursts(kick: f64, at: &[(f64, f64)]) -> Vec<f32> {
    let mut drums = vec![0.0f32; RATE as usize * 4];
    let all = at.iter().map(|(at, level)| (*at, *level, 10_000.0, 0.02));
    for (at, level, hz, fade) in all.chain([(kick, 0.5, 60.0, 0.09)]) {
        let first = (at * f64::from(RATE)) as usize;
        for (n, frame) in drums
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .skip(first)
            .take(24_000)
            .enumerate()
        {
            let t = n as f64 / f64::from(RATE);
            let x = level * libm::exp(-t / fade) * libm::sin(std::f64::consts::TAU * hz * t);
            *frame = frame.map(|was| was + x as f32);
        }
    }
    drums
}

#[test]
fn strikes_together_are_one_and_the_softest_are_left_out() {
    let found = |kick: f64, at: &[(f64, f64)]| {
        let drums = bursts(kick, at);
        let stems = Stems {
            drums: Some(&drums),
            ..Stems::default()
        };
        let found = measure(&Scene {
            stems,
            ..plain(&drums)
        })
        .unwrap()
        .occupancy;
        (
            found.kick_ticks.len(),
            found.hat_ticks.len(),
            found.drum_transient_ticks.len(),
        )
    };
    // 10 ms after the kick, softly 10 ms before it, and 200 ms after it.
    assert_eq!(found(0.0, &[(0.01, 0.4)]), (1, 1, 1));
    assert_eq!(found(0.5, &[(0.49, 0.04)]), (1, 1, 1));
    assert_eq!(found(0.0, &[(0.2, 0.4)]), (1, 1, 2));
    // A soft one beside a loud one: at a quarter it is heard, at a twentieth it is not.
    assert_eq!(found(0.0, &[(0.5, 0.8), (1.0, 0.2)]).1, 2);
    assert_eq!(found(0.0, &[(0.5, 0.8), (1.0, 0.04)]).1, 1);
}

/// Every bit of every number. Windows, macOS, Linux and a browser must all say this.
#[test]
fn the_numbers_are_the_same_on_every_computer() {
    let song = song::song(44_100);
    let found: Vec<Measured> = song
        .iter()
        .map(|made| measure(&made.scene(44_100)).unwrap())
        .collect();
    let mut sum = 0xcbf2_9ce4_8422_2325u64;
    let mut add = |bits: u64| sum = (sum ^ bits).wrapping_mul(0x0100_0000_01b3);
    for scene in &found {
        for x in [
            scene.loudness_lufs,
            scene.brightness_hz,
            scene.onset_strength,
        ] {
            add(x.to_bits());
        }
        scene
            .occupancy
            .drum_transient_ticks
            .iter()
            .for_each(|tick| add(*tick));
    }
    for axes in axes(&found) {
        for x in [axes.energy, axes.density, axes.tension, axes.warmth] {
            add(x.to_bits().into());
        }
    }
    assert_eq!(format!("{sum:016x}"), "43046f0d627e3c19");
}
