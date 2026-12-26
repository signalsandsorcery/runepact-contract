//! A checked song: its scenes, the joins between them, and what to play for each step.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use serde_json::Value;

use crate::rules::{endpoint, field, list, object, text, whole};
use crate::{Checked, damage};

/// Frames per second of every song.
pub const RATE: u32 = 48_000;
/// Every song is stereo.
pub const CHANNELS: usize = 2;
/// The fade where a scene meets itself and its loop is not clean.
const SEAM_FRAMES: usize = 480;

/// Decoded audio, shared and never changed: interleaved 16-bit stereo at [`RATE`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip(Arc<[i16]>);

impl Clip {
    pub(crate) fn new(samples: Arc<[i16]>) -> Self {
        Self(samples)
    }

    /// Interleaved samples, left first.
    pub fn samples(&self) -> &[i16] {
        &self.0
    }

    /// Length in frames.
    pub fn frames(&self) -> usize {
        self.0.len() / CHANNELS
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct ParsedSceneMeta {
    tags: Vec<String>,
    energy: Option<f64>,
    valence: Option<f64>,
    beat_frames: Vec<usize>,
    pickup_frames: usize,
    tail_frames: usize,
}

/// One scene of a song.
#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    /// The scene's stable id.
    pub id: String,
    /// The name to show.
    pub name: String,
    /// Tempo, when the song gives one.
    pub bpm: Option<f64>,
    /// The whole scene. What sounds is a part of it: its joins replace its edges.
    pub clip: Clip,
    meta: ParsedSceneMeta,
}

impl Scene {
    /// Optional semantic tags (such as `"intro"`, `"explore"`, `"combat"`, `"outro"`).
    pub fn tags(&self) -> &[String] {
        &self.meta.tags
    }

    /// Optional normalized perceptual energy in `[0.0, 1.0]`.
    pub fn energy(&self) -> Option<f64> {
        self.meta.energy
    }

    /// Optional normalized valence/mood in `[0.0, 1.0]`.
    pub fn valence(&self) -> Option<f64> {
        self.meta.valence
    }

    /// Optional beat or downbeat frame positions for variable-tempo recordings.
    pub fn beat_frames(&self) -> &[usize] {
        &self.meta.beat_frames
    }

    /// Optional pre-entry pickup (anacrusis) length in frames.
    pub fn pickup_frames(&self) -> usize {
        self.meta.pickup_frames
    }

    /// Optional post-exit decay/reverb tail length in frames.
    pub fn tail_frames(&self) -> usize {
        self.meta.tail_frames
    }
}

/// One end of a join: a scene by its place in [`Song::scenes`], or silence.
pub type Edge = Option<usize>;

/// What plays between two scenes. It replaces the end of one and the start of the other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Join {
    /// The join's own audio. Empty where a clean loop meets itself.
    pub clip: Clip,
    /// The frame the outgoing scene stops at.
    pub leave_at: usize,
    /// The frame the incoming scene starts at.
    pub enter_at: usize,
}

/// The passage the artist lets a listener repeat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stay {
    /// Its place in [`Song::order`].
    pub place: usize,
    /// The frames of that scene that repeat.
    pub frames: Range<usize>,
}

/// A part of a clip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// The audio.
    pub clip: Clip,
    /// The frames of it that sound.
    pub frames: Range<usize>,
}

/// One step of a performance: the join into a scene, then the scene up to where its next join begins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// The join into the scene.
    pub join: Span,
    /// The scene's own audio.
    pub scene: Span,
}

/// A song that passed every check.
#[derive(Clone, Debug, PartialEq)]
pub struct Song {
    /// 2 or 3.
    pub format_version: u8,
    /// The song's stable id.
    pub id: String,
    /// The scenes, sorted by id.
    pub scenes: Vec<Scene>,
    /// The arrangement: places in [`Song::scenes`].
    pub order: Vec<usize>,
    /// The artist's Stay, when it names an occurrence of the arrangement.
    pub stay: Option<Stay>,
    /// Silence after the last exit, in frames.
    pub final_silence_frames: usize,
    joins: BTreeMap<(Edge, Edge), Join>,
}

impl Song {
    /// Indices in [`Song::scenes`] of every scene carrying `tag`.
    pub fn scenes_with_tag(&self, tag: &str) -> Vec<usize> {
        self.scenes
            .iter()
            .enumerate()
            .filter_map(|(idx, scene)| scene.tags().iter().any(|t| t == tag).then_some(idx))
            .collect()
    }

    /// The join between two edges, when the song has one. A scene meets itself only where the arrangement wraps.
    pub fn join(&self, from: Edge, to: Edge) -> Option<&Join> {
        self.joins.get(&(from, to))
    }

