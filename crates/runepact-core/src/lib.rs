//! `runepact-core`: `#![no_std]` Layer-1 musical ontology and Layer-2 realization ladders
//! for the Runepact 1.0 open interactive music protocol.
//!
//! Layer 1 represents musical time, meter, harmony, acoustic occupancy, ensemble roles,
//! expressive axes, directed form hypergraphs, and the artist's constitutional pact in pure
//! rational musical ticks—with zero hardcoded sample rates, codec block sizes, or vendor
//! model names.
//!
//! Layer 2 expresses ordered [`RealizationSpec`] ladders from real-time and ahead-of-time
//! generative conditioning down to symbolic scores, baked audio bindings, and zero-byte
//! parametric joins.
#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

extern crate alloc;

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// Normative Runepact open protocol version string.
pub const RUNEPACT_PROTOCOL_VERSION: &str = "1.0.0";

/// Canonical ticks-per-quarter-note resolution (`960` PPQ).
pub const DEFAULT_TICKS_PER_QUARTER: u32 = 960;

/// Reserved boundary node sentinel representing silence at entrances and exits.
pub const SILENCE_NODE_ID: &str = "SILENCE";

/// Required chunk frame alignment (`4096` frames) scoped strictly to `flac` baked-audio assets.
pub const FLAC_CHUNK_ALIGNMENT_FRAMES: u64 = 4096;

/// Canonical 4-bus stem role order (`drums`, `bass`, `harmony`, `vocals`).
pub const CANONICAL_STEM_ROLE_NAMES: [&str; 4] = ["drums", "bass", "harmony", "vocals"];

/// Converts rational musical ticks to hardware PCM sample frames using exact 128-bit integer math.
///
/// `frames = round(ticks * sample_rate_hz * 60_000 / (ticks_per_quarter * milli_bpm))`
#[must_use]
pub fn ticks_to_frames(
    ticks: u64,
    ticks_per_quarter: u32,
    milli_bpm: u32,
    sample_rate_hz: u32,
) -> u64 {
    if ticks == 0 || ticks_per_quarter == 0 || milli_bpm == 0 || sample_rate_hz == 0 {
        return 0;
    }
    let num = u128::from(ticks) * u128::from(sample_rate_hz) * 60_000u128;
    let den = u128::from(ticks_per_quarter) * u128::from(milli_bpm);
    ((num + (den / 2)) / den) as u64
}

/// Converts hardware PCM sample frames to rational musical ticks using exact 128-bit integer math.
#[must_use]
pub fn frames_to_ticks(
    frames: u64,
    ticks_per_quarter: u32,
    milli_bpm: u32,
    sample_rate_hz: u32,
) -> u64 {
    if frames == 0 || ticks_per_quarter == 0 || milli_bpm == 0 || sample_rate_hz == 0 {
        return 0;
    }
    let num = u128::from(frames) * u128::from(ticks_per_quarter) * u128::from(milli_bpm);
    let den = u128::from(sample_rate_hz) * 60_000u128;
    ((num + (den / 2)) / den) as u64
}

/// Half-open `[start_tick, end_tick)` musical tick interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TickSpan {
    /// Inclusive start tick.
    pub start_tick: u64,
    /// Exclusive end tick (`> start_tick` for non-empty spans).
    pub end_tick: u64,
}

impl TickSpan {
    /// Duration of the span in ticks (`0` if `end_tick <= start_tick`).
    #[must_use]
    pub const fn len_ticks(self) -> u64 {
        self.end_tick.saturating_sub(self.start_tick)
    }

    /// Returns `true` when `tick` lies inside `[start_tick, end_tick)`.
    #[must_use]
    pub const fn contains(self, tick: u64) -> bool {
        tick >= self.start_tick && tick < self.end_tick
    }
}

/// Time-signature meter with optional additive beat groupings (e.g. `[2, 2, 3]` for `7/8`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeterSpec {
    /// Beats per bar (`>= 1`).
    pub numerator: u8,
    /// Power-of-two beat unit denominator (`1`, `2`, `4`, `8`, `16`, `32`).
    pub denominator: u8,
    /// Optional additive subdivision groupings summing to `numerator`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groupings: Vec<u8>,
}

impl MeterSpec {
    /// Standard `4/4` common time.
    #[must_use]
    pub fn common_time() -> Self {
        Self {
            numerator: 4,
            denominator: 4,
            groupings: Vec::new(),
        }
    }

    /// Ticks per bar at the given `ticks_per_quarter`.
    #[must_use]
    pub fn bar_ticks(&self, ticks_per_quarter: u32) -> u64 {
        if self.denominator == 0 {
            return 0;
        }
        (u64::from(self.numerator) * u64::from(ticks_per_quarter) * 4) / u64::from(self.denominator)
    }
}

/// Single control point in a piecewise-linear tempo curve.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TempoPoint {
    /// Tick offset of this control point.
    pub tick: u64,
    /// Tempo in milli-BPM (`120_000` = `120.000` BPM).
    pub milli_bpm: u32,
}

/// Continuous rational tempo curve.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum TempoCurve {
    /// Constant tempo in milli-BPM.
    #[serde(rename_all = "camelCase")]
    Constant {
        /// Tempo in milli-BPM (`1_000..=999_000`).
        milli_bpm: u32,
    },
    /// Piecewise-linear ramp across sorted tick points.
    #[serde(rename_all = "camelCase")]
    PiecewiseLinear {
        /// Non-empty monotonically non-decreasing tick control points.
        points: Vec<TempoPoint>,
    },
}

/// Pitch tuning lattice supporting 12-TET and microtonal cent tables.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum TuningSpec {
    /// 12-tone equal temperament anchored at `reference_hz` (canonical `440.0` Hz).
    #[serde(rename = "equal-12", rename_all = "camelCase")]
    Equal12 {
        /// A4 reference frequency in Hz.
        reference_hz: f64,
    },
    /// Microtonal / Scala cent offsets per octave degree relative to root.
    #[serde(rename_all = "camelCase")]
    CentTable {
        /// Reference frequency in Hz.
        reference_hz: f64,
        /// Monotonic cent offsets in `(0.0, 1200.0]`.
        degree_cents: Vec<f64>,
    },
}

impl Default for TuningSpec {
    fn default() -> Self {
        Self::Equal12 {
            reference_hz: 440.0,
        }
    }
}

/// Tonal center and pitch-class scale mask.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TonalCenter {
    /// Root pitch class (`0..12` in 12-TET, or `< degree_count` in microtonal tunings).
    pub root_pitch_class: u8,
    /// Bitmask of active scale degrees (`2741` = major / Ionian rotations).
    pub scale_mask: u16,
    /// Human-readable tonal label (e.g. `"D Dorian"`).
    pub label: String,
}

