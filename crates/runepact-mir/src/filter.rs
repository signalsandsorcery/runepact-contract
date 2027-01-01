//! Second-order filters, and the loudness filter of ITU-R BS.1770.

use core::f64::consts::PI;

#[derive(Clone, Copy)]
pub(crate) struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

/// The two halves of a fourth-order Butterworth filter.
const FOURTH: [f64; 2] = [0.541_196_100_146_197, 1.306_562_964_876_376_5];

impl Biquad {
    fn new(b: [f64; 3], a: [f64; 3]) -> Self {
        Self {
            b: b.map(|x| x / a[0]),
            a: [a[1] / a[0], a[2] / a[0]],
            z: [0.0; 2],
        }
    }

    fn low_pass(hz: f64, q: f64, rate: f64) -> Self {
        let (sin, cos) = (
            libm::sin(2.0 * PI * hz / rate),
            libm::cos(2.0 * PI * hz / rate),
        );
        let (alpha, one) = (sin / (2.0 * q), 1.0 - cos);
        Self::new(
            [one / 2.0, one, one / 2.0],
            [1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        )
    }

    fn high_pass(hz: f64, q: f64, rate: f64) -> Self {
        let (sin, cos) = (
            libm::sin(2.0 * PI * hz / rate),
            libm::cos(2.0 * PI * hz / rate),
        );
        let (alpha, one) = (sin / (2.0 * q), 1.0 + cos);
        Self::new(
            [one / 2.0, -one, one / 2.0],
            [1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        )
    }

    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z = [
            quiet(self.b[1] * x - self.a[0] * y + self.z[1]),
            quiet(self.b[2] * x - self.a[1] * y),
        ];
        y
    }
}

/// A filter that rings into silence would go on with numbers too small to matter and slow to add.
fn quiet(x: f64) -> f64 {
    if x.abs() < 1e-30 { 0.0 } else { x }
}

/// Up to four second-order filters, one after the other.
#[derive(Clone, Copy)]
pub(crate) struct Chain([Option<Biquad>; 4]);

impl Chain {
    pub(crate) fn run(&mut self, x: f64) -> f64 {
        self.0.iter_mut().flatten().fold(x, |x, stage| stage.run(x))
    }

    /// What is under `hz`.
    pub(crate) fn under(hz: f64, rate: f64) -> Self {
        let [a, b] = FOURTH.map(|q| Some(Biquad::low_pass(hz, q, rate)));
        Self([a, b, None, None])
    }

    /// What is between `low` and `high`. `None`: the rate holds nothing there.
    pub(crate) fn between(low: f64, high: f64, rate: f64) -> Option<Self> {
        let most = 0.45 * rate;
        if low >= most {
            return None;
        }
        let [a, b] = FOURTH.map(|q| Some(Biquad::high_pass(low, q, rate)));
        let [c, d] = FOURTH.map(|q| (high < most).then(|| Biquad::low_pass(high, q, rate)));
        Some(Self([a, b, c, d]))
    }

    /// The K weighting, for any rate: the two analogue filters that the coefficients printed for 48 kHz come from.
    pub(crate) fn k_weighting(rate: f64) -> Self {
        let (hz, q) = (1_681.974_450_955_533, 0.707_175_236_955_419_6);
        let gain = libm::pow(10.0, 3.999_843_853_973_347 / 20.0);
        let middle = libm::pow(gain, 0.499_666_774_154_541_6);
        let k = libm::tan(PI * hz / rate);
        let shelf = Biquad::new(
            [
                gain + middle * k / q + k * k,
                2.0 * (k * k - gain),
                gain - middle * k / q + k * k,
            ],
            [
                1.0 + k / q + k * k,
                2.0 * (k * k - 1.0),
                1.0 - k / q + k * k,
            ],
        );
        let (hz, q) = (38.135_470_876_024_44, 0.500_327_037_323_877_3);
        let k = libm::tan(PI * hz / rate);
        let a0 = 1.0 + k / q + k * k;
        // The standard leaves this one's gain as it is, so its first three numbers are not divided.
        let cut = Biquad {
            b: [1.0, -2.0, 1.0],
            a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
            z: [0.0; 2],
        };
        Self([Some(shelf), Some(cut), None, None])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_k_weighting_at_48_khz_is_the_printed_one() {
        let Chain([Some(shelf), Some(cut), None, None]) = Chain::k_weighting(48_000.0) else {
            panic!("two filters");
        };
        let printed = [
            (shelf.b[0], 1.535_124_859_586_97),
            (shelf.b[1], -2.691_696_189_406_38),
            (shelf.b[2], 1.198_392_810_852_85),
            (shelf.a[0], -1.690_659_293_182_41),
            (shelf.a[1], 0.732_480_774_215_85),
            (cut.a[0], -1.990_047_454_833_98),
            (cut.a[1], 0.990_072_250_366_21),
        ];
        for (ours, theirs) in printed {
            assert!((ours - theirs).abs() < 1e-8, "{ours} {theirs}");
        }
    }
}
