//! Measures the scenes of a song for a Runepact work: how much energy, density, tension and warmth each has
//! ([`ExpressionAxes`]), and when its drums, its voice and its sub-bass sound ([`OccupancyWindows`], in ticks).
//!
//! It is arithmetic on samples, with no model and no randomness. The same samples give the same numbers on every
//! computer and in a browser. It needs no standard library and no device.
//!
//! [`measure`] looks at one scene and keeps none of its sound, so a long song needs the memory of its longest scene.
//! [`axes`] then sets all scenes of the song against each other, because how much energy a scene has depends on the
//! scenes around it.
//!
//! ```
//! use runepact_mir::{Scene, axes, measure};
//!
//! // Two bars at 120 BPM, left and right in turn: a loud scene and a quiet one.
//! let tone = |level: f32| -> Vec<f32> {
//!     (0..192_000).flat_map(|n| [level * (n as f32 * 0.03).sin(); 2]).collect()
//! };
//! let (loud, quiet) = (tone(0.5), tone(0.05));
//! let scene = |mix| Scene { mix, sample_rate_hz: 48_000, milli_bpm: 120_000, ticks_per_quarter: 960, length_ticks: 7_680, ..Scene::default() };
//!
//! let measured = [measure(&scene(&loud))?, measure(&scene(&quiet))?];
//! let axes = axes(&measured);
//! assert!(axes[0].energy > axes[1].energy);
//! assert!(measured[0].occupancy.vocal_windows.is_empty(), "no voice was given, so none is claimed");
//! # Ok::<(), runepact_mir::Error>(())
//! ```
#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

extern crate alloc;

mod drums;
mod filter;
mod loudness;
mod spectrum;

use alloc::vec::Vec;
use core::fmt;

use runepact_core::frames_to_ticks;
pub use runepact_core::{ChordEvent, ExpressionAxes, OccupancyWindows};

/// Under this root mean square a voice or the sub-bass is taken to be silent: -38 dBFS.
const SILENT: f64 = 0.0126;
/// It must be at least this much of the whole.
const SHARE: f64 = 0.16;
/// The sub-bass is what sounds under this.
const SUB_BASS_HZ: f64 = 110.0;
/// A part that is less than this much of the whole is not counted among those that play.
const PLAYS: f64 = 0.12;

/// The parts of a scene, each as long as the mix and in the same form.
///
/// `None` says that a part was not given. An empty slice says that the song has no such part.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stems<'a> {
    /// The drums. Without them no strike is reported.
    pub drums: Option<&'a [f32]>,
    /// The bass.
    pub bass: Option<&'a [f32]>,
    /// What is neither drums, bass nor voice.
    pub harmony: Option<&'a [f32]>,
    /// The voice. Without it no vocal window is reported: a guess from the mix would be wrong too often.
    pub vocals: Option<&'a [f32]>,
}

/// One scene to measure.
#[derive(Clone, Copy, Debug, Default)]
pub struct Scene<'a> {
    /// The whole sound: left and right in turn, full scale at 1.
    pub mix: &'a [f32],
    /// Its parts, as far as they are known.
    pub stems: Stems<'a>,
    /// Frames a second, 8,000 to 384,000.
    pub sample_rate_hz: u32,
    /// Thousandths of a beat a minute.
    pub milli_bpm: u32,
    /// Ticks to the quarter note, 960 as a rule.
    pub ticks_per_quarter: u32,
    /// The scene's length. Sound after it is its tail: it counts for the axes and gets no ticks.
    pub length_ticks: u64,
    /// Its chords, if they are known. They add to the tension. They are not guessed from the sound.
    pub chords: &'a [ChordEvent],
}

/// What was measured in one scene.
#[derive(Clone, Debug, PartialEq)]
pub struct Measured {
    /// Integrated loudness after ITU-R BS.1770-4, and -70 for silence.
    pub loudness_lufs: f64,
    /// The mean centre of the spectrum up to 12 kHz, in Hz.
    pub brightness_hz: f64,
    /// How much begins: the mean rise of the spectrum's bands from one look to the next, in dB.
    pub onset_strength: f64,
    /// How many of the four parts play. `None`: not all four were given.
    pub parts_playing: Option<u8>,
    /// How much of the scene's length has a dominant seventh chord, from 0 to 1.
    pub dominant_share: f64,
    /// When the voice, the sub-bass and the drums sound.
    pub occupancy: OccupancyWindows,
}