/// Chord span along the Layer-1 harmonic timeline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChordEvent {
    /// Inclusive start tick within the node.
    pub start_tick: u64,
    /// Exclusive end tick within the node (`> start_tick`).
    pub end_tick: u64,
    /// Chord root pitch class.
    pub root_pitch_class: u8,
    /// Bass / inversion pitch class.
    pub bass_pitch_class: u8,
    /// Interval bitmask above `root_pitch_class`.
    pub interval_mask: u32,
    /// Canonical chord symbol (e.g. `"Dm9"`, `"G13sus4"`).
    pub symbol: String,
    /// Normalized harmonic tension `[0.0, 1.0]`.
    #[serde(default)]
    pub function_tension: f32,
}

/// Pitch, tuning, tonal center, and chord progression timeline for a musical node.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarmonicMap {
    /// Pitch tuning lattice.
    #[serde(default)]
    pub tuning: TuningSpec,
    /// Optional primary tonal center.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tonal_center: Option<TonalCenter>,
    /// Ordered chord events spanning the node.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chord_timeline: Vec<ChordEvent>,
}

/// Pre-computed tick-indexed acoustic occupancy and drum transient grid.
///
/// Enables beat-synchronous overlays and rhythm replacement charms to plan phrases and
/// transient alignment bars in advance without real-time FFT onset detection.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OccupancyWindows {
    /// `[start_tick, end_tick]` intervals where lead or backing vocals occupy the midrange.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vocal_windows: Vec<[u64; 2]>,
    /// `[start_tick, end_tick]` intervals where sub-bass energy occupies `< 110 Hz`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sub_bass_windows: Vec<[u64; 2]>,
    /// Combined drum transient onset ticks across the node.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drum_transient_ticks: Vec<u64>,
    /// Kick-band transient ticks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kick_ticks: Vec<u64>,
    /// Snare/clap-band transient ticks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snare_ticks: Vec<u64>,
    /// Hi-hat/cymbal transient ticks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hat_ticks: Vec<u64>,
}

impl OccupancyWindows {
    /// Returns `true` when `tick` falls inside any `[start, end)` vocal window.
    #[must_use]
    pub fn is_vocal_occupied(&self, tick: u64) -> bool {
        self.vocal_windows
            .iter()
            .any(|&[start, end]| tick >= start && tick < end)
    }

    /// Finds the earliest vocal-free span of at least `min_span_ticks` in `[from_tick, node_length_ticks)`.
    #[must_use]
    pub fn next_vocal_free_window(
        &self,
        from_tick: u64,
        min_span_ticks: u64,
        node_length_ticks: u64,
    ) -> Option<TickSpan> {
        if from_tick >= node_length_ticks || node_length_ticks - from_tick < min_span_ticks {
            return None;
        }
        let mut cursor = from_tick;
        let mut sorted = self.vocal_windows.clone();
        sorted.sort_unstable_by_key(|w| w[0]);
        for [start, end] in sorted {
            if end <= cursor {
                continue;
            }
            if start > cursor {
                let gap_end = start.min(node_length_ticks);
                if gap_end.saturating_sub(cursor) >= min_span_ticks {
                    return Some(TickSpan {
                        start_tick: cursor,
                        end_tick: gap_end,
                    });
                }
            }
            cursor = cursor.max(end);
            if cursor >= node_length_ticks {
                return None;
            }
        }
        if node_length_ticks.saturating_sub(cursor) >= min_span_ticks {
            Some(TickSpan {
                start_tick: cursor,
                end_tick: node_length_ticks,
            })
        } else {
            None
        }
    }
}

/// Extensible functional ensemble role identifier.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RoleId {
    /// Percussion and drum kit role (`"drums"`).
    Drums,
    /// Low-end bass role (`"bass"`).
    Bass,
    /// Chords, pads, keys, or rhythm guitar (`"harmony"`).
    Harmony,
    /// Instrumental lead melody (`"lead"`).
    Lead,
    /// Sung or spoken vocal role (`"vocals"`).
    Vocals,
    /// Texture, room, or environmental bed (`"ambience"`).
    Ambience,
    /// Risers, impacts, and transition effects (`"fx"`).
    Fx,
    /// Work-defined custom role (`"custom:<name>"`).
    Custom(String),
}

impl RoleId {
    /// Canonical wire string representation.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Drums => "drums",
            Self::Bass => "bass",
            Self::Harmony => "harmony",
            Self::Lead => "lead",
            Self::Vocals => "vocals",
            Self::Ambience => "ambience",
            Self::Fx => "fx",
            Self::Custom(s) => s.as_str(),
        }
    }

    /// Parses a wire role string into a [`RoleId`].
    pub fn parse(raw: &str) -> Result<Self, &'static str> {
        match raw {
            "drums" => Ok(Self::Drums),
            "bass" => Ok(Self::Bass),
            "harmony" => Ok(Self::Harmony),
            "lead" => Ok(Self::Lead),
            "vocals" => Ok(Self::Vocals),
            "ambience" => Ok(Self::Ambience),
            "fx" => Ok(Self::Fx),
            other if other.starts_with("custom:") && other.len() > "custom:".len() => {
                Ok(Self::Custom(other.to_string()))
            }
            _ => Err("role must be a canonical role or 'custom:<name>'"),
        }
    }
}

impl Serialize for RoleId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for RoleId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Optional normalized 3D spatial placement hint for a role bus.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpatialHint {
    /// Horizontal azimuth in degrees (`-180.0..=180.0`, `0.0` = front center).
    pub azimuth_deg: f32,
    /// Vertical elevation in degrees (`-90.0..=90.0`).
    pub elevation_deg: f32,
    /// Width / diffuseness in `[0.0, 1.0]`.
    pub spread: f32,
}

/// Continuous normalized `[0.0, 1.0]` perceptual expression axes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpressionAxes {
    /// Perceptual intensity / drive `[0.0, 1.0]`.
    pub energy: f32,
    /// Event / rhythmic / textural density `[0.0, 1.0]`.
    pub density: f32,
    /// Harmonic and rhythmic suspense `[0.0, 1.0]`.
    pub tension: f32,
    /// Spectral tilt / timbral warmth `[0.0, 1.0]`.
    pub warmth: f32,
    /// Optional work-defined axes (`"custom:<name>"` -> `[0.0, 1.0]`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom: BTreeMap<String, f32>,
}

impl Default for ExpressionAxes {
    fn default() -> Self {
        Self {
            energy: 0.5,
            density: 0.5,
            tension: 0.25,
            warmth: 0.5,
            custom: BTreeMap::new(),
        }
    }
}

