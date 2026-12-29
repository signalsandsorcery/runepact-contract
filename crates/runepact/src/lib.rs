//! `runepact`: `.sasplay` v1 manifest parser, validator, and multi-stem / QOA extension descriptors.
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

/// Expected contract version in `v1/schema.json`.
pub const CONTRACT_VERSION_V1_DRAFT: &str = "0.1.0-draft";

/// Extension identifier enabling discrete named and routed multi-stem audio layers per scene or theme.
pub const EXTENSION_MULTI_STEM_V1: &str = "multi-stem-v1";

/// Extension identifier enabling Quite OK Audio (`qoaf`, ~3.2 bits/sample) stem and clip entries.
pub const EXTENSION_QOA_STEMS_V1: &str = "qoa-stems-v1";

/// All extension identifiers recognized by this contract version.
pub const KNOWN_EXTENSIONS: &[&str] = &[EXTENSION_MULTI_STEM_V1, EXTENSION_QOA_STEMS_V1];

/// Container layout mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContainerLayout {
    /// Separate per-stem files.
    LooseFiles,
    /// Time-interleaved multi-stem chunks.
    InterleavedChunks,
}

/// Transition sync boundary rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncMode {
    /// Transition immediately.
    Immediate,
    /// Quantize to next beat.
    Beat,
    /// Quantize to next bar.
    Bar,
    /// Wait for end of theme.
    ThemeEnd,
    /// Quantize to next authored exit cue.
    NextCue,
}

/// Supported stem audio codecs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StemCodec {
    /// Quite OK Audio.
    Qoa,
    /// Opus.
    Opus,
    /// FLAC.
    Flac,
    /// Uncompressed WAV.
    Wav,
}

/// Time signature meter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeterSpec {
    /// Beats per bar.
    pub numerator: u32,
    /// Beat unit denominator.
    pub denominator: u32,
}

/// A single stem asset within a theme.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StemSpec {
    /// Stem identifier.
    pub id: String,
    /// Musical role (e.g. `"drums"`, `"bass"`, `"pad"`).
    pub role: String,
    /// Relative asset URI.
    pub uri: String,
    /// Audio codec.
    pub codec: StemCodec,
}

/// Theme definition inside a `.sasplay` manifest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeManifest {
    /// Tempo in BPM (`1.0..=999.0`).
    pub bpm: f64,
    /// Time signature.
    pub meter: MeterSpec,
    /// Length in ticks (`>= 1`).
    pub length_ticks: u64,
    /// Post-exit decay tail in frames.
    #[serde(default)]
    pub post_exit_tail_frames: u64,
    /// Default transition sync rule.
    pub default_sync: SyncMode,
    /// Optional exit cues in ticks.
    #[serde(default)]
    pub exit_cues: Vec<u64>,
    /// Stems belonging to this theme.
    pub stems: Vec<StemSpec>,
}

/// Transition kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransitionKindSpec {
    /// Dedicated transition bridge asset.
    Bridge,
    /// Direct crossfade between themes.
    Crossfade,
}

/// Directed edge in the $N \times N$ transition matrix.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionSpec {
    /// Source theme key.
    pub from: String,
    /// Destination theme key.
    pub to: String,
    /// Optional per-edge sync override.
    pub sync: Option<SyncMode>,
    /// Transition kind.
    pub kind: TransitionKindSpec,
    /// Bridge URI (required for `bridge`).
    pub bridge_uri: Option<String>,
    /// Pre-entry pickup ticks before exit point.
    #[serde(default)]
    pub pre_entry_ticks: u64,
    /// Bridge length in ticks (`>= 1` for `bridge`).
    pub length_ticks: Option<u64>,
    /// Crossfade duration in frames.
    #[serde(default)]
    pub crossfade_frames: u64,
}

