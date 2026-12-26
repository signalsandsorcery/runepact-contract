//! Writes a `.sasplay` song of format version 3: its scenes as sound, the joins between them, and the order they are
//! played in.
//!
//! [`write()`] gives back the file's bytes, after [`runepact_reader`] has read them. A join that the song does not give
//! is a fade of 10 ms, so a song needs no more than its scenes, its order and its [`Stay`].
//!
//! ```
//! use runepact_writer::{Scene, Song, Stay, quiet_ends, write};
//!
//! // Two bars at 120 beats a minute: 192,000 frames of left and right.
//! let mut samples: Vec<i16> = (0..192_000 * 2).map(|n| (n / 2 * 40 % 8_000 - 4_000) as i16).collect();
//! let stay = Stay { place: 0, frames: 48_000..144_000 };
//! quiet_ends(&mut samples, &stay.frames);
//! let bytes = write(&Song {
//!     id: "one-loop",
//!     scenes: vec![Scene { id: "loop", name: "The loop", bpm: 120, samples: &samples }],
//!     order: vec![0],
//!     joins: vec![],
//!     stay,
//!     final_silence_frames: 12_000,
//! })?;
//! assert_eq!(runepact_reader::open(&bytes)?.scenes[0].name, "The loop");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! It does not write provenance records, and it reads no files.
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

mod zip;

/// The example of the repository's README is a test. It stands here because this crate is not on crates.io.
#[cfg(doctest)]
#[doc = include_str!("../../../README.md")]
struct Readme;

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;

pub use runepact_reader::{CHANNELS, Edge, RATE, Refusal};
use runepact_reader::{Limits, open_with};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// The length of a join that the song does not give: 10 ms.
pub const FADE_FRAMES: usize = 480;
/// The most scenes of a song.
pub const MOST_SCENES: usize = 15;

/// Samples of one FLAC block.
const BLOCK: usize = 4096;
/// The most bytes and the most blocks of one chunk of a large song's sound.
const CHUNK_BYTES: usize = 1 << 20;
const CHUNK_BLOCKS: usize = 128;
/// The most a song may have without being a large one, besides three scenes: frames of a scene, frames of the whole
/// way through with the Stay once, and places in the order.
const PLAIN_SCENE: usize = 1_536_000;
const PLAIN_ROUTE: usize = 5_000_000;
const PLAIN_PLACES: usize = 8;
/// The most places in the order of a large song.
const MOST_PLACES: usize = 32;
/// Frames of one tick at one beat a minute.
const TICK: u64 = RATE as u64 * 60 / 960;
/// The longest id, so that a member's name stays short.
const ID_BYTES: usize = 24;
/// How far [`quiet_ends`] reaches, in frames: 2 ms. Around each of the two frames that it makes silent, the frames
/// nearer than this are made quieter. A frame this far away, or further, is as it was.
pub const QUIET_FRAMES: usize = 96;

/// One scene of a song.
#[derive(Clone, Copy, Debug)]
pub struct Scene<'a> {
    /// The scene's stable id: 1 to 24 lowercase letters, digits and hyphens. `silence` is taken.
    pub id: &'a str,
    /// The name to show.
    pub name: &'a str,
    /// Beats a minute, 1 to 999.
    pub bpm: u16,
    /// Left and right in turn, at [`RATE`]. The length is a whole number of ticks, 960 to the beat: any whole number of
    /// beats is, to the nearest frame.
    pub samples: &'a [i16],
}

/// What plays between two scenes, in place of the end of one and the start of the other.
#[derive(Clone, Copy, Debug)]
pub struct Join<'a> {
    /// The scene before it, by its place in [`Song::scenes`]. `None`: the song starts here.
    pub from: Edge,
    /// The scene after it. `None`: the song ends here.
    pub to: Edge,
    /// Left and right in turn, up to 499,999 frames.
    pub samples: &'a [i16],
    /// How many frames of the scene before and of the scene after it takes the place of. As many as the join has: the
    /// two scenes overlap in it. Fewer: the join puts time between them.
    pub trim: usize,
}

/// The passage a listener may repeat. Its first and its last frame are silent, so that it can be repeated without a
/// click: [`quiet_ends`] makes them so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stay {
    /// Its place in [`Song::order`].
    pub place: usize,
    /// The frames of that scene that repeat. They lie between the scene's two joins.
    pub frames: Range<usize>,
}