/// Artist constitutional envelope governing downstream steering, stem replacement, and overlays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistPact {
    /// Roles that must never be muted or replaced by downstream modifiers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locked_roles: Vec<RoleId>,
    /// Whether pitch and harmonic transposition / re-harmonization are forbidden.
    #[serde(default)]
    pub locked_harmony: bool,
    /// Whether interactive graph traversal steering is permitted.
    #[serde(default = "default_true")]
    pub allow_traversal_steering: bool,
    /// Roles explicitly eligible for downstream replacement (e.g. `[RoleId::Drums]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_role_replacement: Vec<RoleId>,
    /// Whether spoken or musical overlay audio may mix above vocal-free windows.
    #[serde(default = "default_true")]
    pub allow_overlay_audio: bool,
    /// Whether downstream master-bus DSP processing is permitted.
    #[serde(default = "default_true")]
    pub allow_master_processing: bool,
    /// Scopes where generative realization rungs may synthesize new material (e.g. `"edges"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_generative_realization: Vec<String>,
}

const fn default_true() -> bool {
    true
}

impl Default for ArtistPact {
    fn default() -> Self {
        Self {
            locked_roles: Vec::new(),
            locked_harmony: false,
            allow_traversal_steering: true,
            allow_role_replacement: Vec::new(),
            allow_overlay_audio: true,
            allow_master_processing: true,
            allow_generative_realization: Vec::new(),
        }
    }
}

/// Non-blocking provenance and authorship lineage metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvenanceRecord {
    /// Human composers, producers, or performers credited on the work.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub human_authors: Vec<String>,
    /// Abstract tool or generator lineage identifiers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generator_lineage: Vec<String>,
    /// Optional hex SHA-256 digest of the canonical Layer-1 musical graph.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_sha256: Option<String>,
}

/// Tick-indexed normalized `[0.0, 1.0]` contour point for generative conditioning.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContourPoint {
    /// Tick offset within `target_span_ticks`.
    pub tick: u64,
    /// Target normalized value `[0.0, 1.0]`.
    pub value: f32,
}

/// Boundary anchor reference into an adjacent source or destination node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnchorSlice {
    /// Node identifier referenced as musical context.
    pub node_id: String,
    /// Musical duration of the boundary context window in ticks.
    pub span_ticks: u64,
}

/// Model-agnostic Layer-2 musical boundary-value conditioning packet.
///
/// Contains zero vendor or neural-model identifiers; vendor-specific hints live strictly
/// inside the sibling `vendor` map on [`RealizationSpec`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MusicalConditioningPacket {
    /// Duration to materialize in rational ticks (`>= 1`).
    pub target_span_ticks: u64,
    /// Active ensemble roles requested for this span.
    pub roles: Vec<RoleId>,
    /// Ensemble roles explicitly excluded from generation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbidden_roles: Vec<RoleId>,
    /// Optional symbolic reference to a chord slice (e.g. `"edge:A->B"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harmonic_slice_ref: Option<String>,
    /// Energy envelope across `[0, target_span_ticks]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub energy_contour: Vec<ContourPoint>,
    /// Preceding musical tail context when bridging out of a source node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail_anchor: Option<AnchorSlice>,
    /// Succeeding musical head context when bridging into a target node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_anchor: Option<AnchorSlice>,
    /// Musical gesture tags (e.g. `"drum-fill"`, `"rising-filter"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub intent_tags: Vec<String>,
    /// Optional seed for reproducible realizations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub determinism_seed: Option<u64>,
}

/// Symbolic score note event in rational ticks with microtonal pitch-bend support.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolicNote {
    /// Note-on tick within the span.
    pub start_tick: u64,
    /// Duration in ticks (`>= 1`).
    pub duration_ticks: u64,
    /// Scale/MIDI pitch index (`0..=127`).
    pub pitch: u8,
    /// Microtonal pitch offset in cents (`0.0` for standard equal temperament).
    #[serde(default)]
    pub detune_cents: f32,
    /// Normalized note velocity `[0.0, 1.0]`.
    pub velocity: f32,
    /// Voice / MPE channel (`0..16`).
    #[serde(default)]
    pub channel: u8,
}

/// Bus layout of a `BakedAudio` realization rung.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BusLayout {
    /// Single mastered stereo rail.
    StereoMaster,
    /// Discrete role-tagged stem rails (`drums`, `bass`, `harmony`, `vocals`, ...).
    RoleBuses,
}

/// Audio codec identifier scoped strictly to Layer-2 [`BakedAudioAsset`] bindings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioCodec {
    /// Free Lossless Audio Codec (`4096`-frame chunk alignment applies).
    Flac,
    /// Opus lossy low-latency audio.
    Opus,
    /// Quite OK Audio (`qoa`).
    Qoa,
    /// Uncompressed PCM WAV.
    Wav,
    /// Forward-compatible custom codec identifier.
    Custom(String),
}

impl AudioCodec {
    /// Wire codec name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Flac => "flac",
            Self::Opus => "opus",
            Self::Qoa => "qoa",
            Self::Wav => "wav",
            Self::Custom(s) => s.as_str(),
        }
    }
}

impl Serialize for AudioCodec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for AudioCodec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(match s.as_str() {
            "flac" => Self::Flac,
            "opus" => Self::Opus,
            "qoa" => Self::Qoa,
            "wav" => Self::Wav,
            _ => Self::Custom(s),
        })
    }
}

/// Physical baked-audio slice binding inside a Layer-2 `BakedAudio` rung.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BakedAudioAsset {
    /// Stable asset identifier within the work.
    pub asset_id: String,
    /// Relative container path or URI (e.g. `"audio/node_a_drums.flac"`).
    pub uri: String,
    /// Codec of this asset.
    pub codec: AudioCodec,
    /// Ensemble role carried by this stem (`None` for a `StereoMaster` mix).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<RoleId>,
    /// Optional spatial placement hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spatial: Option<SpatialHint>,
    /// First sample offset inside a shared container stream (`% 4096 == 0` required only for `flac`).
    #[serde(default)]
    pub first_sample: u64,
    /// Local de-click / pre-roll trim frames isolated to this baked asset.
    #[serde(default)]
    pub trim_start_frames: u64,
    /// Playable PCM frame count (`>= 1`).
    pub frame_count: u64,
    /// Hex SHA-256 digest of the encoded asset bytes.
    pub sha256: String,
    /// Optional progressive 1-MiB chunk SHA-256 digests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chunk_sha256: Vec<String>,
}

/// Crossfade envelope law for zero-byte `ParametricJoin` rungs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JoinCurve {
    /// Constant-power quarter-sine/cosine crossfade.
    EqualPower,
    /// Linear amplitude ramp.
    Linear,
    /// Zero-overlap beat-aligned cut.
    HardCut,
}

