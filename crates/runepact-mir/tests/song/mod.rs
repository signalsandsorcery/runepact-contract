//! A song of three scenes, made here, of which everything is known: when each drum is struck and when the voice sings.

use std::f64::consts::TAU;

use runepact_mir::{ChordEvent, Scene, Stems};

pub const MILLI_BPM: u32 = 120_000;
pub const PPQ: u32 = 960;
/// Four bars.
pub const TICKS: u64 = 16 * PPQ as u64;
pub const SECONDS: f64 = 8.0;

// Each test file uses a part of it.
#[allow(dead_code)]
pub struct Made {
    pub mix: Vec<f32>,
    pub drums: Vec<f32>,
    pub bass: Vec<f32>,
    pub harmony: Vec<f32>,
    pub vocals: Vec<f32>,
    pub chords: Vec<ChordEvent>,
    /// In sixteenths of a bar from the start.
    pub kicks: Vec<u64>,
    pub snares: Vec<u64>,
    pub hats: Vec<u64>,
}

impl Made {
    pub fn scene(&self, rate: u32) -> Scene<'_> {
        Scene {
            mix: &self.mix,
            stems: Stems {
                drums: Some(&self.drums),
                bass: Some(&self.bass),
                harmony: Some(&self.harmony),
                vocals: Some(&self.vocals),
            },
            sample_rate_hz: rate,
            milli_bpm: MILLI_BPM,
            ticks_per_quarter: PPQ,
            length_ticks: TICKS,
            chords: &self.chords,
        }
    }
}

/// The same numbers on every computer, which the standard library's sine does not promise.
fn sine(turns: f64) -> f64 {
    libm::sin(TAU * turns)
}

struct Noise(u32);

impl Noise {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        f64::from(self.0) / f64::from(u32::MAX) * 2.0 - 1.0
    }
}

fn add(to: &mut [f32], rate: u32, sixteenth: u64, mut sound: impl FnMut(f64) -> f64, seconds: f64) {
    let first = (sixteenth * u64::from(rate) / 8) as usize;
    let frames = (seconds * f64::from(rate)) as usize;
    for (n, frame) in to
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .skip(first)
        .take(frames)
        .enumerate()
    {
        let x = sound(n as f64 / f64::from(rate)) as f32;
        frame[0] += x;
        frame[1] += x;
    }
}

fn tone(frames: usize, rate: u32, hz: &[(f64, f64)], level: impl Fn(f64) -> f64) -> Vec<f32> {
    (0..frames)
        .flat_map(|n| {
            let t = n as f64 / f64::from(rate);
            let x: f64 = hz.iter().map(|(hz, part)| part * sine(hz * t)).sum();
            [(x * level(t)) as f32; 2]
        })
        .collect()
}

fn make(
    rate: u32,
    kicks: &[u64],
    snares: &[u64],
    hats: &[u64],
    levels: [f64; 3],
    voice: &[[f64; 2]],
) -> Made {
    let frames = (SECONDS * f64::from(rate)) as usize;
    let mut drums = vec![0.0; frames * 2];
    let mut noise = Noise(0x2545_f491);
    for at in kicks {
        // From 150 Hz down to 50.
        let kick = |t: f64| {
            0.8 * libm::exp(-t / 0.09)
                * sine(50.0 * t + 100.0 * 0.02 * (1.0 - libm::exp(-t / 0.02)))
        };
        add(&mut drums, rate, *at, kick, 0.5);
    }
    for at in snares {
        let snare =
            |t: f64| 0.5 * libm::exp(-t / 0.05) * (0.6 * noise.next() + 0.4 * sine(210.0 * t));
        add(&mut drums, rate, *at, snare, 0.3);
    }
    for at in hats {
        let mut last = 0.0;
        let hat = |t: f64| {
            let x = noise.next();
            let high = x - last;
            last = x;
            0.12 * libm::exp(-t / 0.02) * high
        };
        add(&mut drums, rate, *at, hat, 0.12);
    }
    let [bass, pad, sung] = levels;
    let bass = tone(frames, rate, &[(55.0, 1.0), (110.0, 0.3)], |_| bass);
    let harmony = tone(
        frames,
        rate,
        &[(196.0, 1.0), (246.94, 0.8), (293.66, 0.8), (349.23, 0.6)],
        |_| pad / 3.0,
    );
    let vocals = tone(
        frames,
        rate,
        &[(330.0, 1.0), (660.0, 0.7), (990.0, 0.5), (2_640.0, 0.2)],
        |t| {
            if voice.iter().any(|span| t >= span[0] && t < span[1]) {
                sung / 2.0
            } else {
                0.0
            }
        },
    );
    let mix = (0..frames * 2)
        .map(|n| drums[n] + bass[n] + harmony[n] + vocals[n])
        .collect();
    Made {
        mix,
        drums,
        bass,
        harmony,
        vocals,
        chords: Vec::new(),
        kicks: kicks.to_vec(),
        snares: snares.to_vec(),
        hats: hats.to_vec(),
    }
}

/// A verse with half the drums, a chorus with everything, and a break that is the pad alone.
pub fn song(rate: u32) -> [Made; 3] {
    let every = |step: usize, from: u64| (from..64).step_by(step).collect::<Vec<u64>>();
    let verse = make(
        rate,
        &every(8, 0),
        &[],
        &every(4, 2),
        [0.1, 0.1, 0.1],
        &[[2.0, 4.0]],
    );
    let chorus = make(
        rate,
        &every(4, 0),
        &every(8, 4),
        &every(2, 0),
        [0.25, 0.25, 0.3],
        &[[0.0, 3.0], [4.5, 8.0]],
    );
    let rest = make(rate, &[], &[], &[], [0.0, 0.08, 0.0], &[]);
    [verse, chorus, rest]
}