/// A song to write.
#[derive(Clone, Debug)]
pub struct Song<'a> {
    /// The song's stable id, of the same letters as a scene's.
    pub id: &'a str,
    /// 1 to [`MOST_SCENES`].
    pub scenes: Vec<Scene<'a>>,
    /// The arrangement: places in [`Song::scenes`]. Every scene comes at least once, none twice in a row, 32 at most.
    pub order: Vec<usize>,
    /// The joins that are not the plain fade. A listener can go from any scene to any other, so any two may have one.
    pub joins: Vec<Join<'a>>,
    /// The passage a listener may repeat.
    pub stay: Stay,
    /// Silence after the last join, up to 499,999 frames.
    pub final_silence_frames: usize,
}

/// Optional third-party and adaptive metadata for one [`Scene`].
///
/// Baseline songs need none of these fields. Generators, game engines and adaptive players use them to tag scenes by
/// state, drive continuous energy controls, or align transitions to beat-tracked live/AI audio whose tempo drifts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SceneMeta<'a> {
    /// Semantic cues such as `"intro"`, `"explore"`, `"combat"`, or `"outro"`.
    pub tags: &'a [&'a str],
    /// Normalized perceptual energy in `0.0..=1.0`.
    pub energy: Option<f64>,
    /// Normalized mood/valence in `0.0..=1.0`.
    pub valence: Option<f64>,
    /// Beat or downbeat frame positions within the scene for variable-tempo recordings.
    pub beat_frames: &'a [usize],
    /// Pre-entry pickup (anacrusis) length in frames.
    pub pickup_frames: usize,
    /// Post-exit ring-out tail length in frames.
    pub tail_frames: usize,
    /// Reverse-DNS vendor conditioning metadata (`serde_json::Value::Object`).
    pub vendor: Option<Value>,
}

/// Optional archive-level forward-compatible extension metadata.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SongMeta<'a> {
    /// Non-required capabilities present in the manifest (`extensionsUsed`).
    pub extensions_used: &'a [&'a str],
    /// Reverse-DNS vendor metadata at the manifest root.
    pub vendor: Option<Value>,
    /// Optional per-scene metadata aligned by index with [`Song::scenes`].
    pub scenes: &'a [SceneMeta<'a>],
}

/// Why a song was not written.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The song is not one the format holds. The text says what to change.
    Invalid(String),
    /// The finished file did not pass the reader.
    Refused(Refusal),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Invalid(why) => f.write_str(why),
            Error::Refused(refusal) => write!(f, "the reader refuses the song: {refusal}"),
        }
    }
}

impl std::error::Error for Error {}

fn invalid<T>(why: impl Into<String>) -> Result<T, Error> {
    Err(Error::Invalid(why.into()))
}

/// Makes the first and the last frame of a [`Stay`] silent, with a dip of 2 ms on each side of both:
/// [`QUIET_FRAMES`] says how far it reaches.
pub fn quiet_ends(samples: &mut [i16], stay: &Range<usize>) {
    for middle in [stay.start, stay.end.saturating_sub(1)] {
        for frame in middle.saturating_sub(QUIET_FRAMES)..=middle.saturating_add(QUIET_FRAMES) {
            let Some(pair) = samples.get_mut(frame * CHANNELS..(frame + 1) * CHANNELS) else {
                break;
            };
            for sample in pair {
                let far = frame.abs_diff(middle) as i32;
                *sample = (i32::from(*sample) * far / QUIET_FRAMES as i32) as i16;
            }
        }
    }
}