/// Ordered Layer-2 realization ladder specification (highest capability to universal fallback).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RealizationSpec {
    /// Rung 1: Live causal real-time generator driven by the conditioning bus.
    #[serde(rename_all = "camelCase")]
    RealtimeGenerative {
        /// Conditioning streams subscribed to by this generator.
        conditioning_bus: Vec<String>,
        /// Maximum tolerated block latency in milliseconds.
        max_block_latency_ms: u32,
        /// Optional isolated vendor `SysEx` metadata (`<reverse-dns>` -> JSON).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        vendor: BTreeMap<String, Value>,
    },
    /// Rung 2: Ahead-of-time generative span materialized before `cutoffTick`.
    #[serde(rename_all = "camelCase")]
    AotGenerative {
        /// Recommended lookahead lead time in bars (`>= 1`).
        lead_time_bars: u32,
        /// Model-agnostic musical boundary-value conditioning packet.
        conditioning: MusicalConditioningPacket,
        /// Optional isolated vendor `SysEx` metadata (`<reverse-dns>` -> JSON).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        vendor: BTreeMap<String, Value>,
    },
    /// Rung 3: Rational-tick symbolic note events + abstract patch family.
    #[serde(rename_all = "camelCase")]
    SymbolicScore {
        /// General instrument patch family (e.g. `"warm-analog-pad"`, `"808-kit"`).
        patch_family: String,
        /// Note events within the span.
        notes: Vec<SymbolicNote>,
        /// Optional isolated vendor `SysEx` metadata.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        vendor: BTreeMap<String, Value>,
    },
    /// Rung 4: Pre-rendered baked audio slices with codec-scoped frame geometry.
    #[serde(rename_all = "camelCase")]
    BakedAudio {
        /// Stereo master vs. role-tagged stem layout.
        bus_layout: BusLayout,
        /// Encoded PCM sample rate in Hz (`> 0`).
        sample_rate_hz: u32,
        /// Non-empty asset bindings.
        assets: Vec<BakedAudioAsset>,
    },
    /// Rung 5: Zero-byte beat-aligned parametric cut or crossfade.
    #[serde(rename_all = "camelCase")]
    ParametricJoin {
        /// Crossfade envelope law.
        curve: JoinCurve,
        /// Overlap duration in rational musical ticks (`0` for `HardCut`).
        overlap_ticks: u64,
    },
}

impl RealizationSpec {
    /// Returns `true` if this rung requires no generative runtime (`BakedAudio` or `ParametricJoin`).
    #[must_use]
    pub const fn is_baseline_audio_or_join(&self) -> bool {
        matches!(self, Self::BakedAudio { .. } | Self::ParametricJoin { .. })
    }

    /// Returns `true` if this rung contains zero baked PCM assets (`seed`-compatible).
    #[must_use]
    pub const fn is_seed_compatible(&self) -> bool {
        !matches!(self, Self::BakedAudio { .. })
    }
}

/// Runtime capabilities advertised by a consumer when resolving a [`RealizationSpec`] ladder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsumerCapabilities {
    /// Consumer supports live causal `RealtimeGenerative` synthesis within `max_latency_ms`.
    pub supports_realtime_generative: bool,
    /// Maximum real-time block latency supported by the consumer in ms.
    pub max_realtime_latency_ms: u32,
    /// Consumer supports ahead-of-time `AotGenerative` materialization.
    pub supports_aot_generative: bool,
    /// Consumer has a built-in instrument runtime for `SymbolicScore` rungs.
    pub supports_symbolic_score: bool,
    /// Codecs decodable by this consumer for `BakedAudio` rungs.
    pub supported_codecs: Vec<AudioCodec>,
}

impl ConsumerCapabilities {
    /// Baseline offline audio player supporting `flac`, `opus`, `qoa`, `wav`, and `ParametricJoin`.
    #[must_use]
    pub fn baseline_audio_player() -> Self {
        Self {
            supports_realtime_generative: false,
            max_realtime_latency_ms: 0,
            supports_aot_generative: false,
            supports_symbolic_score: false,
            supported_codecs: alloc::vec![
                AudioCodec::Flac,
                AudioCodec::Opus,
                AudioCodec::Qoa,
                AudioCodec::Wav,
            ],
        }
    }

    /// Pure symbolic/generative consumer with no baked-audio decoder.
    #[must_use]
    pub fn symbolic_only() -> Self {
        Self {
            supports_realtime_generative: false,
            max_realtime_latency_ms: 0,
            supports_aot_generative: false,
            supports_symbolic_score: true,
            supported_codecs: Vec::new(),
        }
    }
}

/// Selects the highest-priority rung in `ladder` supported by `capabilities` starting at `from_rung`.
#[must_use]
pub fn resolve_realization<'a>(
    ladder: &'a [RealizationSpec],
    capabilities: &ConsumerCapabilities,
    from_rung: usize,
) -> Option<(usize, &'a RealizationSpec)> {
    for (idx, rung) in ladder.iter().enumerate().skip(from_rung) {
        let ok = match rung {
            RealizationSpec::RealtimeGenerative {
                max_block_latency_ms,
                ..
            } => {
                capabilities.supports_realtime_generative
                    && *max_block_latency_ms <= capabilities.max_realtime_latency_ms
            }
            RealizationSpec::AotGenerative { .. } => capabilities.supports_aot_generative,
            RealizationSpec::SymbolicScore { .. } => capabilities.supports_symbolic_score,
            RealizationSpec::BakedAudio { assets, .. } => {
                !assets.is_empty()
                    && assets
                        .iter()
                        .all(|a| capabilities.supported_codecs.contains(&a.codec))
            }
            RealizationSpec::ParametricJoin { .. } => true,
        };
        if ok {
            return Some((idx, rung));
        }
    }
    None
}

/// Musical scene / section node in the Layer-1 directed form hypergraph.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormNode {
    /// Unique node identifier (must not equal `"SILENCE"`).
    pub id: String,
    /// Optional human-readable title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Nominal tempo in milli-BPM (`1_000..=999_000`), required even on stereo-baked scenes.
    pub milli_bpm: u32,
    /// Optional continuous tempo curve overriding constant `milli_bpm`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tempo_curve: Option<TempoCurve>,
    /// Time signature meter of this node.
    pub meter: MeterSpec,
    /// Body length in rational musical ticks (`>= 1`).
    pub length_ticks: u64,
    /// Anacrusis / pickup duration before downbeat in ticks.
    #[serde(default)]
    pub pre_entry_ticks: u64,
    /// Ring-out tail duration after exit boundary in ticks (replaces frame-coupled tails).
    #[serde(default)]
    pub post_exit_tail_ticks: u64,
    /// Protective repeat loop span used when an external realization rung is late (`HoldSafeLoop`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safe_loop_span: Option<TickSpan>,
    /// Named cue points within `[0, length_ticks]`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cue_markers: BTreeMap<String, u64>,
    /// Tuning, tonal center, and chord timeline.
    #[serde(default)]
    pub harmonic_map: HarmonicMap,
    /// Vocal, sub-bass, and drum-transient occupancy windows.
    #[serde(default)]
    pub occupancy: OccupancyWindows,
    /// Perceptual `[0.0, 1.0]` expression axes.
    #[serde(default)]
    pub expression: ExpressionAxes,
    /// Prioritized Layer-2 realization ladder for this node.
    pub realizations: Vec<RealizationSpec>,
    /// Forward-compatible optional extension payloads.
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

