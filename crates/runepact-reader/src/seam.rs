//! How a scene meets itself where the arrangement wraps onto it and the song brings no join for that.

use crate::song::CHANNELS;

/// The length of the fade where a scene meets itself and its loop is not clean.
pub const SEAM_FRAMES: usize = 480;

/// How a scene meets itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seam {
    /// It plays to its last frame and starts again at its first.
    Cut,
    /// It is left [`SEAM_FRAMES`] before its end, these frames play, and it is entered at frame [`SEAM_FRAMES`].
    Fade(Box<[[i16; CHANNELS]]>),
}

/// Finds a scene's [`Seam`] from its sound, piece by piece, for a player that begins before all of it is there.
///
/// A clean loop, whose jump from the last frame to the first is no larger than its largest inner step, stays as it is.
/// Otherwise the two edges fade into each other. A scene too short for the fade also stays as it is.
///
/// ```
/// use runepact_reader::{Seam, SeamScan};
///
/// let scene: Vec<[i16; 2]> = (0..2_000).map(|at| [at * 10, 0]).collect();
/// let mut scan = SeamScan::new(scene.len());
/// for piece in scene.chunks(700) {
///     scan.add(piece);
/// }
/// assert!(matches!(scan.finish(), Some(Seam::Fade(frames)) if frames.len() == 480));
/// ```
#[derive(Clone, Debug)]
pub struct SeamScan {
    frames: usize,
    /// The frames that were given.
    at: usize,
    head: Vec<[i16; CHANNELS]>,
    tail: Vec<[i16; CHANNELS]>,
    last: [i16; CHANNELS],
    /// The largest step between two frames side by side, in either channel.
    inner: i32,
}

fn step(from: [i16; CHANNELS], to: [i16; CHANNELS]) -> i32 {
    let apart = |channel: usize| (i32::from(to[channel]) - i32::from(from[channel])).abs();
    (0..CHANNELS).map(apart).max().unwrap_or(0)
}

impl SeamScan {
    /// For a scene of `frames` frames.
    pub fn new(frames: usize) -> Self {
        Self {
            frames,
            at: 0,
            head: Vec::with_capacity(SEAM_FRAMES),
            tail: Vec::with_capacity(SEAM_FRAMES),
            last: [0; CHANNELS],
            inner: 0,
        }
    }

    /// Takes the next frames of the scene, in order.
    pub fn add(&mut self, piece: &[[i16; CHANNELS]]) {
        let Some(&first) = piece.first() else { return };
        if self.at > 0 {
            self.inner = self.inner.max(step(self.last, first));
        }
        for pair in piece.windows(2) {
            self.inner = self.inner.max(step(pair[0], pair[1]));
        }
        self.last = piece[piece.len() - 1];
        let head = SEAM_FRAMES.saturating_sub(self.at).min(piece.len());
        self.head.extend_from_slice(&piece[..head]);
        let tail = self.frames.saturating_sub(SEAM_FRAMES + self.at);
        self.tail
            .extend_from_slice(piece.get(tail..).unwrap_or(&[]));
        self.at += piece.len();
    }

    /// The seam, or `None` when other than all frames of the scene were given.
    pub fn finish(self) -> Option<Seam> {
        if self.at != self.frames {
            return None;
        }
        let clean = (self.head.first()).is_none_or(|&first| step(self.last, first) <= self.inner);
        if clean || self.frames < 2 * SEAM_FRAMES {
            return Some(Seam::Cut);
        }
        let end = SEAM_FRAMES as i64 - 1;
        let edges = self.tail.iter().zip(&self.head).zip(0i64..);
        let faded = edges.map(|((out, into), along)| {
            std::array::from_fn(|channel| {
                let mixed =
                    i64::from(out[channel]) * (end - along) + i64::from(into[channel]) * along;
                // Half away from zero, as the exporter rounds; between two samples, so it fits.
                (mixed.signum() * ((mixed.abs() + end / 2) / end)) as i16
            })
        });
        Some(Seam::Fade(faded.collect()))
    }
}