/// Finds a low-energy, beat-aligned [`Stay`] window inside `samples` between `head_margin` and `frames - tail_margin`.
///
/// Third-party generators can pass the returned range to [`quiet_ends`] and [`Stay`] instead of choosing seam frames by
/// hand. Returns `None` when the scene has no room for at least [`FADE_FRAMES`] between its margins.
pub fn auto_stay(
    samples: &[i16],
    bpm: u16,
    head_margin: usize,
    tail_margin: usize,
) -> Option<Range<usize>> {
    let frames = samples.len() / CHANNELS;
    let start_min = head_margin.saturating_add(QUIET_FRAMES);
    let end_max = frames.checked_sub(tail_margin.saturating_add(QUIET_FRAMES))?;
    if end_max <= start_min.saturating_add(FADE_FRAMES) {
        return None;
    }
    let safe_bpm = usize::from(bpm.clamp(1, 999));
    let beat = ((RATE as usize) * 60 / safe_bpm).max(FADE_FRAMES);
    let bar = beat.saturating_mul(4);
    let available = end_max - start_min;
    let span = if available >= bar {
        (available / bar) * bar
    } else if available >= beat {
        (available / beat) * beat
    } else {
        available
    };
    if span < FADE_FRAMES {
        return None;
    }
    let step = (beat / 8).clamp(32, 2048);
    let seam_energy = |center: usize| -> u64 {
        let lo = center.saturating_sub(QUIET_FRAMES);
        let hi = (center + QUIET_FRAMES).min(frames.saturating_sub(1));
        (lo..=hi)
            .map(|f| {
                let l = i64::from(samples[f * CHANNELS]).unsigned_abs();
                let r = i64::from(samples[f * CHANNELS + 1]).unsigned_abs();
                l + r
            })
            .sum()
    };
    let mut best: Option<(u64, Range<usize>)> = None;
    let mut pos = start_min;
    while pos + span <= end_max {
        let end = pos + span;
        let cost = seam_energy(pos) + seam_energy(end - 1);
        if best.as_ref().is_none_or(|(best_cost, _)| cost < *best_cost) {
            best = Some((cost, pos..end));
        }
        pos = pos.saturating_add(step);
    }
    best.map(|(_, range)| range)
}

/// Builds a sample-accurate equal-power stereo crossfade of `frames` frames from the end of `from_tail` into the start
/// of `to_head`.
///
/// Uses a `cos`/`sin` equal-power curve so uncorrelated audio crosses without the 3 dB mid-fade dip of a linear ramp,
/// giving multi-scene songs musical transitions without requiring `N²` AI bridge generations.
pub fn equal_power_join(from_tail: &[i16], to_head: &[i16], frames: usize) -> Vec<i16> {
    if frames == 0 {
        return Vec::new();
    }
    let count = frames * CHANNELS;
    let tail_frames = from_tail.len() / CHANNELS;
    let head_frames = to_head.len() / CHANNELS;
    let tail_offset = tail_frames.saturating_sub(frames);
    let denom = (frames.saturating_sub(1)).max(1) as f64;
    let mut out = Vec::with_capacity(count);
    for frame in 0..frames {
        let phase = (frame as f64 / denom) * core::f64::consts::FRAC_PI_2;
        let (gain_out, gain_in) = if frames == 1 {
            (
                core::f64::consts::FRAC_1_SQRT_2,
                core::f64::consts::FRAC_1_SQRT_2,
            )
        } else {
            (phase.cos(), phase.sin())
        };
        for ch in 0..CHANNELS {
            let a = if tail_offset + frame < tail_frames {
                f64::from(from_tail[(tail_offset + frame) * CHANNELS + ch])
            } else {
                0.0
            };
            let b = if frame < head_frames {
                f64::from(to_head[frame * CHANNELS + ch])
            } else {
                0.0
            };
            let mixed = (a * gain_out + b * gain_in)
                .round()
                .clamp(f64::from(i16::MIN), f64::from(i16::MAX));
            out.push(mixed as i16);
        }
    }
    out
}