/// Why a scene cannot be measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The mix holds no frame.
    Empty,
    /// The samples do not come in pairs, or a stem is not as long as the mix.
    Length,
    /// A sample is not a number, or is beyond 1,000 times full scale.
    Sample,
    /// The sample rate is not within 8,000 to 384,000.
    Rate,
    /// The tempo, the ticks to the quarter note or the length in ticks is 0.
    Time,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "the scene holds no sound",
            Self::Length => {
                "samples come in pairs of left and right, and a stem is as long as the mix"
            }
            Self::Sample => "a sample is not a number, or far beyond full scale",
            Self::Rate => "the sample rate must be within 8,000 to 384,000 Hz",
            Self::Time => "the tempo, the ticks to the quarter note and the length must not be 0",
        })
    }
}

impl core::error::Error for Error {}

/// Measures one scene.
///
/// # Errors
///
/// When the scene's numbers or samples are not usable. See [`Error`].
pub fn measure(scene: &Scene<'_>) -> Result<Measured, Error> {
    let Scene { mix, stems, .. } = scene;
    let rate = scene.sample_rate_hz;
    if !(8_000..=384_000).contains(&rate) {
        return Err(Error::Rate);
    }
    if scene.milli_bpm == 0 || scene.ticks_per_quarter == 0 || scene.length_ticks == 0 {
        return Err(Error::Time);
    }
    if mix.is_empty() {
        return Err(Error::Empty);
    }
    let parts = [stems.drums, stems.bass, stems.harmony, stems.vocals];
    let given = || parts.into_iter().flatten();
    if mix.len() % 2 != 0 || given().any(|part| !part.is_empty() && part.len() != mix.len()) {
        return Err(Error::Length);
    }
    // Written so that a sample that is not a number fails too.
    if !core::iter::once(*mix)
        .chain(given())
        .flatten()
        .all(|x| x.abs() <= 1_000.0)
    {
        return Err(Error::Sample);
    }

    let whole = level(mix);
    let parts_playing = parts
        .iter()
        .map(|part| part.map(|part| u8::from(level(part) > PLAYS * whole)))
        .sum();
    let sound = spectrum::measure(mix, rate);
    let drums = stems
        .drums
        .filter(|part| !part.is_empty())
        .map(|part| drums::strikes(part, rate));
    let ticks = |frames: &[usize]| scene.ticks(frames);
    Ok(Measured {
        loudness_lufs: loudness::integrated(mix, rate),
        brightness_hz: sound.centre_hz,
        onset_strength: sound.rise,
        parts_playing,
        dominant_share: scene.dominant_share(),
        occupancy: OccupancyWindows {
            vocal_windows: stems
                .vocals
                .map_or_else(Vec::new, |part| scene.windows(part)),
            sub_bass_windows: scene.windows(&low_end(mix, rate)),
            drum_transient_ticks: drums
                .as_ref()
                .map_or_else(Vec::new, |strikes| ticks(&strikes.any)),
            kick_ticks: drums
                .as_ref()
                .map_or_else(Vec::new, |strikes| ticks(&strikes.kick)),
            snare_ticks: drums
                .as_ref()
                .map_or_else(Vec::new, |strikes| ticks(&strikes.snare)),
            hat_ticks: drums
                .as_ref()
                .map_or_else(Vec::new, |strikes| ticks(&strikes.hat)),
        },
    })
}