/// Root `.sasplay` v1 manifest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SasplayManifest {
    /// Contract version (`"0.1.0-draft"`).
    pub contract_version: String,
    /// Optional piece title.
    pub title: Option<String>,
    /// Initial theme key.
    pub initial_theme: String,
    /// Container layout.
    pub container_layout: Option<ContainerLayout>,
    /// Theme map keyed by theme ID.
    pub themes: BTreeMap<String, ThemeManifest>,
    /// Directed transitions.
    pub transitions: Vec<TransitionSpec>,
}

/// Validation errors for [`SasplayManifest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContractError {
    /// JSON parse failure.
    Json(String),
    /// Unsupported contract version.
    UnsupportedVersion(String),
    /// `initialTheme` missing from `themes`.
    MissingInitialTheme(String),
    /// Invalid theme properties.
    InvalidTheme {
        /// Theme key.
        theme: String,
        /// Reason.
        reason: &'static str,
    },
    /// Invalid transition edge.
    InvalidTransition {
        /// Edge index.
        index: usize,
        /// Reason.
        reason: &'static str,
    },
}

impl fmt::Display for ContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ContractError::Json(e) => write!(f, "json error: {e}"),
            ContractError::UnsupportedVersion(v) => write!(f, "unsupported contractVersion: {v}"),
            ContractError::MissingInitialTheme(t) => write!(f, "missing initialTheme: {t}"),
            ContractError::InvalidTheme { theme, reason } => {
                write!(f, "invalid theme '{theme}': {reason}")
            }
            ContractError::InvalidTransition { index, reason } => {
                write!(f, "invalid transition[{index}]: {reason}")
            }
        }
    }
}

impl std::error::Error for ContractError {}