/// Renders an opened [`runepact_reader::Song`] to an exact stereo duration of `target_frames` frames (`target_frames *
/// 2` interleaved `i16` samples at [`RATE`]).
///
/// Used by video, reel, podcast and game tools to fit an interactive song to an arbitrary cue length:
/// - When `target_frames` is longer than a single pass of the arrangement, repeats the song's [`Stay`] window (or wraps
///   the arrangement seamlessly) enough times to cover `target_frames`, ending through the song's exit join when room
///   allows.
/// - Applies a smooth cosine fade-out over up to `2_400` frames (`50 ms`) when truncating mid-stream so the cut never
///   clicks.
pub fn render_for_duration(song: &runepact_reader::Song, target_frames: usize) -> Vec<i16> {
    if target_frames == 0 || song.order.is_empty() {
        return Vec::new();
    }
    let mut base_frames = 0usize;
    let mut before: Edge = None;
    for (place, &scene) in song.order.iter().enumerate() {
        let after = song.order.get(place + 1).copied();
        if let Some(step) = song.step(before, scene, after) {
            base_frames = base_frames
                .saturating_add(step.join.frames.len())
                .saturating_add(step.scene.frames.len());
        }
        before = Some(scene);
    }
    let exit_frames = song.join(before, None).map_or(0, |exit| exit.clip.frames());
    let full_once = base_frames.saturating_add(exit_frames);
    let stay_extra = song
        .stay
        .as_ref()
        .map(|s| s.frames.len())
        .filter(|&len| len > 0);
    let extra_needed = target_frames.saturating_sub(full_once);
    let mut stay_repeats = match (stay_extra, extra_needed > 0) {
        (Some(len), true) => extra_needed.div_ceil(len),
        _ => 0,
    };

    let mut out = Vec::with_capacity(target_frames * CHANNELS);
    let push_span = |buf: &mut Vec<i16>, samples: &[i16], range: Range<usize>, limit: usize| {
        let left = limit.saturating_sub(buf.len() / CHANNELS);
        if left == 0 || range.start >= range.end {
            return;
        }
        let take = range.len().min(left);
        let start = range.start * CHANNELS;
        let end = (range.start + take) * CHANNELS;
        if end <= samples.len() {
            buf.extend_from_slice(&samples[start..end]);
        }
    };

    let mut truncated = false;
    'outer: loop {
        let mut prev: Edge = None;
        for (place, &scene) in song.order.iter().enumerate() {
            let after = song.order.get(place + 1).copied();
            let Some(step) = song.step(prev, scene, after) else {
                break 'outer;
            };
            push_span(
                &mut out,
                step.join.clip.samples(),
                step.join.frames.clone(),
                target_frames,
            );
            if out.len() / CHANNELS >= target_frames {
                truncated = true;
                break 'outer;
            }
            if let Some(stay) = song
                .stay
                .as_ref()
                .filter(|s| s.place == place && stay_repeats > 0)
            {
                push_span(
                    &mut out,
                    step.scene.clip.samples(),
                    step.scene.frames.start..stay.frames.end,
                    target_frames,
                );
                while stay_repeats > 0 && out.len() / CHANNELS < target_frames {
                    stay_repeats -= 1;
                    push_span(
                        &mut out,
                        step.scene.clip.samples(),
                        stay.frames.clone(),
                        target_frames,
                    );
                }
                push_span(
                    &mut out,
                    step.scene.clip.samples(),
                    stay.frames.end..step.scene.frames.end,
                    target_frames,
                );
            } else {
                push_span(
                    &mut out,
                    step.scene.clip.samples(),
                    step.scene.frames,
                    target_frames,
                );
            }
            if out.len() / CHANNELS >= target_frames {
                truncated = true;
                break 'outer;
            }
            prev = Some(scene);
        }
        // If no Stay was available and we still have significant time left, loop the arrangement before exiting.
        if stay_extra.is_none()
            && base_frames > 0
            && (out.len() / CHANNELS).saturating_add(exit_frames + FADE_FRAMES) < target_frames
        {
            continue;
        }
        if let Some(exit) = song.join(prev, None) {
            let before_exit = out.len() / CHANNELS;
            push_span(
                &mut out,
                exit.clip.samples(),
                0..exit.clip.frames(),
                target_frames,
            );
            if (out.len() / CHANNELS) - before_exit < exit.clip.frames() {
                truncated = true;
            }
        }
        break;
    }

    if truncated {
        let written_frames = out.len() / CHANNELS;
        let fade_len = written_frames.min(2_400);
        if fade_len > 1 {
            let start = written_frames - fade_len;
            let denom = (fade_len - 1) as f64;
            for i in 0..fade_len {
                let gain = ((i as f64 / denom) * core::f64::consts::FRAC_PI_2).cos();
                for ch in 0..CHANNELS {
                    let idx = (start + i) * CHANNELS + ch;
                    out[idx] = (f64::from(out[idx]) * gain).round() as i16;
                }
            }
        }
    }
    if out.len() < target_frames * CHANNELS {
        out.resize(target_frames * CHANNELS, 0);
    }
    out
}

