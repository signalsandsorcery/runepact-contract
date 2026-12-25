//! `runepact`: `.sasplay` v1 manifest parser and validator.
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Expected contract version in `v1/schema.json`.
pub const CONTRACT_VERSION_V1_DRAFT: &str = "0.1.0-draft";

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
}
