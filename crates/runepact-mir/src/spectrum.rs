//! How bright a sound is, and how much begins in it.

use alloc::vec;
use alloc::vec::Vec;
use core::f64::consts::PI;

/// The analysis looks at the sound up to here, through a window of 2048 samples of this rate, every 512 samples.
const TOP_HZ: f64 = 12_000.0;
const WINDOW: f64 = 2_048.0;
const STEP: u64 = 512;
const BANDS: usize = 128;

pub(crate) struct Spectrum {
    /// The mean centre of the spectrum in Hz.
    pub(crate) centre_hz: f64,
    /// The mean rise of the bands from one look to the next, in dB.
    pub(crate) rise: f64,
}

/// A transform of a power-of-two length.
struct Fourier {
    turns: Vec<[f64; 2]>,
}

impl Fourier {
    fn new(size: usize) -> Self {
        let turns = (0..size / 2)
            .map(|k| -2.0 * PI * k as f64 / size as f64)
            .map(|angle| [libm::cos(angle), libm::sin(angle)])
            .collect();
        Self { turns }
    }

    fn run(&self, data: &mut [[f64; 2]]) {
        let size = data.len();
        let shift = usize::BITS - size.trailing_zeros();
        for at in 0..size {
            let other = at.reverse_bits() >> shift;
            if at < other {
                data.swap(at, other);
            }
        }
        let mut half = 1;
        while half < size {
            let stride = size / (2 * half);
            for group in data.chunks_exact_mut(2 * half) {
                let (low, high) = group.split_at_mut(half);
                for ((a, b), turn) in low
                    .iter_mut()
                    .zip(high)
                    .zip(self.turns.iter().step_by(stride))
                {
                    let turned = [
                        b[0] * turn[0] - b[1] * turn[1],
                        b[0] * turn[1] + b[1] * turn[0],
                    ];
                    *b = [a[0] - turned[0], a[1] - turned[1]];
                    *a = [a[0] + turned[0], a[1] + turned[1]];
                }
            }
            half *= 2;
        }
    }
}

/// The mel scale that is a straight line up to 1 kHz.
fn mel_to_hz(mel: f64) -> f64 {
    if mel < 15.0 {
        mel * 200.0 / 3.0
    } else {
        1_000.0 * libm::exp((mel - 15.0) * libm::log(6.4) / 27.0)
    }
}

fn hz_to_mel(hz: f64) -> f64 {
    if hz < 1_000.0 {
        hz * 3.0 / 200.0
    } else {
        15.0 + libm::log(hz / 1_000.0) * 27.0 / libm::log(6.4)
    }
}

/// For each band its first line of the spectrum, and a weight for that one and the ones after it.
fn bands(line_hz: f64, lines: usize) -> Vec<(usize, Vec<f64>)> {
    let top = hz_to_mel(TOP_HZ);
    let edge = |n: usize| mel_to_hz(top * n as f64 / (BANDS + 1) as f64);
    (0..BANDS)
        .map(|band| {
            let (low, middle, high) = (edge(band), edge(band + 1), edge(band + 2));
            let first = (libm::ceil(low / line_hz) as usize).min(lines);
            let weights = (first..lines)
                .map(|line| line as f64 * line_hz)
                .take_while(|hz| *hz < high)
                .map(|hz| ((hz - low) / (middle - low)).min((high - hz) / (high - middle)))
                .map(|weight| weight * 2.0 / (high - low))
                .collect();
            (first, weights)
        })
        .collect()
}

pub(crate) fn measure(samples: &[f32], rate: u32) -> Spectrum {
    let hz = f64::from(rate);
    let frames = samples.len() / 2;
    let width = libm::round(hz * WINDOW / (2.0 * TOP_HZ)) as usize;
    let size = width.next_power_of_two();
    let window: Vec<f64> = (0..width)
        .map(|n| 0.5 - 0.5 * libm::cos(2.0 * PI * n as f64 / width as f64))
        // As loud as through a window of 2048, whatever the rate is.
        .map(|weight| weight * WINDOW / width as f64)
        .collect();
    let line_hz = hz / size as f64;
    let lines = (size / 2 + 1).min(libm::floor(TOP_HZ / line_hz) as usize + 1);
    let bands = bands(line_hz, lines);
    let fourier = Fourier::new(size);

    let looks = 1 + frames as u64 * 2 * TOP_HZ as u64 / (STEP * u64::from(rate));
    let mut levels = Vec::with_capacity(looks as usize * BANDS);
    let (mut centres, mut loudest) = (0.0, 0.0f64);
    let mut data = vec![[0.0; 2]; size];
    for look in 0..looks {
        let middle = (look * STEP * u64::from(rate) / (2 * TOP_HZ as u64)) as usize;
        data.fill([0.0; 2]);
        for (n, weight) in window.iter().enumerate() {
            let frame = (middle + n)
                .checked_sub(width / 2)
                .and_then(|at| samples.get(2 * at..2 * at + 2));
            if let Some(frame) = frame {
                data[n][0] = weight * 0.5 * (f64::from(frame[0]) + f64::from(frame[1]));
            }
        }
        fourier.run(&mut data);
        let power = |line: usize| data[line][0] * data[line][0] + data[line][1] * data[line][1];
        let (sum, turned) = (0..lines).fold((0.0, 0.0), |(sum, turned), line| {
            let size = libm::sqrt(power(line));
            (sum + size, turned + size * line as f64 * line_hz)
        });
        centres += if sum > 1e-9 { turned / sum } else { 0.0 };
        for (first, weights) in &bands {
            let level: f64 = weights
                .iter()
                .enumerate()
                .map(|(n, weight)| weight * power(first + n))
                .sum();
            loudest = loudest.max(level);
            levels.push(level);
        }
    }

    // In dB, and nothing more than 80 dB under the loudest counts.
    let floor = 10.0 * libm::log10(loudest.max(1e-10)) - 80.0;
    for level in &mut levels {
        *level = (10.0 * libm::log10(level.max(1e-10))).max(floor);
    }
    let rise: f64 = levels
        .iter()
        .zip(&levels[BANDS..])
        .map(|(before, now)| (now - before).max(0.0))
        .sum();
    Spectrum {
        centre_hz: centres / looks as f64,
        rise: rise / (BANDS as f64 * looks as f64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_transform_is_the_sum_it_stands_for() {
        let input: Vec<[f64; 2]> = (0..32u32)
            .map(|n| [f64::from(n * n % 7) - 3.0, f64::from(n % 5)])
            .collect();
        let mut fast = input.clone();
        Fourier::new(32).run(&mut fast);
        for (line, out) in fast.iter().enumerate() {
            let slow = input.iter().enumerate().fold([0.0, 0.0], |sum, (n, x)| {
                let angle = -2.0 * PI * (line * n) as f64 / 32.0;
                let (sin, cos) = (libm::sin(angle), libm::cos(angle));
                [
                    sum[0] + x[0] * cos - x[1] * sin,
                    sum[1] + x[0] * sin + x[1] * cos,
                ]
            });
            assert!((out[0] - slow[0]).abs() < 1e-9 && (out[1] - slow[1]).abs() < 1e-9);
        }
    }
}