impl SasplayManifest {
    /// Parses and validates a `.sasplay` JSON manifest.
    pub fn parse_and_validate(json: &str) -> Result<Self, ContractError> {
        let manifest: Self =
            serde_json::from_str(json).map_err(|e| ContractError::Json(e.to_string()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Validates manifest invariants against `v1/schema.json`.
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.contract_version != CONTRACT_VERSION_V1_DRAFT {
            return Err(ContractError::UnsupportedVersion(
                self.contract_version.clone(),
            ));
        }
        if !self.themes.contains_key(&self.initial_theme) {
            return Err(ContractError::MissingInitialTheme(
                self.initial_theme.clone(),
            ));
        }
        for (name, t) in &self.themes {
            if !(1.0..=999.0).contains(&t.bpm) || !t.bpm.is_finite() {
                return Err(ContractError::InvalidTheme {
                    theme: name.clone(),
                    reason: "bpm must be in 1..=999",
                });
            }
            if t.meter.numerator == 0 || t.meter.denominator == 0 {
                return Err(ContractError::InvalidTheme {
                    theme: name.clone(),
                    reason: "meter numerator and denominator must be >= 1",
                });
            }
            if t.length_ticks == 0 {
                return Err(ContractError::InvalidTheme {
                    theme: name.clone(),
                    reason: "lengthTicks must be >= 1",
                });
            }
            if t.stems.is_empty() {
                return Err(ContractError::InvalidTheme {
                    theme: name.clone(),
                    reason: "stems must not be empty",
                });
            }
        }
        for (idx, tr) in self.transitions.iter().enumerate() {
            if !self.themes.contains_key(&tr.from) || !self.themes.contains_key(&tr.to) {
                return Err(ContractError::InvalidTransition {
                    index: idx,
                    reason: "transition from/to must reference existing themes",
                });
            }
            if tr.kind == TransitionKindSpec::Bridge {
                if tr.bridge_uri.as_deref().is_none_or(str::is_empty) {
                    return Err(ContractError::InvalidTransition {
                        index: idx,
                        reason: "bridge transition requires bridgeUri",
                    });
                }
                let Some(len) = tr.length_ticks.filter(|&l| l >= 1) else {
                    return Err(ContractError::InvalidTransition {
                        index: idx,
                        reason: "bridge transition requires lengthTicks >= 1",
                    });
                };
                if tr.pre_entry_ticks > len {
                    return Err(ContractError::InvalidTransition {
                        index: idx,
                        reason: "preEntryTicks cannot exceed bridge lengthTicks",
                    });
                }
            }
        }
        Ok(())
    }
}

fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Optional mixer, 3D spatial bus, and ducking-group routing for a discrete stem layer ([`EXTENSION_MULTI_STEM_V1`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StemRoutingSpec {
    /// Optional target mixer or 3D spatial bus identifier (such as `"bus.3d.ambience"` or `"music.drums"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bus: Option<String>,
    /// Optional ducking group identifier (such as `"dialogue"` or `"combat_sfx"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ducking_group: Option<String>,
    /// Default trim gain in decibels (`-96.0..=24.0`).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub gain_db: f64,
    /// Whether this stem starts muted until enabled by the host game engine.
    #[serde(default, skip_serializing_if = "is_false")]
    pub muted_by_default: bool,
}

impl StemRoutingSpec {
    /// Returns `true` when any routing property differs from the single-bus default.
    pub fn has_custom_routing(&self) -> bool {
        self.bus.is_some()
            || self.ducking_group.is_some()
            || self.gain_db != 0.0
            || self.muted_by_default
    }
}

/// A stem asset with optional [`EXTENSION_MULTI_STEM_V1`] routing metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutedStemSpec {
    /// Base stem asset specification.
    #[serde(flatten)]
    pub stem: StemSpec,
    /// Optional mixer/3D bus and ducking routing metadata.
    #[serde(flatten)]
    pub routing: StemRoutingSpec,
}

/// Theme definition supporting routed [`EXTENSION_MULTI_STEM_V1`] layers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtendedThemeManifest {
    /// Tempo in BPM (`1.0..=999.0`).
    pub bpm: f64,
    /// Time signature.
    pub meter: MeterSpec,
    /// Length in ticks (`>= 1`).
    pub length_ticks: u64,
    /// Post-exit decay tail in frames.
    #[serde(default)]
    pub post_exit_tail_frames: u64,
    /// Default transition sync rule.
    pub default_sync: SyncMode,
    /// Optional exit cues in ticks.
    #[serde(default)]
    pub exit_cues: Vec<u64>,
    /// Routed stems belonging to this theme.
    pub stems: Vec<RoutedStemSpec>,
}

/// Extension-aware `.sasplay` manifest supporting [`EXTENSION_MULTI_STEM_V1`] and [`EXTENSION_QOA_STEMS_V1`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtendedSasplayManifest {
    /// Contract version (`"0.1.0-draft"`).
    pub contract_version: String,
    /// Optional declared capability extensions (`"multi-stem-v1"`, `"qoa-stems-v1"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
    /// Optional piece title.
    pub title: Option<String>,
    /// Initial theme key.
    pub initial_theme: String,
    /// Container layout.
    pub container_layout: Option<ContainerLayout>,
    /// Theme map keyed by theme ID.
    pub themes: BTreeMap<String, ExtendedThemeManifest>,
    /// Directed transitions.
    pub transitions: Vec<TransitionSpec>,
}

/// Validation errors for [`ExtendedSasplayManifest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtendedContractError {
    /// Base contract error.
    Contract(ContractError),
    /// Unknown extension name in `extensions`.
    UnknownExtension(String),
    /// Feature used without declaring its governing extension.
    MissingExtension(&'static str),
    /// Invalid stem layer or routing field.
    InvalidStem {
        /// Theme key.
        theme: String,
        /// Stem identifier.
        stem: String,
        /// Failure reason.
        reason: &'static str,
    },
}

impl fmt::Display for ExtendedContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExtendedContractError::Contract(e) => Display::fmt(e, f),
            ExtendedContractError::UnknownExtension(ext) => {
                write!(f, "unknown extension: {ext}")
            }
            ExtendedContractError::MissingExtension(ext) => {
                write!(f, "missing required extension: {ext}")
            }
            ExtendedContractError::InvalidStem {
                theme,
                stem,
                reason,
            } => {
                write!(f, "invalid stem '{stem}' in theme '{theme}': {reason}")
            }
        }
    }
}

use fmt::Display;

impl std::error::Error for ExtendedContractError {}

