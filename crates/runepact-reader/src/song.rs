//! A checked song: its scenes, the joins between them, optional multi-stem layers, and what to play for each step.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use runepact_core::ArtistPact;
use serde_json::Value;

use crate::rules::{
    ParsedStemSpec, alternates as alternates_of, endpoint, field, list, object, text, whole,
};
use crate::seam::{SEAM_FRAMES, Seam, SeamScan};
use crate::{Checked, damage};

/// Frames per second of every song.
pub const RATE: u32 = 48_000;
/// Every primary song clip is stereo.
pub const CHANNELS: usize = 2;

/// Stored audio codec of an archive member.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AudioCodec {
    /// Uncompressed 16-bit PCM WAV (format version 2).
    Wav,
    /// Lossless 16-bit FLAC (format version 3).
    Flac,
    /// Quite OK Audio (~3.2 bits/sample LMS ADPCM, format version 3 with `"qoa-stems-v1"`).
    Qoa,
}

impl AudioCodec {
    /// Canonical lowercase codec name as written in `manifest.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            AudioCodec::Wav => "wav",
            AudioCodec::Flac => "flac",
            AudioCodec::Qoa => "qoa",
        }
    }
}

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

    /// Copies up to `out_interleaved.len() / CHANNELS` stereo frames starting at `start_frame`
    /// into `out_interleaved` as normalized `f32` samples (`sample as f32 / 32768.0`), returning
    /// the number of stereo frames written.
    pub fn read_frames_f32(&self, start_frame: u64, out_interleaved: &mut [f32]) -> usize {
        let total = self.frames() as u64;
        if start_frame >= total {
            return 0;
        }
        let avail = (total - start_frame) as usize;
        let count = avail.min(out_interleaved.len() / CHANNELS);
        let src_start = (start_frame as usize) * CHANNELS;
        let src = &self.0[src_start..src_start + count * CHANNELS];
        for (dst, &sample) in out_interleaved[..count * CHANNELS].iter_mut().zip(src) {
            *dst = f32::from(sample) * (1.0 / 32_768.0);
        }
        count
    }
}

/// One discrete named and routed audio stem layer within a [`Scene`] or [`Join`] (`"multi-stem-v1"`).
#[derive(Clone, Debug, PartialEq)]
pub struct StemLayer {
    /// Stable stem identifier within the scene or join (such as `"drums"` or `"ambience"`).
    pub id: String,
    /// Musical role (such as `"drums"`, `"bass"`, `"melody"`, `"ambience"`).
    pub role: String,
    /// Manifest asset identifier backing this stem.
    pub asset_id: String,
    /// Stored audio codec (`Flac`, `Qoa`, or `Wav`).
    pub codec: AudioCodec,
    /// Native channel count stored in the archive (`1` or `2`).
    pub channels: u8,
    /// Optional target mixer or 3D spatial bus identifier.
    pub bus: Option<String>,
    /// Optional ducking group identifier.
    pub ducking_group: Option<String>,
    /// Default trim gain in decibels (`-96.0..=24.0`).
    pub gain_db: f64,
    /// Whether this stem starts muted until enabled by the host game engine.
    pub muted_by_default: bool,
    /// Decoded stereo audio clip synchronized frame-for-frame with the parent scene or join.
    pub clip: Clip,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ParsedSceneMeta {
    pub tags: Vec<String>,
    pub energy: Option<f64>,
    pub valence: Option<f64>,
    pub beat_frames: Vec<usize>,
    pub pickup_frames: usize,
    pub tail_frames: usize,
    pub stems: Vec<StemLayer>,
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
    pub(crate) meta: ParsedSceneMeta,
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

    /// Discrete audio stem layers when `"multi-stem-v1"` is declared on the song.
    pub fn stems(&self) -> &[StemLayer] {
        &self.meta.stems
    }

    /// Finds a stem layer by exact `id`, or by `role` if no `id` matches.
    pub fn stem(&self, id_or_role: &str) -> Option<&StemLayer> {
        self.meta
            .stems
            .iter()
            .find(|s| s.id == id_or_role)
            .or_else(|| self.meta.stems.iter().find(|s| s.role == id_or_role))
    }
}

/// One end of a join: a scene by its place in [`Song::scenes`], or silence.
pub type Edge = Option<usize>;

/// What plays between two scenes. It replaces the end of one and the start of the other.
#[derive(Clone, Debug, PartialEq)]
pub struct Join {
    /// The join's own audio. Empty where a clean loop meets itself.
    pub clip: Clip,
    /// The frame the outgoing scene stops at.
    pub leave_at: usize,
    /// The frame the incoming scene starts at.
    pub enter_at: usize,
    pub(crate) stems: Vec<StemLayer>,
}

impl Join {
    /// Discrete audio stem layers for this join when `"multi-stem-v1"` provides transition stems.
    pub fn stems(&self) -> &[StemLayer] {
        &self.stems
    }