/// The axes of all scenes of one song, in the order given.
///
/// Energy and density are partly relative: the loudest scene and the one in which most begins set the measure. So a
/// scene gets other numbers in another song, and one scene alone says little.
#[must_use]
pub fn axes(song: &[Measured]) -> Vec<ExpressionAxes> {
    let of = |f: fn(&Measured) -> f64| song.iter().map(f);
    let loudest = of(|scene| scene.loudness_lufs).fold(f64::NEG_INFINITY, f64::max);
    let quietest = of(|scene| scene.loudness_lufs).fold(f64::INFINITY, f64::min);
    let busiest = of(|scene| scene.onset_strength).fold(1e-6, f64::max);
    let span = (loudest - quietest).max(6.0);
    song.iter()
        .map(|scene| {
            let loud = unit((scene.loudness_lufs + 34.0) / 24.0);
            let louder = unit((scene.loudness_lufs - quietest) / span);
            let busy = unit(scene.onset_strength / busiest);
            let bright = unit((scene.brightness_hz - 700.0) / 3_500.0);
            let energy = 0.38 * loud + 0.34 * louder + 0.18 * busy + 0.10 * bright;
            let density = match scene.parts_playing {
                Some(parts) => 0.55 * f64::from(parts) / 4.0 + 0.45 * busy,
                None => 0.5 * energy + 0.5 * busy,
            };
            let tension = 0.40 * energy + 0.35 * bright + 0.25 * unit(2.0 * scene.dominant_share);
            ExpressionAxes {
                energy: rounded(energy),
                density: rounded(density),
                tension: rounded(tension),
                warmth: rounded((1.0 - 0.75 * bright).clamp(0.05, 0.98)),
                ..ExpressionAxes::default()
            }
        })
        .collect()
}

fn unit(x: f64) -> f64 {
    x.clamp(0.0, 1.0)
}

/// To three digits, which is more than anybody hears.
fn rounded(x: f64) -> f32 {
    (libm::round(unit(x) * 1_000.0) / 1_000.0) as f32
}

/// The root mean square over both channels, and 0 for nothing.
fn level(samples: &[f32]) -> f64 {
    let sum: f64 = samples.iter().map(|x| f64::from(*x) * f64::from(*x)).sum();
    libm::sqrt(sum / samples.len().max(1) as f64)
}

/// What sounds under [`SUB_BASS_HZ`].
fn low_end(mix: &[f32], rate: u32) -> Vec<f32> {
    let mut filters = [filter::Chain::under(SUB_BASS_HZ, f64::from(rate)); 2];
    mix.as_chunks::<2>()
        .0
        .iter()
        .flat_map(|frame| [0, 1].map(|c| filters[c].run(f64::from(frame[c])) as f32))
        .collect()
}

impl Scene<'_> {
    fn tick(&self, frame: usize) -> u64 {
        frames_to_ticks(
            frame as u64,
            self.ticks_per_quarter,
            self.milli_bpm,
            self.sample_rate_hz,
        )
    }

    /// Rising, each once, and none at or after the scene's end.
    fn ticks(&self, frames: &[usize]) -> Vec<u64> {
        let mut ticks: Vec<u64> = frames.iter().map(|frame| self.tick(*frame)).collect();
        ticks.dedup();
        ticks.retain(|tick| *tick < self.length_ticks);
        ticks
    }

    /// Where `part` can be heard in the mix, a quarter of a second at a time.
    fn windows(&self, part: &[f32]) -> Vec<[u64; 2]> {
        let frames = (self.sample_rate_hz / 4) as usize;
        let count = part.len() / (2 * frames);
        let mut windows: Vec<[u64; 2]> = Vec::new();
        let pairs = part
            .chunks_exact(2 * frames)
            .zip(self.mix.chunks_exact(2 * frames));
        for (n, (part, mix)) in pairs.enumerate() {
            let here = level(part);
            if here <= SILENT || here < SHARE * level(mix) {
                continue;
            }
            let start = self.tick(n * frames);
            // The last one reaches to the end. What is left there is too short to judge.
            let end = if n + 1 == count {
                self.length_ticks
            } else {
                self.tick((n + 1) * frames).min(self.length_ticks)
            };
            match windows.last_mut() {
                Some(last) if last[1] == start => last[1] = end.max(start),
                _ => windows.push([start, end]),
            }
        }
        windows.retain(|window| window[0] < window[1]);
        windows
    }

    fn dominant_share(&self) -> f64 {
        /// The major third and the minor seventh above the root.
        const DOMINANT: u32 = 1 << 4 | 1 << 10;
        let ticks: u64 = self
            .chords
            .iter()
            .filter(|chord| chord.interval_mask & DOMINANT == DOMINANT)
            .map(|chord| {
                chord
                    .end_tick
                    .min(self.length_ticks)
                    .saturating_sub(chord.start_tick)
            })
            .sum();
        unit(ticks as f64 / self.length_ticks as f64)
    }
}