impl From<ContractError> for ExtendedContractError {
    fn from(value: ContractError) -> Self {
        Self::Contract(value)
    }
}

impl ExtendedSasplayManifest {
    /// Parses and validates an extension-aware `.sasplay` manifest.
    ///
    /// When `enforce_extension_gates` is `true`, multiple discrete stems or custom routing require
    /// [`EXTENSION_MULTI_STEM_V1`] in `extensions`, and [`StemCodec::Qoa`] stems require
    /// [`EXTENSION_QOA_STEMS_V1`] in `extensions`.
    pub fn parse_and_validate(
        json: &str,
        enforce_extension_gates: bool,
    ) -> Result<Self, ExtendedContractError> {
        let manifest: Self = serde_json::from_str(json)
            .map_err(|e| ExtendedContractError::Contract(ContractError::Json(e.to_string())))?;
        manifest.validate(enforce_extension_gates)?;
        Ok(manifest)
    }

    /// Returns `true` if `extension` is declared in [`Self::extensions`].
    pub fn has_extension(&self, extension: &str) -> bool {
        self.extensions.iter().any(|e| e == extension)
    }

    /// Converts into the baseline [`SasplayManifest`], stripping extension routing fields.
    pub fn to_base_manifest(&self) -> SasplayManifest {
        let themes = self
            .themes
            .iter()
            .map(|(k, t)| {
                (
                    k.clone(),
                    ThemeManifest {
                        bpm: t.bpm,
                        meter: t.meter,
                        length_ticks: t.length_ticks,
                        post_exit_tail_frames: t.post_exit_tail_frames,
                        default_sync: t.default_sync,
                        exit_cues: t.exit_cues.clone(),
                        stems: t.stems.iter().map(|s| s.stem.clone()).collect(),
                    },
                )
            })
            .collect();
        SasplayManifest {
            contract_version: self.contract_version.clone(),
            title: self.title.clone(),
            initial_theme: self.initial_theme.clone(),
            container_layout: self.container_layout,
            themes,
            transitions: self.transitions.clone(),
        }
    }

    /// Validates base manifest invariants plus extension and stem-routing rules.
    pub fn validate(&self, enforce_extension_gates: bool) -> Result<(), ExtendedContractError> {
        for ext in &self.extensions {
            if !KNOWN_EXTENSIONS.contains(&ext.as_str()) {
                return Err(ExtendedContractError::UnknownExtension(ext.clone()));
            }
        }
        self.to_base_manifest().validate()?;

        let has_multi_stem = self.has_extension(EXTENSION_MULTI_STEM_V1);
        let has_qoa = self.has_extension(EXTENSION_QOA_STEMS_V1);

        for (theme_name, theme) in &self.themes {
            if enforce_extension_gates && theme.stems.len() > 1 && !has_multi_stem {
                return Err(ExtendedContractError::MissingExtension(
                    EXTENSION_MULTI_STEM_V1,
                ));
            }
            let mut seen_ids = BTreeSet::new();
            for routed in &theme.stems {
                let id = &routed.stem.id;
                if id.is_empty() {
                    return Err(ExtendedContractError::InvalidStem {
                        theme: theme_name.clone(),
                        stem: id.clone(),
                        reason: "stem id must not be empty",
                    });
                }
                if !seen_ids.insert(id.as_str()) {
                    return Err(ExtendedContractError::InvalidStem {
                        theme: theme_name.clone(),
                        stem: id.clone(),
                        reason: "duplicate stem id within theme",
                    });
                }
                if routed.stem.role.is_empty() {
                    return Err(ExtendedContractError::InvalidStem {
                        theme: theme_name.clone(),
                        stem: id.clone(),
                        reason: "stem role must not be empty",
                    });
                }
                if routed.stem.uri.is_empty() {
                    return Err(ExtendedContractError::InvalidStem {
                        theme: theme_name.clone(),
                        stem: id.clone(),
                        reason: "stem uri must not be empty",
                    });
                }
                if routed.routing.bus.as_deref().is_some_and(str::is_empty) {
                    return Err(ExtendedContractError::InvalidStem {
                        theme: theme_name.clone(),
                        stem: id.clone(),
                        reason: "bus must not be empty when specified",
                    });
                }
                if routed
                    .routing
                    .ducking_group
                    .as_deref()
                    .is_some_and(str::is_empty)
                {
                    return Err(ExtendedContractError::InvalidStem {
                        theme: theme_name.clone(),
                        stem: id.clone(),
                        reason: "duckingGroup must not be empty when specified",
                    });
                }
                if !routed.routing.gain_db.is_finite()
                    || !(-96.0..=24.0).contains(&routed.routing.gain_db)
                {
                    return Err(ExtendedContractError::InvalidStem {
                        theme: theme_name.clone(),
                        stem: id.clone(),
                        reason: "gainDb must be finite and in -96.0..=24.0",
                    });
                }
                if enforce_extension_gates && routed.routing.has_custom_routing() && !has_multi_stem
                {
                    return Err(ExtendedContractError::MissingExtension(
                        EXTENSION_MULTI_STEM_V1,
                    ));
                }
                if enforce_extension_gates && routed.stem.codec == StemCodec::Qoa && !has_qoa {
                    return Err(ExtendedContractError::MissingExtension(
                        EXTENSION_QOA_STEMS_V1,
                    ));
                }
            }
        }
        Ok(())
    }
}