    /// Finds a join stem layer by exact `id`, or by `role` if no `id` matches.
    pub fn stem(&self, id_or_role: &str) -> Option<&StemLayer> {
        self.stems
            .iter()
            .find(|s| s.id == id_or_role)
            .or_else(|| self.stems.iter().find(|s| s.role == id_or_role))
    }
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

pub(crate) struct DecodedAsset {
    pub clip: Clip,
    pub codec: AudioCodec,
    pub channels: u8,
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
    pub(crate) joins: BTreeMap<(Edge, Edge), Join>,
    /// The other joins of a way, where it has several.
    pub(crate) alternates: BTreeMap<(Edge, Edge), Vec<Join>>,
    pub(crate) multi_stem: bool,
    pub(crate) qoa_stems: bool,
    pub(crate) pact: ArtistPact,
}

impl Song {
    /// What the artist lets others do with the song: speak over it, process it, steer it, change its harmony. A player
    /// that offers such things asks here first. Only a song of protocol 1 can say it; for any other all is allowed.
    pub fn pact(&self) -> &ArtistPact {
        &self.pact
    }

    /// Returns `true` when the song declares `"multi-stem-v1"`.
    pub fn has_multi_stem(&self) -> bool {
        self.multi_stem
    }

    /// Returns `true` when the song declares `"qoa-stems-v1"`.
    pub fn has_qoa_stems(&self) -> bool {
        self.qoa_stems
    }

    /// Indices in [`Song::scenes`] of every scene carrying `tag`.
    pub fn scenes_with_tag(&self, tag: &str) -> Vec<usize> {
        self.scenes
            .iter()
            .enumerate()
            .filter_map(|(idx, scene)| scene.tags().iter().any(|t| t == tag).then_some(idx))
            .collect()
    }

    /// The join between two edges, when the song has one. A scene meets itself only where the arrangement wraps.
    /// It is the first one where the song has several; [`Song::alternates`] has the others.
    pub fn join(&self, from: Edge, to: Edge) -> Option<&Join> {
        self.joins.get(&(from, to))
    }

