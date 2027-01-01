//! Where the drums are struck.

use alloc::vec;
use alloc::vec::Vec;

use crate::filter::Chain;

/// A drum's place in the spectrum, and how long it takes to fade to about a third.
struct Band {
    low: f64,
    high: f64,
    fade: f64,
}

const KICK: Band = Band {
    low: 45.0,
    high: 135.0,
    fade: 0.060,
};
/// The rattle and not the drum: lower down a kick would be taken for a snare.
const SNARE: Band = Band {
    low: 400.0,
    high: 2_600.0,
    fade: 0.030,
};
const HAT: Band = Band {
    low: 5_200.0,
    high: 14_500.0,
    fade: 0.020,
};

/// Under this a band is taken to hold no drum.
const QUIETEST: f64 = 0.015;
/// A strike is at least this much of the band's loudest: -20 dB.
const SOFTEST: f64 = 0.1;
/// What a snare holds of all the power in the [`RINGS`] seconds after it is struck. The jolt with which a kick begins
/// is in every band too, but is over in a millisecond.
const OF_ALL: f64 = 0.003;
/// What a snare holds against the hat's band. A hat alone holds less.
const OF_HAT: f64 = 0.05;
const RINGS: f64 = 0.040;
/// Strikes closer than this are one strike of several drums.
const TOGETHER: f64 = 0.020;

/// The frames at which each drum is struck, and at which any of them is.
pub(crate) struct Strikes {
    pub(crate) kick: Vec<usize>,
    pub(crate) snare: Vec<usize>,
    pub(crate) hat: Vec<usize>,
    pub(crate) any: Vec<usize>,
}

pub(crate) fn strikes(samples: &[f32], rate: u32) -> Strikes {
    let mono: Vec<f32> = samples
        .as_chunks::<2>()
        .0
        .iter()
        .map(|frame| 0.5 * (frame[0] + frame[1]))
        .collect();
    let sound = Sound::new(&mono, rate);
    let [kick, mut snare, hat] = [KICK, SNARE, HAT].map(|band| sound.through(&band));
    snare.found.retain(|strike| {
        let power = |of: &[f64]| {
            of.iter()
                .skip(strike.block)
                .take(sound.blocks(RINGS))
                .sum::<f64>()
        };
        let rattle = power(&snare.powers);
        rattle >= OF_ALL * power(&sound.powers) && rattle >= OF_HAT * power(&hat.powers)
    });

    let [kick, snare, hat] = [kick, snare, hat].map(|band| {
        band.found
            .iter()
            .map(|strike| strike.frame)
            .collect::<Vec<_>>()
    });
    let mut all = [&kick[..], &snare, &hat].concat();
    all.sort_unstable();
    let near = (TOGETHER * f64::from(rate)) as usize;
    let mut any: Vec<usize> = Vec::new();
    for frame in all {
        if any.last().is_none_or(|last| frame - last > near) {
            any.push(frame);
        }
    }
    Strikes {
        kick,
        snare,
        hat,
        any,
    }
}

/// The drums, looked at in blocks of a third of a millisecond.
struct Sound<'a> {
    mono: &'a [f32],
    rate: f64,
    block: usize,
    /// Each block's peak and power.
    peaks: Vec<f32>,
    powers: Vec<f64>,
}

/// One band of it.
struct Through {
    powers: Vec<f64>,
    found: Vec<Strike>,
}

struct Strike {
    /// Where the band rises.
    block: usize,
    /// Where the strike begins.
    frame: usize,
}

impl<'a> Sound<'a> {
    fn new(mono: &'a [f32], rate: u32) -> Self {
        let block = (rate as usize / 3_000).max(1);
        let blocks = mono.chunks(block);
        Self {
            mono,
            rate: f64::from(rate),
            block,
            peaks: blocks
                .clone()
                .map(|part| part.iter().fold(0.0, |peak: f32, x| peak.max(x.abs())))
                .collect(),
            powers: blocks
                .map(|part| part.iter().map(|x| f64::from(*x) * f64::from(*x)).sum())
                .collect(),
        }
    }

    fn blocks(&self, seconds: f64) -> usize {
        (seconds * self.rate / self.block as f64) as usize
    }

    fn through(&self, band: &Band) -> Through {
        let Some(mut filter) = Chain::between(band.low, band.high, self.rate) else {
            return Through {
                powers: vec![0.0; self.powers.len()],
                found: Vec::new(),
            };
        };
        // Up at once, and down no faster than the drum fades: so the swings of a low note are not taken for strikes.
        let keep = libm::exp(-(self.block as f64) / (band.fade * self.rate));
        let mut level = 0.0f64;
        let (levels, powers): (Vec<f64>, Vec<f64>) = self
            .mono
            .chunks(self.block)
            .map(|part| {
                let (peak, power) = part.iter().fold((0.0f64, 0.0), |(peak, power), x| {
                    let y = filter.run(f64::from(*x));
                    (peak.max(y.abs()), power + y * y)
                });
                level = peak.max(level * keep);
                (level, power)
            })
            .unzip();
        let found = self.rises(&levels);
        Through { powers, found }
    }

    /// A strike doubles the level within 15 ms. Before the first frame there is silence.
    fn rises(&self, levels: &[f64]) -> Vec<Strike> {
        let loudest = levels.iter().copied().fold(0.0, f64::max);
        let gate = QUIETEST.max(SOFTEST * loudest);
        let (back, ahead) = (self.blocks(0.015), self.blocks(0.020));
        let mut found = Vec::new();
        let mut from = None;
        let mut at = 0;
        while at < levels.len() {
            let before = if from.is_none() && at < back {
                0.0
            } else {
                let first = at.saturating_sub(back).max(from.unwrap_or(0));
                levels[first..at]
                    .iter()
                    .copied()
                    .fold(f64::INFINITY, f64::min)
            };
            if levels[at] >= gate && levels[at] >= 2.0 * before {
                let end = (at + ahead).min(levels.len());
                let top =
                    (at..end).fold(at, |top, n| if levels[n] > levels[top] { n } else { top });
                found.push(Strike {
                    block: at,
                    frame: self.begin(at.saturating_sub(ahead), at, top),
                });
                from = Some(top);
                at = top;
            }
            at += 1;
        }
        found
    }

    /// A filter answers late. The strike itself is where the sound before the filter jumps, a little earlier.
    fn begin(&self, first: usize, at: usize, top: usize) -> usize {
        let loudest = |of: &[f32]| of.iter().copied().fold(0.0, f32::max);
        let before = |n: usize| loudest(&self.peaks[n.saturating_sub(9)..n]);
        let most = loudest(&self.peaks[first..=top]);
        let jump = (first..=at)
            .find(|n| self.peaks[*n] >= 0.1 * most && self.peaks[*n] >= 2.0 * before(*n));
        let Some(jump) = jump else {
            return at * self.block;
        };
        let over = (0.05 * self.peaks[jump]).max(1.5 * before(jump));
        let inside = self.mono[jump * self.block..]
            .iter()
            .take(self.block)
            .position(|x| x.abs() > over);
        jump * self.block + inside.unwrap_or(0)
    }
}