/// A join as it is written.
struct Placed {
    from: Edge,
    to: Edge,
    id: String,
    samples: Vec<i16>,
    trim: usize,
}

/// Writes the song. The same song gives the same bytes on every machine.
pub fn write(song: &Song<'_>) -> Result<Vec<u8>, Error> {
    write_with_meta(song, &SongMeta::default())
}

/// Writes the song with optional third-party scene tags, energy axes, beat grids, and vendor conditioning metadata.
pub fn write_with_meta(song: &Song<'_>, meta: &SongMeta<'_>) -> Result<Vec<u8>, Error> {
    check(song)?;
    if !meta.scenes.is_empty() && meta.scenes.len() != song.scenes.len() {
        return invalid(format!(
            "scene metadata has {} entries for {} scenes",
            meta.scenes.len(),
            song.scenes.len()
        ));
    }
    let joins = joins(song)?;
    let large = is_large(song, &joins)?;

    let mut sounds: Vec<(String, &[i16])> = Vec::new();
    for scene in &song.scenes {
        sounds.push((clip(scene), scene.samples));
    }
    for join in &joins {
        sounds.push((join.id.clone(), &join.samples));
    }
    let (mut assets, mut members) = (Map::new(), BTreeMap::new());
    for (id, samples) in sounds {
        let bytes = encode(&id, samples)?;
        let mut pin = json!({
            "codec": "flac",
            "frames": samples.len() / CHANNELS,
            "path": path(&id),
            "sha256": hex(&bytes),
        });
        if large {
            pin["chunks"] = chunks(&id, &bytes)?;
        }
        if assets.insert(id.clone(), pin).is_some() {
            return invalid(format!(
                "two sounds of the song would both be called {id}: give one of its scenes another id"
            ));
        }
        members.insert(id, bytes);
    }

    let raw = manifest(song, meta, &joins, large, assets).to_string();
    // As they are first heard, so that a player that is still loading can start; then the rest by name.
    let mut order = Vec::new();
    let mut before = None;
    for after in song.order.iter().copied().map(Some).chain([None]) {
        order.extend(find(&joins, before, after).map(|join| join.id.clone()));
        order.extend(after.map(|scene| clip(&song.scenes[scene])));
        before = after;
    }
    order.extend(members.keys().cloned());
    let mut files = vec![("manifest.json".to_owned(), raw.into_bytes())];
    for id in order {
        if let Some(bytes) = members.remove(&id) {
            files.push((path(&id), bytes));
        }
    }
    let files: Vec<_> = files.iter().map(|(n, b)| (n.as_str(), &b[..])).collect();
    let Some(bytes) = zip::stored(&files) else {
        return invalid("the song would be over 4 GiB");
    };
    let any = Limits {
        stored_bytes: u64::MAX,
        member_bytes: u64::MAX,
        decoded_frames: u64::MAX,
        scenes: u64::MAX,
    };
    match open_with(&bytes, &any) {
        Ok(_) => Ok(bytes),
        Err(refusal) => Err(Error::Refused(refusal)),
    }
}