    /// The audio of `scene` between its neighbours, or `None` when the song has no such joins or they leave the
    /// scene no room.
    pub fn step(&self, before: Edge, scene: usize, after: Edge) -> Option<Step> {
        let into = self.join(before, Some(scene))?;
        let frames = into.enter_at..self.join(Some(scene), after)?.leave_at;
        (frames.start <= frames.end).then(|| Step {
            join: Span {
                clip: into.clip.clone(),
                frames: 0..into.clip.frames(),
            },
            scene: Span {
                clip: self.scenes[scene].clip.clone(),
                frames,
            },
        })
    }

    pub(crate) fn build(
        manifest: &Value,
        format_version: u8,
        clips: &BTreeMap<String, Clip>,
        most: Option<u64>,
    ) -> Checked<Song> {
        let (song, edits) = (field(manifest, "song")?, field(manifest, "edits")?);
        let clip = |asset: &str| match clips.get(asset) {
            Some(clip) => Ok(clip.clone()),
            None => damage(format!("{asset} is not one of the song's assets")),
        };
        let mut scenes = Vec::new();
        for (id, scene) in object(song, "scenes")? {
            let clip = clip(text(scene, "asset")?)?;
            let meta = parse_scene_meta(scene, clip.frames());
            scenes.push(Scene {
                id: id.clone(),
                name: scene["displayName"].as_str().unwrap_or(id).to_owned(),
                bpm: scene["bpm"].as_f64(),
                clip,
                meta,
            });
        }
        scenes.sort_by(|a, b| a.id.cmp(&b.id));
        let place = |id: &str| match scenes.binary_search_by(|scene| scene.id.as_str().cmp(id)) {
            Ok(place) => Ok(place),
            Err(_) => damage(format!("the song has no scene {id}")),
        };

        let stay = field(edits, "artistStay")?;
        let occurrence = text(stay, "occurrenceId")?;
        let (mut order, mut stay_place) = (Vec::new(), None);
        for row in list(song, "arrangement")? {
            if text(row, "instance")? == occurrence {
                stay_place = Some(order.len());
            }
            order.push(place(text(row, "scene")?)?);
        }
        let (Some(&first), Some(&last)) = (order.first(), order.last()) else {
            return damage("the arrangement is empty");
        };

        let mut joins = BTreeMap::new();
        for row in list(edits, "treatments")? {
            let edge = |end| endpoint(field(row, end)?)?.map(place).transpose();
            let key = (edge("from")?, edge("to")?);
            let at =
                |trim: &str, end: usize| match list(row, trim)?.get(end).and_then(Value::as_u64) {
                    Some(frame) => Ok(frame as usize),
                    None => damage(format!("{trim} is not two frames")),
                };
            let join = Join {
                clip: clip(text(row, "overlapAsset")?)?,
                leave_at: at("sourceTrim", 0)?,
                enter_at: at("destinationTrim", 1)?,
            };
            if joins.insert(key, join).is_some() {
                return damage("two joins between the same scenes");
            }
        }
        if first == last {
            joins
                .entry((Some(last), Some(first)))
                .or_insert_with(|| seam(&scenes[first].clip));
        }

        let final_silence_frames = match whole(edits, "finalSilenceFrames")? {
            frames @ 0..=499_999 => frames as usize,
            frames => return damage(format!("finalSilenceFrames is 0 to 499999, not {frames}")),
        };
        let mut built = Song {
            format_version,
            id: text(song, "id")?.to_owned(),
            scenes,
            order,
            stay: None,
            final_silence_frames,
            joins,
        };
        if let Some(place) = stay_place {
            built.stay = Some(Stay {
                place,
                frames: stay_frames(stay)?,
            });
        }
        built.check_route(most)?;
        Ok(built)
    }

    /// The whole arrangement can be played, and the Stay sits inside what sounds of its scene.
    fn check_route(&self, most: Option<u64>) -> Checked<()> {
        let mut total = self.final_silence_frames as u64;
        for (place, &scene) in self.order.iter().enumerate() {
            let before = place.checked_sub(1).map(|place| self.order[place]);
            let after = self.order.get(place + 1).copied();
            let Some(step) = self.step(before, scene, after) else {
                return damage(format!(
                    "the joins around step {} leave it no audio",
                    place + 1
                ));
            };
            if let Some(stay) = self.stay.as_ref().filter(|stay| stay.place == place) {
                let inside = step.scene.frames.start <= stay.frames.start
                    && stay.frames.end <= step.scene.frames.end;
                if !inside {
                    return damage("the Stay sits outside what sounds of its scene");
                }
                total += stay.frames.len() as u64;
            }
            total += (step.join.frames.len() + step.scene.frames.len()) as u64;
        }
        if let Some(exit) = self.join(self.order.last().copied(), None) {
            total += exit.clip.frames() as u64;
        }
        if most.is_some_and(|most| total > most) {
            return damage("the arrangement is longer than a plain song may be");
        }
        Ok(())
    }
}