/// Transition boundary quantization rule on a directed [`FormEdge`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "cueId", rename_all = "kebab-case")]
pub enum EdgeQuantization {
    /// Depart immediately.
    Immediate,
    /// Depart on the next beat boundary.
    Beat,
    /// Depart on the next bar boundary.
    Bar,
    /// Depart at the end of the current musical phrase / node body.
    Phrase,
    /// Depart at a named cue marker on the `from` node.
    Cue(String),
}

/// Directed transition edge (`from` -> `to`, including `"SILENCE"` entrances and exits).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormEdge {
    /// Unique edge identifier.
    pub id: String,
    /// Source node ID or `"SILENCE"`.
    pub from: String,
    /// Destination node ID or `"SILENCE"`.
    pub to: String,
    /// Quantization boundary rule on `from`.
    pub quantization: EdgeQuantization,
    /// Musical overlap duration in rational ticks.
    #[serde(default)]
    pub overlap_ticks: u64,
    /// Prioritized Layer-2 realization ladder for this edge.
    pub realizations: Vec<RealizationSpec>,
    /// Forward-compatible optional extension payloads.
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

/// Top-level Runepact 1.0 interactive musical work document (Layers 1 & 2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunepactWork {
    /// Normative protocol version (`"1.0.0"`).
    pub protocol_version: String,
    /// Stable work identifier.
    pub work_id: String,
    /// Human-readable title.
    pub title: String,
    /// Ticks per quarter note (`960` canonical).
    #[serde(default = "default_tpq")]
    pub ticks_per_quarter: u32,
    /// Initial entry node ID.
    pub entry_node: String,
    /// Optional extensions present in the document (safely ignorable if not in `extensions_required`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions_used: Vec<String>,
    /// Extensions strictly required to play this work (no baseline fallback exists).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions_required: Vec<String>,
    /// Constitutional artist pact governing downstream steering and modification.
    #[serde(default)]
    pub pact: ArtistPact,
    /// Authorship and content provenance record.
    #[serde(default)]
    pub provenance: ProvenanceRecord,
    /// Musical scene / section nodes.
    pub nodes: Vec<FormNode>,
    /// Directed transition edges (`from` -> `to`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<FormEdge>,
    /// Forward-compatible top-level extension fields (never rejected by `verify_reader`).
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

const fn default_tpq() -> u32 {
    DEFAULT_TICKS_PER_QUARTER
}

/// Stable machine-readable validation error codes shared across Rust and Python validators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreErrorCode {
    /// Unsupported major protocol version.
    UnsupportedProtocolVersion,
    /// Consumer lacks an extension listed in `extensionsRequired`.
    UnsupportedRequiredExtension,
    /// Strict writer check: `extensionsRequired` entry missing from `extensionsUsed`.
    RequiredExtensionNotDeclaredInUsed,
    /// Invalid ticks-per-quarter, meter, tempo, or zero-length span.
    InvalidMusicalTime,
    /// Duplicate or reserved `"SILENCE"` node ID, or unknown `entryNode` / edge endpoint.
    InvalidGraphTopology,
    /// Expression axis or tension value outside `[0.0, 1.0]` or non-finite.
    ExpressionOutOfRange,
    /// Invalid chord span or occupancy window (`start >= end` or beyond `lengthTicks`).
    InvalidTimelineWindow,
    /// Empty realization ladder or strict writer ladder missing baseline fallback.
    InvalidRealizationLadder,
    /// `flac` asset violates `firstSample % 4096 == 0`, or invalid SHA-256 / frame count.
    InvalidBakedAudioBinding,
    /// Edge `Cue(id)` references a cue marker absent on `from` node.
    UnknownCueMarker,
}

impl CoreErrorCode {
    /// Stable uppercase identifier for cross-language conformance vectors.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedProtocolVersion => "UNSUPPORTED_PROTOCOL_VERSION",
            Self::UnsupportedRequiredExtension => "UNSUPPORTED_REQUIRED_EXTENSION",
            Self::RequiredExtensionNotDeclaredInUsed => "REQUIRED_EXTENSION_NOT_DECLARED_IN_USED",
            Self::InvalidMusicalTime => "INVALID_MUSICAL_TIME",
            Self::InvalidGraphTopology => "INVALID_GRAPH_TOPOLOGY",
            Self::ExpressionOutOfRange => "EXPRESSION_OUT_OF_RANGE",
            Self::InvalidTimelineWindow => "INVALID_TIMELINE_WINDOW",
            Self::InvalidRealizationLadder => "INVALID_REALIZATION_LADDER",
            Self::InvalidBakedAudioBinding => "INVALID_BAKED_AUDIO_BINDING",
            Self::UnknownCueMarker => "UNKNOWN_CUE_MARKER",
        }
    }
}

/// Validation failure returned by [`verify_reader`] or [`verify_writer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreError {
    /// Machine-readable error code.
    pub code: CoreErrorCode,
    /// Diagnostic explanation.
    pub detail: String,
}

impl CoreError {
    fn new(code: CoreErrorCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.detail)
    }
}

impl core::error::Error for CoreError {}

/// Parses a JSON slice into a [`RunepactWork`] while preserving unknown optional fields.
pub fn parse_work_json(bytes: &[u8]) -> Result<RunepactWork, String> {
    serde_json::from_slice(bytes).map_err(|e| e.to_string())
}

/// Forward-compatible consumer validation (Runepact 1.0 §2 Rule 4).
///
/// - Rejects any extension in `extensions_required` not present in `supported_extensions`.
/// - Silently allows unknown `extensions_used`, unknown top-level/node/edge fields, and
///   arbitrary `vendor` `SysEx` blocks.
/// - Enforces `first_sample % 4096 == 0` **only** on `BakedAudio` assets with `codec == "flac"`.
pub fn verify_reader(work: &RunepactWork, supported_extensions: &[&str]) -> Result<(), CoreError> {
    if !work.protocol_version.starts_with("1.") {
        return Err(CoreError::new(
            CoreErrorCode::UnsupportedProtocolVersion,
            format!("unsupported protocolVersion '{}'", work.protocol_version),
        ));
    }
    for req in &work.extensions_required {
        if !supported_extensions.iter().any(|s| s == req) {
            return Err(CoreError::new(
                CoreErrorCode::UnsupportedRequiredExtension,
                format!("missing required extension '{req}'"),
            ));
        }
    }
    validate_common(work, false)
}