/// What the reader does not ask, and other players do.
fn check(song: &Song<'_>) -> Result<(), Error> {
    let good = |id: &str| {
        (1..=ID_BYTES).contains(&id.len())
            && id != "silence"
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    if !(1..=MOST_SCENES).contains(&song.scenes.len()) {
        return invalid(format!(
            "a song has 1 to {MOST_SCENES} scenes, not {}",
            song.scenes.len()
        ));
    }
    for id in song.scenes.iter().map(|scene| scene.id).chain([song.id]) {
        if !good(id) {
            return invalid(format!(
                "{id:?} is not an id: 1 to {ID_BYTES} lowercase letters, digits and hyphens, and not silence"
            ));
        }
    }
    for scene in &song.scenes {
        if !scene.samples.len().is_multiple_of(CHANNELS) {
            return invalid(format!("{}: its last frame has no right side", scene.id));
        }
        ticks(scene)?;
    }
    if song.order.len() > MOST_PLACES {
        return invalid(format!("the order has at most {MOST_PLACES} places"));
    }
    if let Some(&none) = song.order.iter().find(|&&at| at >= song.scenes.len()) {
        return invalid(format!("the order names scene {none}, which is not there"));
    }
    if let Some(at) = (0..song.scenes.len()).find(|at| !song.order.contains(at)) {
        return invalid(format!("the order leaves out {}", song.scenes[at].id));
    }
    if let Some(pair) = song.order.windows(2).find(|pair| pair[0] == pair[1]) {
        return invalid(format!(
            "the order has {} twice in a row, and a scene has no join with itself",
            song.scenes[pair[0]].id
        ));
    }
    let Some(&at) = song.order.get(song.stay.place) else {
        return invalid(format!("the order has no place {}", song.stay.place));
    };
    let (stay, samples) = (&song.stay.frames, song.scenes[at].samples);
    if stay.is_empty() || stay.end > samples.len() / CHANNELS {
        return invalid("the Stay is not a part of its scene");
    }
    for frame in [stay.start, stay.end - 1] {
        if samples[frame * CHANNELS..][..CHANNELS] != [0; CHANNELS] {
            return invalid(format!(
                "frame {frame} of {} is an end of the Stay and is not silent: see quiet_ends",
                song.scenes[at].id
            ));
        }
    }
    Ok(())
}

/// A scene's length in ticks: exact, or the one that lies less than a frame away.
fn ticks(scene: &Scene<'_>) -> Result<u64, Error> {
    if !(1..=999).contains(&scene.bpm) {
        return invalid(format!("{}: a tempo is 1 to 999", scene.id));
    }
    let bpm = u64::from(scene.bpm);
    let frames = (scene.samples.len() / CHANNELS) as u64;
    let (whole, over) = (frames * bpm / TICK, frames * bpm % TICK);
    if over < bpm {
        Ok(whole)
    } else if TICK - over < bpm {
        Ok(whole + 1)
    } else {
        invalid(format!(
            "{}: {frames} frames are not a whole number of ticks at {bpm} beats a minute; {} are",
            scene.id,
            (whole * TICK + bpm / 2) / bpm,
        ))
    }
}

/// Every join of the song: from silence and from every scene to every other, and to silence.
fn joins(song: &Song<'_>) -> Result<Vec<Placed>, Error> {
    let sides: Vec<Edge> = std::iter::once(None)
        .chain((0..song.scenes.len()).map(Some))
        .collect();
    let mut given = BTreeMap::new();
    for join in &song.joins {
        if join.from == join.to || !sides.contains(&join.from) || !sides.contains(&join.to) {
            return invalid(format!(
                "no join goes from {:?} to {:?}: two different scenes of the song, or a scene and silence",
                join.from, join.to
            ));
        }
        if !join.samples.len().is_multiple_of(CHANNELS) {
            return invalid("the last frame of a join has no right side");
        }
        if given.insert((join.from, join.to), join).is_some() {
            return invalid(format!("two joins from {:?} to {:?}", join.from, join.to));
        }
    }
    let mut all = Vec::new();
    for &from in &sides {
        for &to in sides.iter().filter(|&&to| to != from) {
            let id = format!("{}-to-{}", name(song, from), name(song, to));
            let given = given.get(&(from, to));
            let trim = given.map_or(FADE_FRAMES, |join| join.trim);
            for scene in [from, to].into_iter().flatten() {
                let scene = &song.scenes[scene];
                if scene.samples.len() / CHANNELS < trim {
                    return invalid(format!(
                        "{id} takes the place of {trim} frames, and {} is shorter",
                        scene.id
                    ));
                }
            }
            all.push(Placed {
                from,
                to,
                id,
                samples: match given {
                    Some(join) => join.samples.to_vec(),
                    None => fade(song, from, to),
                },
                trim,
            });
        }
    }
    Ok(all)
}

/// The end of one scene going down as the start of the other comes up, along a straight line.
fn fade(song: &Song<'_>, from: Edge, to: Edge) -> Vec<i16> {
    const COUNT: usize = FADE_FRAMES * CHANNELS;
    let tail = from.map(|scene| song.scenes[scene].samples);
    let tail = tail.map(|samples| &samples[samples.len() - COUNT..]);
    let head = to.map(|scene| &song.scenes[scene].samples[..COUNT]);
    let end = FADE_FRAMES as i32 - 1;
    (0..COUNT)
        .map(|at| {
            let along = (at / CHANNELS) as i32;
            let of = |side: Option<&[i16]>| side.map_or(0, |samples| i32::from(samples[at]));
            let mixed = of(tail) * (end - along) + of(head) * along;
            // Half away from zero. Between two samples, so it fits.
            (mixed.signum() * ((mixed.abs() + end / 2) / end)) as i16
        })
        .collect()
}

/// Whether the song needs `large-archive-v1`.
fn is_large(song: &Song<'_>, joins: &[Placed]) -> Result<bool, Error> {
    let mut route = song.final_silence_frames + song.stay.frames.len();
    let mut trimmed = 0;
    let mut before = None;
    for (place, after) in song
        .order
        .iter()
        .copied()
        .map(Some)
        .chain([None])
        .enumerate()
    {
        let join = find(joins, before, after);
        let (length, trim) = join.map_or((0, 0), |join| (join.samples.len() / CHANNELS, join.trim));
        route += length;
        if let Some(scene) = before {
            let Some(left) =
                (song.scenes[scene].samples.len() / CHANNELS).checked_sub(trimmed + trim)
            else {
                return invalid(format!(
                    "the joins around place {} leave no sound of its scene",
                    place - 1
                ));
            };
            route += left;
        }
        (before, trimmed) = (after, trim);
    }
    Ok(song.scenes.len() != 3
        || song.order.len() > PLAIN_PLACES
        || route > PLAIN_ROUTE
        || (song.scenes.iter()).any(|scene| scene.samples.len() / CHANNELS > PLAIN_SCENE))
}

fn find(joins: &[Placed], from: Edge, to: Edge) -> Option<&Placed> {
    joins.iter().find(|join| (join.from, join.to) == (from, to))
}

fn name<'a>(song: &Song<'a>, edge: Edge) -> &'a str {
    edge.map_or("silence", |scene| song.scenes[scene].id)
}