/// The README's example is a test.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_three_theme_n_by_n_qoa_fixture() {
        let json = r#"{
          "contractVersion": "0.1.0-draft",
          "title": "Wayfinder 3-Theme Test",
          "initialTheme": "A",
          "containerLayout": "interleaved-chunks",
          "themes": {
            "A": {
              "bpm": 120,
              "meter": { "numerator": 4, "denominator": 4 },
              "lengthTicks": 7680,
              "postExitTailFrames": 24000,
              "defaultSync": "bar",
              "exitCues": [3840, 7680],
              "stems": [
                { "id": "a_drums", "role": "drums", "uri": "a/drums.qoa", "codec": "qoa" },
                { "id": "a_pad", "role": "pad", "uri": "a/pad.qoa", "codec": "qoa" }
              ]
            },
            "B": {
              "bpm": 120,
              "meter": { "numerator": 4, "denominator": 4 },
              "lengthTicks": 7680,
              "postExitTailFrames": 24000,
              "defaultSync": "bar",
              "stems": [
                { "id": "b_lead", "role": "lead", "uri": "b/lead.qoa", "codec": "qoa" }
              ]
            },
            "C": {
              "bpm": 120,
              "meter": { "numerator": 4, "denominator": 4 },
              "lengthTicks": 7680,
              "postExitTailFrames": 12000,
              "defaultSync": "beat",
              "stems": [
                { "id": "c_bass", "role": "bass", "uri": "c/bass.qoa", "codec": "qoa" }
              ]
            }
          },
          "transitions": [
            { "from": "A", "to": "B", "kind": "bridge", "bridgeUri": "bridges/ab.qoa", "preEntryTicks": 480, "lengthTicks": 1920 },
            { "from": "B", "to": "A", "kind": "bridge", "bridgeUri": "bridges/ba.qoa", "preEntryTicks": 480, "lengthTicks": 1920 },
            { "from": "B", "to": "C", "kind": "bridge", "bridgeUri": "bridges/bc.qoa", "preEntryTicks": 0, "lengthTicks": 1920 },
            { "from": "C", "to": "B", "kind": "bridge", "bridgeUri": "bridges/cb.qoa", "preEntryTicks": 0, "lengthTicks": 1920 },
            { "from": "A", "to": "C", "kind": "crossfade", "crossfadeFrames": 24000 },
            { "from": "C", "to": "A", "kind": "crossfade", "crossfadeFrames": 24000 }
          ]
        }"#;
        let m = SasplayManifest::parse_and_validate(json).unwrap();
        assert_eq!(m.themes.len(), 3);
        assert_eq!(m.transitions.len(), 6);
    }

    #[test]
    fn rejects_invalid_initial_theme_and_bridge_pickup_bounds() {
        let missing_init = r#"{
          "contractVersion": "0.1.0-draft",
          "initialTheme": "Z",
          "themes": {
            "A": { "bpm": 120, "meter": { "numerator": 4, "denominator": 4 }, "lengthTicks": 1920, "defaultSync": "bar", "stems": [{ "id": "s1", "role": "pad", "uri": "a.qoa", "codec": "qoa" }] }
          },
          "transitions": []
        }"#;
        assert_eq!(
            SasplayManifest::parse_and_validate(missing_init),
            Err(ContractError::MissingInitialTheme("Z".into()))
        );

        let bad_pickup = r#"{
          "contractVersion": "0.1.0-draft",
          "initialTheme": "A",
          "themes": {
            "A": { "bpm": 120, "meter": { "numerator": 4, "denominator": 4 }, "lengthTicks": 1920, "defaultSync": "bar", "stems": [{ "id": "s1", "role": "pad", "uri": "a.qoa", "codec": "qoa" }] }
          },
          "transitions": [
            { "from": "A", "to": "A", "kind": "bridge", "bridgeUri": "b.qoa", "preEntryTicks": 2000, "lengthTicks": 1920 }
          ]
        }"#;
        assert_eq!(
            SasplayManifest::parse_and_validate(bad_pickup),
            Err(ContractError::InvalidTransition {
                index: 0,
                reason: "preEntryTicks cannot exceed bridge lengthTicks"
            })
        );
    }

    #[test]
    fn extended_manifest_validates_multi_stem_routing_and_qoa_gates() {
        let json = r#"{
          "contractVersion": "0.1.0-draft",
          "extensions": ["multi-stem-v1", "qoa-stems-v1"],
          "title": "Spatial Boss Arena",
          "initialTheme": "arena",
          "themes": {
            "arena": {
              "bpm": 132,
              "meter": { "numerator": 4, "denominator": 4 },
              "lengthTicks": 3840,
              "defaultSync": "bar",
              "stems": [
                {
                  "id": "drums",
                  "role": "drums",
                  "uri": "stems/drums.flac",
                  "codec": "flac",
                  "bus": "music.percussion",
                  "duckingGroup": "combat_sfx"
                },
                {
                  "id": "ambience",
                  "role": "ambience",
                  "uri": "stems/ambience.qoa",
                  "codec": "qoa",
                  "bus": "world.3d_bed",
                  "duckingGroup": "dialogue",
                  "gainDb": -4.5,
                  "mutedByDefault": true
                }
              ]
            }
          },
          "transitions": []
        }"#;
        let ext = ExtendedSasplayManifest::parse_and_validate(json, true).unwrap();
        assert!(ext.has_extension(EXTENSION_MULTI_STEM_V1));
        assert!(ext.has_extension(EXTENSION_QOA_STEMS_V1));
        let stems = &ext.themes["arena"].stems;
        assert_eq!(stems[0].routing.bus.as_deref(), Some("music.percussion"));
        assert_eq!(stems[1].routing.ducking_group.as_deref(), Some("dialogue"));
        assert_eq!(stems[1].routing.gain_db, -4.5);
        assert!(stems[1].routing.muted_by_default);

        // Missing qoa-stems-v1 when QOA stem is used under strict gate enforcement.
        let no_qoa = json.replace(
            r#"["multi-stem-v1", "qoa-stems-v1"]"#,
            r#"["multi-stem-v1"]"#,
        );
        assert_eq!(
            ExtendedSasplayManifest::parse_and_validate(&no_qoa, true),
            Err(ExtendedContractError::MissingExtension(
                EXTENSION_QOA_STEMS_V1
            ))
        );

        // Unknown extension is refused.
        let unknown = json.replace(r#""qoa-stems-v1""#, r#""future-v99""#);
        assert_eq!(
            ExtendedSasplayManifest::parse_and_validate(&unknown, true),
            Err(ExtendedContractError::UnknownExtension("future-v99".into()))
        );
    }
}