fn frame(value: &Value) -> Option<usize> {
    usize::try_from(value.as_u64()?).ok()
}

fn parse_scene_meta(scene: &Value, max_frames: usize) -> ParsedSceneMeta {
    let unit = |key: &str| {
        scene
            .get(key)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
    };
    let tags = scene
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let beat_frames = scene
        .get("beatFrames")
        .and_then(Value::as_array)
        .map(|arr| {
            let mut frames: Vec<usize> = arr
                .iter()
                .filter_map(frame)
                .filter(|&f| f <= max_frames)
                .collect();
            frames.sort_unstable();
            frames.dedup();
            frames
        })
        .unwrap_or_default();
    let pickup_frames = scene
        .get("pickupFrames")
        .and_then(frame)
        .unwrap_or(0)
        .min(max_frames);
    let tail_frames = scene
        .get("tailFrames")
        .and_then(frame)
        .unwrap_or(0)
        .min(max_frames);
    ParsedSceneMeta {
        tags,
        energy: unit("energy"),
        valence: unit("valence"),
        beat_frames,
        pickup_frames,
        tail_frames,
    }
}

fn stay_frames(stay: &Value) -> Checked<Range<usize>> {
    match list(stay, "localFrames")?.as_slice() {
        // Not cut to a smaller `usize`: a frame past its range would name another one.
        [first, end] => match (frame(first), frame(end)) {
            (Some(first), Some(end)) if first < end => Ok(first..end),
            _ => damage("the Stay's frames do not rise"),
        },
        _ => damage("the Stay's localFrames is not two frames"),
    }
}

/// How a scene meets itself where the arrangement wraps onto it. A clean loop, whose jump from the last frame to the
/// first is no larger than its largest inner step, stays as it is. Otherwise the two edges fade into each other. A
/// scene too short for the fade also stays as it is.
fn seam(clip: &Clip) -> Join {
    let (samples, frames) = (clip.samples(), clip.frames());
    let step = |channel: usize, from: usize, to: usize| {
        (i32::from(samples[to * CHANNELS + channel])
            - i32::from(samples[from * CHANNELS + channel]))
        .abs()
    };
    let inner = (0..CHANNELS).flat_map(|channel| (1..frames).map(move |at| (channel, at)));
    let inner = inner
        .map(|(channel, at)| step(channel, at - 1, at))
        .max()
        .unwrap_or(0);
    let jump = (0..CHANNELS)
        .map(|channel| step(channel, frames - 1, 0))
        .max()
        .unwrap_or(0);
    if jump <= inner || frames < 2 * SEAM_FRAMES {
        return Join {
            clip: Clip::new(Arc::from([])),
            leave_at: frames,
            enter_at: 0,
        };
    }
    let end = SEAM_FRAMES as i64 - 1;
    let tail = &samples[(frames - SEAM_FRAMES) * CHANNELS..];
    let faded = (0..SEAM_FRAMES * CHANNELS).map(|at| {
        let along = (at / CHANNELS) as i64;
        let mixed = i64::from(tail[at]) * (end - along) + i64::from(samples[at]) * along;
        // Half away from zero, as the exporter rounds; between two samples, so it fits.
        (mixed.signum() * ((mixed.abs() + end / 2) / end)) as i16
    });
    Join {
        clip: Clip::new(faded.collect()),
        leave_at: frames - SEAM_FRAMES,
        enter_at: SEAM_FRAMES,
    }
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;

    fn clip(frames: i32, sample: impl Fn(i32) -> [i32; 2]) -> Clip {
        Clip::new(
            (0..frames)
                .flat_map(|at| sample(at).map(|value| value as i16))
                .collect(),
        )
    }

    /// The digest is the Python reference's for the same scene.
    #[test]
    fn a_scene_whose_loop_jumps_fades_into_itself() {
        let join = seam(&clip(1500, |at| [at * 20 - 9000, 7000 - at * 11]));
        assert_eq!(
            (join.leave_at, join.enter_at, join.clip.frames()),
            (1020, 480, 480)
        );
        let bytes: Vec<u8> = join
            .clip
            .samples()
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let digest: String = Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(
            digest,
            "167574ebcd7510b61f8b6f8c25f5ea957f7bb3b1e6e64c5c0667c1130c227de9"
        );
    }

    #[test]
    fn a_clean_or_very_short_loop_meets_itself_as_it_is() {
        let clean = seam(&clip(1500, |at| [at % 100 * 50, -(at % 50) * 30]));
        assert_eq!(
            (clean.leave_at, clean.enter_at, clean.clip.frames()),
            (1500, 0, 0)
        );
        let short = seam(&clip(959, |at| [at * 20 - 9000, 7000 - at * 11]));
        assert_eq!(
            (short.leave_at, short.enter_at, short.clip.frames()),
            (959, 0, 0)
        );
    }
}