fn clip(scene: &Scene<'_>) -> String {
    format!("clip-{}", scene.id)
}

fn path(asset: &str) -> String {
    format!("audio/{asset}.flac")
}

fn hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn encode(id: &str, samples: &[i16]) -> Result<Vec<u8>, Error> {
    let wide: Vec<i32> = samples.iter().map(|&sample| i32::from(sample)).collect();
    scriptorium_flac::encode_stereo(&wide, RATE, 16, BLOCK)
        .or_else(|error| invalid(format!("{id}: {error}")))
}

/// Runs of whole FLAC blocks, each with its checksum, its first sample and its bytes.
fn chunks(id: &str, flac: &[u8]) -> Result<Value, Error> {
    let (_, blocks) =
        scriptorium_flac::index_flac(flac).or_else(|error| invalid(format!("{id}: {error}")))?;
    // The first run has the header too.
    let (mut rows, mut from, mut first) = (Vec::new(), 0, 0);
    for (at, block) in blocks.iter().enumerate() {
        let end = block.byte_offset + block.byte_len;
        let full = blocks.get(at + 1).is_none_or(|next| {
            next.byte_offset + next.byte_len - from > CHUNK_BYTES || at + 1 - first == CHUNK_BLOCKS
        });
        if full {
            let start = blocks[first].sample_offset;
            rows.push(json!([hex(&flac[from..end]), start, end - from]));
            (from, first) = (end, at + 1);
        }
    }
    Ok(rows.into())
}