/// Strict producer / author validation (Runepact 1.0 §2 Rule 4).
///
/// Enforces all reader invariants plus:
/// - Every `extensions_required` entry must also be listed in `extensions_used`.
/// - Unless `extensions_required` is non-empty, every node and edge ladder must include at
///   least one universal baseline fallback (`BakedAudio` or `ParametricJoin`, or `SymbolicScore`
///   for pure seed profiles declaring `"runepact.seed_only.v1"`).
/// - Cue-quantized edges must reference an existing cue marker on their source node.
pub fn verify_writer(work: &RunepactWork) -> Result<(), CoreError> {
    if work.protocol_version != RUNEPACT_PROTOCOL_VERSION {
        return Err(CoreError::new(
            CoreErrorCode::UnsupportedProtocolVersion,
            format!(
                "writer expects exact protocolVersion '{RUNEPACT_PROTOCOL_VERSION}', got '{}'",
                work.protocol_version
            ),
        ));
    }
    let used: BTreeSet<&str> = work.extensions_used.iter().map(String::as_str).collect();
    for req in &work.extensions_required {
        if !used.contains(req.as_str()) {
            return Err(CoreError::new(
                CoreErrorCode::RequiredExtensionNotDeclaredInUsed,
                format!("required extension '{req}' must also appear in extensionsUsed"),
            ));
        }
    }
    validate_common(work, true)
}

fn check_unit(val: f32, label: &str) -> Result<(), CoreError> {
    if !val.is_finite() || !(0.0..=1.0).contains(&val) {
        return Err(CoreError::new(
            CoreErrorCode::ExpressionOutOfRange,
            format!("{label} must be finite in [0.0, 1.0]"),
        ));
    }
    Ok(())
}

fn is_valid_hex_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_power_of_two_denom(d: u8) -> bool {
    matches!(d, 1 | 2 | 4 | 8 | 16 | 32)
}

