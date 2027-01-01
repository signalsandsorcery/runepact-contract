//! Integrated loudness after ITU-R BS.1770-4, for two channels.

use alloc::vec::Vec;

use crate::filter::Chain;

/// What counts as silence, in LUFS.
pub(crate) const SILENCE: f64 = -70.0;

fn lufs(power: f64) -> f64 {
    -0.691 + 10.0 * libm::log10(power.max(1e-14))
}

fn mean(of: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, count) = of.fold((0.0, 0u32), |(sum, count), x| (sum + x, count + 1));
    (count > 0).then(|| sum / f64::from(count))
}

/// Blocks of 400 ms, one every 100 ms. Something shorter than a block is one block.
pub(crate) fn integrated(samples: &[f32], rate: u32) -> f64 {
    let step = (rate / 10) as usize;
    let mut filters = [Chain::k_weighting(f64::from(rate)); 2];
    let steps: Vec<(f64, usize)> = samples
        .chunks(step * 2)
        .map(|part| {
            let sum = part.as_chunks::<2>().0.iter().fold(0.0, |sum, frame| {
                let [left, right] = [0, 1].map(|c| filters[c].run(f64::from(frame[c])));
                sum + left * left + right * right
            });
            (sum, part.len() / 2)
        })
        .collect();
    let whole = steps.iter().filter(|part| part.1 == step).count();
    let blocks: Vec<f64> = if whole < 4 {
        let (sum, frames) = steps
            .iter()
            .fold((0.0, 0), |all, part| (all.0 + part.0, all.1 + part.1));
        Vec::from([sum / frames.max(1) as f64])
    } else {
        steps[..whole]
            .windows(4)
            .map(|block| block.iter().map(|part| part.0).sum::<f64>() / (4 * step) as f64)
            .collect()
    };
    let heard = || {
        blocks
            .iter()
            .copied()
            .filter(|power| lufs(*power) > SILENCE)
    };
    let Some(all) = mean(heard()) else {
        return SILENCE;
    };
    let gate = lufs(all) - 10.0;
    mean(heard().filter(|power| lufs(*power) > gate))
        .map_or(SILENCE, |power| lufs(power).max(SILENCE))
}