fn manifest(
    song: &Song<'_>,
    meta: &SongMeta<'_>,
    joins: &[Placed],
    large: bool,
    assets: Map<String, Value>,
) -> Value {
    let side = |edge: Edge| match edge {
        Some(scene) => {
            json!({"kind": "scene", "songId": song.id, "sceneId": song.scenes[scene].id})
        }
        None => json!({"kind": "silence"}),
    };
    let asset = |edge: Edge| edge.map(|scene| clip(&song.scenes[scene]));
    let visit = |place: usize| format!("visit-{}", place + 1);

    let mut features = vec![
        "artist-stay-v1",
        "edited-transitions-v1",
        "one-sided-fades-v1",
        "flac-members-v1",
    ];
    // Without it a join with silence takes the place of as many frames as it has.
    if (joins.iter()).any(|join| {
        (join.from.is_none() || join.to.is_none()) && join.trim * CHANNELS != join.samples.len()
    }) {
        features.push("generated-entrances-v1");
    }
    if large {
        features.push("large-archive-v1");
    }

    let scenes: Map<String, Value> = (song.scenes.iter().enumerate())
        .map(|(index, scene)| {
            let mut row = json!({
                "asset": clip(scene),
                "bpm": scene.bpm,
                "displayName": scene.name,
                "lengthTicks": ticks(scene).unwrap_or(0),
            });
            if let Some(extra) = meta.scenes.get(index) {
                let obj = row.as_object_mut().expect("scene row is an object");
                if !extra.tags.is_empty() {
                    obj.insert("tags".into(), json!(extra.tags));
                }
                if let Some(energy) = extra.energy.filter(|v| v.is_finite()) {
                    obj.insert("energy".into(), json!(energy.clamp(0.0, 1.0)));
                }
                if let Some(valence) = extra.valence.filter(|v| v.is_finite()) {
                    obj.insert("valence".into(), json!(valence.clamp(0.0, 1.0)));
                }
                if !extra.beat_frames.is_empty() {
                    obj.insert("beatFrames".into(), json!(extra.beat_frames));
                }
                if extra.pickup_frames > 0 {
                    obj.insert("pickupFrames".into(), json!(extra.pickup_frames));
                }
                if extra.tail_frames > 0 {
                    obj.insert("tailFrames".into(), json!(extra.tail_frames));
                }
                if let Some(vendor) = extra.vendor.as_ref().filter(|v| v.is_object()) {
                    obj.insert("vendor".into(), vendor.clone());
                }
            }
            (scene.id.to_owned(), row)
        })
        .collect();
    let arrangement: Vec<Value> = (song.order.iter().enumerate())
        .map(|(place, &scene)| json!({"instance": visit(place), "scene": song.scenes[scene].id}))
        .collect();
    let transitions: Vec<Value> = (joins.iter())
        .map(|join| {
            let kind = match (join.from, join.to) {
                (None, _) => "entrance",
                (_, None) => "exit",
                _ => "crossfade",
            };
            json!({"from": side(join.from), "to": side(join.to), "asset": join.id, "authoredKind": kind})
        })
        .collect();
    let treatments: Vec<Value> = (joins.iter())
        .map(|join| {
            let end = (join.from).map(|scene| song.scenes[scene].samples.len() / CHANNELS);
            json!({
                "kind": "fade",
                "from": side(join.from),
                "to": side(join.to),
                "overlapAsset": join.id,
                "sourceAsset": asset(join.from),
                "destinationAsset": asset(join.to),
                "sourceTrim": end.map_or([0, 0], |end| [end - join.trim, end]),
                "destinationTrim": [0, join.to.map_or(0, |_| join.trim)],
            })
        })
        .collect();

    let scene = &song.scenes[song.order[song.stay.place]];
    let region = [song.stay.frames.start, song.stay.frames.end];
    let mut stay = json!({
        "songId": song.id,
        "occurrenceId": visit(song.stay.place),
        "assetId": clip(scene),
        "assetSha256": assets[&clip(scene)]["sha256"],
        "localFrames": region,
    });
    let mut repeat = stay.clone();
    repeat["sceneId"] = scene.id.into();
    repeat["preparedSeams"] = json!(region);
    stay["label"] = format!("Stay on {}", scene.name).into();
    stay["maxAdditionalPasses"] = 1.into();

    let mut root = json!({
        "proposalVersion": 3,
        "sampleRateHz": RATE,
        "ticksPerQuarter": 960,
        "requiredFeatures": features,
        "song": {"id": song.id, "scenes": scenes, "arrangement": arrangement},
        "assets": assets,
        "directedTransitions": transitions,
        "edits": {
            "version": 1,
            "savedGeneration": 1,
            "treatments": treatments,
            "repeatRegions": [repeat],
            "artistStay": stay,
            "finalSilenceFrames": song.final_silence_frames,
        },
    });
    let obj = root.as_object_mut().expect("manifest root is an object");
    if !meta.extensions_used.is_empty() {
        obj.insert("extensionsUsed".into(), json!(meta.extensions_used));
    }
    if let Some(vendor) = meta.vendor.as_ref().filter(|v| v.is_object()) {
        obj.insert("vendor".into(), vendor.clone());
    }
    root
}