fn validate_ladder(
    ladder: &[RealizationSpec],
    owner: &str,
    strict_writer: bool,
    has_required_ext: bool,
) -> Result<(), CoreError> {
    if ladder.is_empty() {
        return Err(CoreError::new(
            CoreErrorCode::InvalidRealizationLadder,
            format!("{owner} must declare at least one realization rung"),
        ));
    }
    if strict_writer
        && !has_required_ext
        && !ladder
            .iter()
            .any(RealizationSpec::is_baseline_audio_or_join)
    {
        return Err(CoreError::new(
            CoreErrorCode::InvalidRealizationLadder,
            format!(
                "{owner} lacks a baseline BakedAudio or ParametricJoin fallback without declaring extensionsRequired"
            ),
        ));
    }
    for rung in ladder {
        match rung {
            RealizationSpec::RealtimeGenerative {
                max_block_latency_ms,
                ..
            } => {
                if *max_block_latency_ms == 0 {
                    return Err(CoreError::new(
                        CoreErrorCode::InvalidRealizationLadder,
                        format!("{owner} RealtimeGenerative maxBlockLatencyMs must be >= 1"),
                    ));
                }
            }
            RealizationSpec::AotGenerative {
                lead_time_bars,
                conditioning,
                ..
            } => {
                if *lead_time_bars == 0 || conditioning.target_span_ticks == 0 {
                    return Err(CoreError::new(
                        CoreErrorCode::InvalidRealizationLadder,
                        format!(
                            "{owner} AotGenerative requires leadTimeBars >= 1 and targetSpanTicks >= 1"
                        ),
                    ));
                }
                for pt in &conditioning.energy_contour {
                    check_unit(pt.value, "energyContour.value")?;
                }
            }
            RealizationSpec::SymbolicScore { notes, .. } => {
                for n in notes {
                    if n.duration_ticks == 0 || n.pitch > 127 {
                        return Err(CoreError::new(
                            CoreErrorCode::InvalidRealizationLadder,
                            format!("{owner} SymbolicScore note has invalid duration or pitch"),
                        ));
                    }
                    check_unit(n.velocity, "SymbolicNote.velocity")?;
                }
            }
            RealizationSpec::BakedAudio {
                sample_rate_hz,
                assets,
                ..
            } => {
                if *sample_rate_hz == 0 || assets.is_empty() {
                    return Err(CoreError::new(
                        CoreErrorCode::InvalidBakedAudioBinding,
                        format!(
                            "{owner} BakedAudio requires sampleRateHz > 0 and non-empty assets"
                        ),
                    ));
                }
                for asset in assets {
                    if asset.frame_count == 0
                        || asset.uri.is_empty()
                        || !is_valid_hex_sha256(&asset.sha256)
                    {
                        return Err(CoreError::new(
                            CoreErrorCode::InvalidBakedAudioBinding,
                            format!(
                                "{owner} asset '{}' has invalid frameCount, uri, or sha256",
                                asset.asset_id
                            ),
                        ));
                    }
                    // Codec-isolated alignment rule: 4096-frame chunk alignment applies ONLY to FLAC.
                    if asset.codec == AudioCodec::Flac
                        && asset.first_sample % FLAC_CHUNK_ALIGNMENT_FRAMES != 0
                    {
                        return Err(CoreError::new(
                            CoreErrorCode::InvalidBakedAudioBinding,
                            format!(
                                "{owner} FLAC asset '{}' firstSample ({}) must be a multiple of {FLAC_CHUNK_ALIGNMENT_FRAMES}",
                                asset.asset_id, asset.first_sample
                            ),
                        ));
                    }
                    for chunk_hash in &asset.chunk_sha256 {
                        if !is_valid_hex_sha256(chunk_hash) {
                            return Err(CoreError::new(
                                CoreErrorCode::InvalidBakedAudioBinding,
                                format!(
                                    "{owner} asset '{}' has malformed chunkSha256",
                                    asset.asset_id
                                ),
                            ));
                        }
                    }
                }
            }
            RealizationSpec::ParametricJoin {
                curve,
                overlap_ticks,
            } => {
                if *curve == JoinCurve::HardCut && *overlap_ticks != 0 {
                    return Err(CoreError::new(
                        CoreErrorCode::InvalidRealizationLadder,
                        format!("{owner} HardCut ParametricJoin must have overlapTicks == 0"),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_common(work: &RunepactWork, strict_writer: bool) -> Result<(), CoreError> {
    if work.ticks_per_quarter == 0 || work.work_id.trim().is_empty() {
        return Err(CoreError::new(
            CoreErrorCode::InvalidMusicalTime,
            "ticksPerQuarter must be > 0 and workId must be non-empty",
        ));
    }
    if work.nodes.is_empty() {
        return Err(CoreError::new(
            CoreErrorCode::InvalidGraphTopology,
            "work must contain at least one FormNode",
        ));
    }

    let has_required_ext = !work.extensions_required.is_empty();
    let mut node_map: BTreeMap<&str, &FormNode> = BTreeMap::new();
    for node in &work.nodes {
        if node.id.is_empty() || node.id == SILENCE_NODE_ID {
            return Err(CoreError::new(
                CoreErrorCode::InvalidGraphTopology,
                format!("invalid or reserved node id '{}'", node.id),
            ));
        }
        if node_map.insert(node.id.as_str(), node).is_some() {
            return Err(CoreError::new(
                CoreErrorCode::InvalidGraphTopology,
                format!("duplicate node id '{}'", node.id),
            ));
        }
        if !(1_000..=999_000).contains(&node.milli_bpm)
            || node.meter.numerator == 0
            || !is_power_of_two_denom(node.meter.denominator)
            || node.length_ticks == 0
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidMusicalTime,
                format!(
                    "node '{}' has invalid milliBpm, meter, or lengthTicks",
                    node.id
                ),
            ));
        }
        if !node.meter.groupings.is_empty() {
            let sum: u16 = node.meter.groupings.iter().map(|&g| u16::from(g)).sum();
            if sum != u16::from(node.meter.numerator) || node.meter.groupings.contains(&0) {
                return Err(CoreError::new(
                    CoreErrorCode::InvalidMusicalTime,
                    format!(
                        "node '{}' additive meter groupings must sum to numerator",
                        node.id
                    ),
                ));
            }
        }
        if let Some(span) = node.safe_loop_span
            && (span.start_tick >= span.end_tick || span.end_tick > node.length_ticks)
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidTimelineWindow,
                format!("node '{}' safeLoopSpan exceeds [0, lengthTicks]", node.id),
            ));
        }
        check_unit(node.expression.energy, "expression.energy")?;
        check_unit(node.expression.density, "expression.density")?;
        check_unit(node.expression.tension, "expression.tension")?;
        check_unit(node.expression.warmth, "expression.warmth")?;
        for (k, &v) in &node.expression.custom {
            check_unit(v, k)?;
        }
        for chord in &node.harmonic_map.chord_timeline {
            if chord.start_tick >= chord.end_tick || chord.end_tick > node.length_ticks {
                return Err(CoreError::new(
                    CoreErrorCode::InvalidTimelineWindow,
                    format!(
                        "node '{}' chordTimeline event outside [0, lengthTicks]",
                        node.id
                    ),
                ));
            }
            check_unit(chord.function_tension, "chord.functionTension")?;
        }
        for &[start, end] in &node.occupancy.vocal_windows {
            if start >= end || end > node.length_ticks {
                return Err(CoreError::new(
                    CoreErrorCode::InvalidTimelineWindow,
                    format!("node '{}' vocalWindows interval invalid", node.id),
                ));
            }
        }
        for &tick in &node.occupancy.drum_transient_ticks {
            if tick >= node.length_ticks {
                return Err(CoreError::new(
                    CoreErrorCode::InvalidTimelineWindow,
                    format!("node '{}' drumTransientTicks tick >= lengthTicks", node.id),
                ));
            }
        }
        validate_ladder(
            &node.realizations,
            &format!("node '{}'", node.id),
            strict_writer,
            has_required_ext,
        )?;
    }

    if !node_map.contains_key(work.entry_node.as_str()) {
        return Err(CoreError::new(
            CoreErrorCode::InvalidGraphTopology,
            format!("entryNode '{}' not found in nodes", work.entry_node),
        ));
    }

    let mut edge_ids = BTreeSet::new();
    for edge in &work.edges {
        if edge.id.is_empty() || !edge_ids.insert(edge.id.as_str()) {
            return Err(CoreError::new(
                CoreErrorCode::InvalidGraphTopology,
                format!("empty or duplicate edge id '{}'", edge.id),
            ));
        }
        if edge.from == SILENCE_NODE_ID && edge.to == SILENCE_NODE_ID {
            return Err(CoreError::new(
                CoreErrorCode::InvalidGraphTopology,
                format!("edge '{}' cannot connect SILENCE to SILENCE", edge.id),
            ));
        }
        let from_node = if edge.from == SILENCE_NODE_ID {
            None
        } else {
            Some(*node_map.get(edge.from.as_str()).ok_or_else(|| {
                CoreError::new(
                    CoreErrorCode::InvalidGraphTopology,
                    format!(
                        "edge '{}' references unknown source node '{}'",
                        edge.id, edge.from
                    ),
                )
            })?)
        };
        if edge.to != SILENCE_NODE_ID && !node_map.contains_key(edge.to.as_str()) {
            return Err(CoreError::new(
                CoreErrorCode::InvalidGraphTopology,
                format!(
                    "edge '{}' references unknown target node '{}'",
                    edge.id, edge.to
                ),
            ));
        }
        if let EdgeQuantization::Cue(cue_id) = &edge.quantization {
            match from_node {
                Some(n) if n.cue_markers.contains_key(cue_id) => {}
                _ => {
                    return Err(CoreError::new(
                        CoreErrorCode::UnknownCueMarker,
                        format!(
                            "edge '{}' references unknown cue '{}' on '{}'",
                            edge.id, cue_id, edge.from
                        ),
                    ));
                }
            }
        }
        validate_ladder(
            &edge.realizations,
            &format!("edge '{}'", edge.id),
            strict_writer,
            has_required_ext,
        )?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    const ZERO_HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn sample_work() -> RunepactWork {
        RunepactWork {
            protocol_version: RUNEPACT_PROTOCOL_VERSION.to_string(),
            work_id: "nightwalk-01".to_string(),
            title: "Clockwork Nightwalk".to_string(),
            ticks_per_quarter: DEFAULT_TICKS_PER_QUARTER,
            entry_node: "scene-a".to_string(),
            extensions_used: vec!["runepact.visual_glyphs.v1".to_string()],
            extensions_required: Vec::new(),
            pact: ArtistPact {
                locked_roles: vec![RoleId::Vocals],
                locked_harmony: true,
                allow_traversal_steering: true,
                allow_role_replacement: vec![RoleId::Drums],
                allow_overlay_audio: true,
                allow_master_processing: true,
                allow_generative_realization: vec!["edges".to_string()],
            },
            provenance: ProvenanceRecord {
                human_authors: vec!["Composer A".to_string()],
                generator_lineage: Vec::new(),
                content_sha256: Some(ZERO_HASH.to_string()),
            },
            nodes: vec![
                FormNode {
                    id: "scene-a".to_string(),
                    title: Some("Opening".to_string()),
                    milli_bpm: 120_000,
                    tempo_curve: None,
                    meter: MeterSpec {
                        numerator: 7,
                        denominator: 8,
                        groupings: vec![2, 2, 3],
                    },
                    length_ticks: 13_440,
                    pre_entry_ticks: 0,
                    post_exit_tail_ticks: 1_920,
                    safe_loop_span: Some(TickSpan {
                        start_tick: 0,
                        end_tick: 13_440,
                    }),
                    cue_markers: BTreeMap::from([("drop".to_string(), 6_720)]),
                    harmonic_map: HarmonicMap {
                        tuning: TuningSpec::default(),
                        tonal_center: Some(TonalCenter {
                            root_pitch_class: 2,
                            scale_mask: 2741,
                            label: "D Dorian".to_string(),
                        }),
                        chord_timeline: vec![ChordEvent {
                            start_tick: 0,
                            end_tick: 13_440,
                            root_pitch_class: 2,
                            bass_pitch_class: 2,
                            interval_mask: 0b1000_1001,
                            symbol: "Dm7".to_string(),
                            function_tension: 0.3,
                        }],
                    },
                    occupancy: OccupancyWindows {
                        vocal_windows: vec![[0, 3_840], [9_600, 13_440]],
                        sub_bass_windows: Vec::new(),
                        drum_transient_ticks: vec![0, 960, 1_920, 2_880],
                        kick_ticks: vec![0, 1_920],
                        snare_ticks: vec![960, 2_880],
                        hat_ticks: Vec::new(),
                    },
                    expression: ExpressionAxes::default(),
                    realizations: vec![RealizationSpec::BakedAudio {
                        bus_layout: BusLayout::RoleBuses,
                        sample_rate_hz: 44_100,
                        assets: vec![BakedAudioAsset {
                            asset_id: "a_drums".to_string(),
                            uri: "audio/a_drums.opus".to_string(),
                            codec: AudioCodec::Opus,
                            role: Some(RoleId::Drums),
                            spatial: None,
                            // Non-4096 offset is legal for Opus!
                            first_sample: 123,
                            trim_start_frames: 0,
                            frame_count: 88_200,
                            sha256: ZERO_HASH.to_string(),
                            chunk_sha256: Vec::new(),
                        }],
                    }],
                    extensions: BTreeMap::new(),
                },
                FormNode {
                    id: "scene-b".to_string(),
                    title: Some("Resolve".to_string()),
                    milli_bpm: 120_000,
                    tempo_curve: None,
                    meter: MeterSpec::common_time(),
                    length_ticks: 15_360,
                    pre_entry_ticks: 480,
                    post_exit_tail_ticks: 960,
                    safe_loop_span: None,
                    cue_markers: BTreeMap::new(),
                    harmonic_map: HarmonicMap::default(),
                    occupancy: OccupancyWindows::default(),
                    expression: ExpressionAxes::default(),
                    realizations: vec![RealizationSpec::BakedAudio {
                        bus_layout: BusLayout::StereoMaster,
                        sample_rate_hz: 96_000,
                        assets: vec![BakedAudioAsset {
                            asset_id: "b_master".to_string(),
                            uri: "audio/b_master.flac".to_string(),
                            codec: AudioCodec::Flac,
                            role: None,
                            spatial: None,
                            first_sample: 8192,
                            trim_start_frames: 96,
                            frame_count: 192_000,
                            sha256: ZERO_HASH.to_string(),
                            chunk_sha256: Vec::new(),
                        }],
                    }],
                    extensions: BTreeMap::new(),
                },
            ],
            edges: vec![FormEdge {
                id: "a-to-b".to_string(),
                from: "scene-a".to_string(),
                to: "scene-b".to_string(),
                quantization: EdgeQuantization::Cue("drop".to_string()),
                overlap_ticks: 960,
                realizations: vec![
                    RealizationSpec::AotGenerative {
                        lead_time_bars: 4,
                        conditioning: MusicalConditioningPacket {
                            target_span_ticks: 3_840,
                            roles: vec![RoleId::Drums, RoleId::Bass],
                            forbidden_roles: vec![RoleId::Vocals],
                            harmonic_slice_ref: Some("edge:a-to-b".to_string()),
                            energy_contour: vec![
                                ContourPoint {
                                    tick: 0,
                                    value: 0.4,
                                },
                                ContourPoint {
                                    tick: 3_840,
                                    value: 0.85,
                                },
                            ],
                            tail_anchor: Some(AnchorSlice {
                                node_id: "scene-a".to_string(),
                                span_ticks: 1_920,
                            }),
                            head_anchor: Some(AnchorSlice {
                                node_id: "scene-b".to_string(),
                                span_ticks: 1_920,
                            }),
                            intent_tags: vec!["drum-fill".to_string()],
                            determinism_seed: Some(42),
                        },
                        vendor: BTreeMap::from([(
                            "example.neural_audio".to_string(),
                            serde_json::json!({ "steps": 16 }),
                        )]),
                    },
                    RealizationSpec::ParametricJoin {
                        curve: JoinCurve::EqualPower,
                        overlap_ticks: 960,
                    },
                ],
                extensions: BTreeMap::new(),
            }],
            extensions: BTreeMap::new(),
        }
    }

    #[test]
    fn rational_tick_frame_roundtrip_across_device_sample_rates() {
        for rate in [44_100u32, 48_000, 96_000] {
            let frames = ticks_to_frames(3_840, 960, 120_000, rate);
            assert_eq!(frames, u64::from(rate) * 2);
            let back = frames_to_ticks(frames, 960, 120_000, rate);
            assert_eq!(back, 3_840);
        }
    }

    #[test]
    fn verify_writer_and_reader_accept_forward_compatible_work_and_occupancy_lookup() {
        let work = sample_work();
        assert!(verify_writer(&work).is_ok());
        // Reader with zero supported extensions succeeds because visual_glyphs.v1 is only in extensionsUsed.
        assert!(verify_reader(&work, &[]).is_ok());

        let occ = &work.nodes[0].occupancy;
        assert!(occ.is_vocal_occupied(1_000));
        assert!(!occ.is_vocal_occupied(5_000));
        assert_eq!(
            occ.next_vocal_free_window(0, 3_840, 13_440),
            Some(TickSpan {
                start_tick: 3_840,
                end_tick: 9_600
            })
        );
    }

    #[test]
    fn flac_alignment_is_isolated_to_flac_codec_only() {
        let mut work = sample_work();
        // Scene B uses FLAC: misaligning first_sample to 100 must fail.
        if let RealizationSpec::BakedAudio { assets, .. } = &mut work.nodes[1].realizations[0] {
            assets[0].first_sample = 100;
        }
        let err = verify_reader(&work, &[]).unwrap_err();
        assert_eq!(err.code, CoreErrorCode::InvalidBakedAudioBinding);
    }

    #[test]
    fn realization_ladder_falls_back_cleanly_for_baseline_player() {
        let work = sample_work();
        let caps = ConsumerCapabilities::baseline_audio_player();
        let (idx, rung) = resolve_realization(&work.edges[0].realizations, &caps, 0).unwrap();
        assert_eq!(idx, 1);
        assert!(matches!(rung, RealizationSpec::ParametricJoin { .. }));
    }
}