    /// The other joins between two edges, in the song's order; mostly there are none. Each time the way is taken, a
    /// player may play [`Song::join`] or any of these. They may leave and enter the scenes at frames of their own.
    pub fn alternates(&self, from: Edge, to: Edge) -> &[Join] {
        self.alternates.get(&(from, to)).map_or(&[], Vec::as_slice)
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

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build(
        manifest: &Value,
        format_version: u8,
        assets: &BTreeMap<String, DecodedAsset>,
        scene_stems: &BTreeMap<String, Vec<ParsedStemSpec>>,
        join_stems: &BTreeMap<(Option<String>, Option<String>), Vec<ParsedStemSpec>>,
        multi_stem: bool,
        qoa_stems: bool,
        most: Option<u64>,
    ) -> Checked<Song> {
        let (song, edits) = (field(manifest, "song")?, field(manifest, "edits")?);
        let clip = |asset: &str| match assets.get(asset) {
            Some(found) => Ok(found.clip.clone()),
            None => damage(format!("{asset} is not one of the song's assets")),
        };
        let build_stems = |specs: Option<&Vec<ParsedStemSpec>>| -> Checked<Vec<StemLayer>> {
            let Some(specs) = specs else {
                return Ok(Vec::new());
            };
            let mut layers = Vec::with_capacity(specs.len());
            for spec in specs {
                let Some(found) = assets.get(&spec.asset_id) else {
                    return damage(format!("{} is not one of the song's assets", spec.asset_id));
                };
                layers.push(StemLayer {
                    id: spec.id.clone(),
                    role: spec.role.clone(),
                    asset_id: spec.asset_id.clone(),
                    codec: found.codec,
                    channels: found.channels,
                    bus: spec.bus.clone(),
                    ducking_group: spec.ducking_group.clone(),
                    gain_db: spec.gain_db,
                    muted_by_default: spec.muted_by_default,
                    clip: found.clip.clone(),
                });
            }
            Ok(layers)
        };

        let mut scenes = Vec::new();
        for (id, scene) in object(song, "scenes")? {
            let clip = clip(text(scene, "asset")?)?;
            let mut meta = parse_scene_meta(scene, clip.frames());
            meta.stems = build_stems(scene_stems.get(id))?;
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

        let (mut joins, mut alternates) = (BTreeMap::new(), BTreeMap::new());
        for row in list(edits, "treatments")? {
            let raw_from = endpoint(field(row, "from")?)?;
            let raw_to = endpoint(field(row, "to")?)?;
            let key = (
                raw_from.map(place).transpose()?,
                raw_to.map(place).transpose()?,
            );
            let stem_key = (raw_from.map(str::to_owned), raw_to.map(str::to_owned));
            let at =
                |trim: &str, end: usize| match list(row, trim)?.get(end).and_then(Value::as_u64) {
                    Some(frame) => Ok(frame as usize),
                    None => damage(format!("{trim} is not two frames")),
                };
            let join = Join {
                clip: clip(text(row, "overlapAsset")?)?,
                leave_at: at("sourceTrim", 0)?,
                enter_at: at("destinationTrim", 1)?,
                stems: build_stems(join_stems.get(&stem_key))?,
            };
            let others = alternates_of(row)?.into_iter().map(|asset| {
                Ok(Join {
                    clip: clip(asset)?,
                    leave_at: join.leave_at,
                    enter_at: join.enter_at,
                    stems: Vec::new(),
                })
            });
            let others = others.collect::<Checked<Vec<_>>>()?;
            if !others.is_empty() {
                alternates.insert(key, others);
            }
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
            alternates,
            multi_stem,
            qoa_stems,
            pact: ArtistPact::default(),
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

pub(crate) fn frame_usize(value: &Value) -> Option<usize> {
    usize::try_from(value.as_u64()?).ok()
}

pub(crate) fn parse_scene_meta(scene: &Value, max_frames: usize) -> ParsedSceneMeta {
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
                .filter_map(frame_usize)
                .filter(|&f| f <= max_frames)
                .collect();
            frames.sort_unstable();
            frames.dedup();
            frames
        })
        .unwrap_or_default();
    let pickup_frames = scene
        .get("pickupFrames")
        .and_then(frame_usize)
        .unwrap_or(0)
        .min(max_frames);
    let tail_frames = scene
        .get("tailFrames")
        .and_then(frame_usize)
        .unwrap_or(0)
        .min(max_frames);
    ParsedSceneMeta {
        tags,
        energy: unit("energy"),
        valence: unit("valence"),
        beat_frames,
        pickup_frames,
        tail_frames,
        stems: Vec::new(),
    }
}

pub(crate) fn stay_frames(stay: &Value) -> Checked<Range<usize>> {
    match list(stay, "localFrames")?.as_slice() {
        // Not cut to a smaller `usize`: a frame past its range would name another one.
        [first, end] => match (frame_usize(first), frame_usize(end)) {
            (Some(first), Some(end)) if first < end => Ok(first..end),
            _ => damage("the Stay's frames do not rise"),
        },
        _ => damage("the Stay's localFrames is not two frames"),
    }
}

/// How a scene of this sound meets itself: [`SeamScan`]'s answer as a [`Join`].
pub(crate) fn seam(clip: &Clip) -> Join {
    let frames = clip.frames();
    let mut scan = SeamScan::new(frames);
    scan.add(clip.samples().as_chunks::<CHANNELS>().0);
    let (faded, leave_at, enter_at) = match scan.finish() {
        Some(Seam::Fade(faded)) => (
            Arc::from(faded.as_flattened()),
            frames - SEAM_FRAMES,
            SEAM_FRAMES,
        ),
        _ => (Arc::from([]), frames, 0),
    };
    Join {
        clip: Clip::new(faded),
        leave_at,
        enter_at,
        stems: Vec::new(),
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
