//! `runepact-wire`: `#![no_std]` Layer-3 live bidirectional protocol for Runepact 1.0.
//!
//! Defines transport-independent messages and deterministic state machines shared across
//! lock-free SPSC rings, WebAssembly linear memory, OS IPC, and network streams:
//! - [`HorizonClock`] (`TransportPhase` + upcoming `LookaheadHorizon` in rational musical ticks)
//! - [`MusicalIntent`] (`SetTraversal`, `SetExpression`, `VoteTransition`, `LatchHold`, `Resolve`)
//! - [`QualityTier`] (`Full -> Reduced -> ShedOverlays -> BypassDsp`) with 10-second anti-flutter
//!   promotion hysteresis protecting the sacred dry audio rail
//! - [`MaterializationSession`] 4-step handshake (`OfferHorizon -> AckLeadTime / DeclineUnsupported
//!   -> StageReady -> CommitAtCutoff | HoldSafeLoop | ShedDownLadder`)
#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

use runepact_core::{
    ChordEvent, ExpressionAxes, MeterSpec, MusicalConditioningPacket, OccupancyWindows, TickSpan,
};
use serde::{Deserialize, Serialize};

/// Default anti-flutter promotion cooldown in nanoseconds (`10` seconds).
pub const QUALITY_PROMOTION_COOLDOWN_NS: u64 = 10_000_000_000;

/// Four-stage load-shedding quality tier protecting uninterrupted base-audio playback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QualityTier {
    /// Stage 0: Full real-time / AOT DSP, overlays, and steering active.
    Full,
    /// Stage 1: Reduced synthesis oversampling / voice count.
    Reduced,
    /// Stage 2: Auxiliary spoken/musical overlays shed; core musical timing preserved.
    ShedOverlays,
    /// Stage 3: All non-essential DSP bypassed directly to the pre-decoded dry audio rail.
    BypassDsp,
}

impl QualityTier {
    /// Demotes one stage toward [`QualityTier::BypassDsp`].
    #[must_use]
    pub const fn demote_one(self) -> Self {
        match self {
            Self::Full => Self::Reduced,
            Self::Reduced => Self::ShedOverlays,
            Self::ShedOverlays | Self::BypassDsp => Self::BypassDsp,
        }
    }

    /// Promotes one stage toward [`QualityTier::Full`].
    #[must_use]
    pub const fn promote_one(self) -> Self {
        match self {
            Self::BypassDsp => Self::ShedOverlays,
            Self::ShedOverlays => Self::Reduced,
            Self::Reduced | Self::Full => Self::Full,
        }
    }
}

/// Deterministic 4-stage load-shedding controller with instant demotion and 10-second promotion hysteresis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QualityTierMonitor {
    tier: QualityTier,
    last_transition_ns: u64,
    promotion_cooldown_ns: u64,
}

impl QualityTierMonitor {
    /// Creates a monitor starting at [`QualityTier::Full`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            tier: QualityTier::Full,
            last_transition_ns: 0,
            promotion_cooldown_ns: QUALITY_PROMOTION_COOLDOWN_NS,
        }
    }

    /// Active quality tier.
    #[must_use]
    pub const fn tier(&self) -> QualityTier {
        self.tier
    }

    /// Evaluates callback budget usage (`budget_permille`, where `1000` = 100% of callback budget,
    /// `350` = 35% Charm ceiling).
    ///
    /// - `>= 1000` (hard stall / deadline miss): immediate jump to [`QualityTier::BypassDsp`].
    /// - `> 350` (over 35% budget ceiling): immediate single-step demotion.
    /// - `<= 200` (headroom recovered): single-step promotion only after `promotion_cooldown_ns`.
    pub fn observe_block(&mut self, budget_permille: u32, now_ns: u64) -> QualityTier {
        if budget_permille >= 1_000 {
            if self.tier != QualityTier::BypassDsp {
                self.tier = QualityTier::BypassDsp;
                self.last_transition_ns = now_ns;
            }
        } else if budget_permille > 350 {
            let next = self.tier.demote_one();
            if next != self.tier {
                self.tier = next;
                self.last_transition_ns = now_ns;
            }
        } else if budget_permille <= 200
            && self.tier != QualityTier::Full
            && now_ns.saturating_sub(self.last_transition_ns) >= self.promotion_cooldown_ns
        {
            self.tier = self.tier.promote_one();
            self.last_transition_ns = now_ns;
        }
        self.tier
    }
}

impl Default for QualityTierMonitor {
    fn default() -> Self {
        Self::new()
    }
}

/// Latency-compensated instantaneous musical transport phase (`PresentationClock`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransportPhase {
    /// Active work identifier.
    pub work_id: String,
    /// Active form node identifier.
    pub node_id: String,
    /// Monotonic node visit counter (`1, 2, ...`).
    pub occurrence_id: u64,
    /// Rational musical tick within the active node (`0..length_ticks`).
    pub tick: u64,
    /// Fractional beat phase in `[0.0, 1.0)`.
    pub beat_phase_01: f32,
    /// Instantaneous tempo in milli-BPM.
    pub milli_bpm: u32,
    /// Active time-signature meter.
    pub meter: MeterSpec,
    /// Monotonic presentation timestamp at the listener's ears in nanoseconds.
    pub presentation_time_ns: u64,
    /// Current hardware output pipeline latency in nanoseconds.
    pub output_latency_ns: u64,
}

/// Upcoming bars of musical context broadcast ahead of the playhead.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookaheadHorizon {
    /// Upcoming chord spans across the lookahead window.
    pub chord_timeline: Vec<ChordEvent>,
    /// Upcoming vocal, sub-bass, and drum-transient occupancy windows.
    pub occupancy: OccupancyWindows,
    /// Target expression vector at the end of the horizon.
    pub expression_target: ExpressionAxes,
    /// Next scheduled transition cutoff tick within the active node (`None` if holding/looping).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cutoff_tick: Option<u64>,
}

/// Combined Layer-3 `HorizonClock` broadcast from Director to consumers, visualizers, and generators.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HorizonClock {
    /// Current audible transport phase.
    pub phase: TransportPhase,
    /// Upcoming musical lookahead horizon.
    pub horizon: LookaheadHorizon,
    /// Active runtime load-shedding quality tier.
    pub quality_tier: QualityTier,
}

/// Bidirectional musical control intent sent from UI, game engine, or modifier to the Director.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "intent", rename_all = "kebab-case")]
pub enum MusicalIntent {
    /// Enable or pause automatic form traversal.
    #[serde(rename_all = "camelCase")]
    SetTraversal {
        /// `true` to allow autonomous graph traversal, `false` to loop current node.
        enabled: bool,
    },
    /// Ramp a named expression axis (`"energy"`, `"density"`, `"tension"`, `"warmth"`, or `"custom:<name>"`).
    #[serde(rename_all = "camelCase")]
    SetExpression {
        /// Axis identifier.
        axis: String,
        /// Clamped target value in `[0.0, 1.0]`.
        value: f32,
        /// Smoothing ramp duration in rational ticks.
        ramp_ticks: u64,
    },
    /// Cast a weighted vote toward a destination node.
    #[serde(rename_all = "camelCase")]
    VoteTransition {
        /// Target node ID or `"SILENCE"`.
        target_id: String,
        /// Non-negative vote weight.
        weight: f32,
        /// Optional diagnostic reason string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Hold the current node's safe loop until released.
    #[serde(rename_all = "camelCase")]
    LatchHold {
        /// `true` to engage hold loop, `false` to release.
        latched: bool,
    },
    /// Request the shortest valid resolution path to `"SILENCE"` or final cadence.
    Resolve,
    /// Prefer a maximum realization ladder index (`0` = highest generative rung).
    #[serde(rename_all = "camelCase")]
    SetRealizationPreference {
        /// Preferred starting rung index.
        preferred_rung: usize,
    },
}

/// Wire messages of the universal 4-step Layer-3 `Materialization` handshake.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "kebab-case")]
pub enum MaterializationMessage {
    /// Step 1 (Director -> Generator): Offer an upcoming musical span for `rung_index`.
    #[serde(rename_all = "camelCase")]
    OfferHorizon {
        /// Monotonic materialization request ID.
        request_id: u64,
        /// Ladder rung index offered (`0..ladder_len`).
        rung_index: usize,
        /// Cutoff tick on the source node by which staging MUST complete.
        cutoff_tick: u64,
        /// Cutoff wall-clock presentation timestamp in nanoseconds.
        cutoff_presentation_ns: u64,
        /// Musical boundary-value conditioning packet.
        conditioning: MusicalConditioningPacket,
    },
    /// Step 2a (Generator -> Director): Acknowledge and estimate completion time.
    #[serde(rename_all = "camelCase")]
    AckLeadTime {
        /// Matching request ID.
        request_id: u64,
        /// Estimated completion timestamp in nanoseconds.
        estimated_ready_ns: u64,
    },
    /// Step 2b (Generator -> Director): Decline unsupported rung so Director immediately tries `rung_index + 1`.
    #[serde(rename_all = "camelCase")]
    DeclineUnsupported {
        /// Matching request ID.
        request_id: u64,
    },
    /// Step 3 (Generator -> Director): Pre-pinned buffer/score staged strictly before `cutoff_tick`.
    #[serde(rename_all = "camelCase")]
    StageReady {
        /// Matching request ID.
        request_id: u64,
        /// Opaque pre-pinned asset/buffer handle.
        handle: String,
        /// Verified musical span materialized in ticks.
        verified_span: TickSpan,
    },
    /// Step 4 (Director -> Audio Graph): Final atomic decision at `cutoff_tick`.
    #[serde(rename_all = "camelCase")]
    Resolution(MaterializationOutcome),
}

/// Atomic cutoff decision produced by [`MaterializationSession`] at or before `cutoff_tick`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum MaterializationOutcome {
    /// Staged realization committed sample-accurately at `start_output_frame`.
    #[serde(rename_all = "camelCase")]
    CommitAtCutoff {
        /// Request ID committed.
        request_id: u64,
        /// Rung index committed.
        rung_index: usize,
        /// Staged buffer/score handle.
        handle: String,
        /// Hardware output frame of cutoff.
        start_output_frame: u64,
    },
    /// Higher rung declined, missed deadline, or shed under load: immediately fall back to `fallback_rung_index`.
    #[serde(rename_all = "camelCase")]
    ShedDownLadder {
        /// Request ID shed.
        request_id: u64,
        /// Failed or declined rung index.
        failed_rung_index: usize,
        /// Next ready lower rung index (`BakedAudio` or `ParametricJoin`).
        fallback_rung_index: usize,
    },
    /// Only viable external rung was late and a protective `safe_loop_span` exists on the current node.
    #[serde(rename_all = "camelCase")]
    HoldSafeLoop {
        /// Request ID delayed.
        request_id: u64,
        /// Safe loop tick span repeated without audio dropout.
        loop_span: TickSpan,
    },
}

/// State of an in-flight 4-step [`MaterializationSession`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionState {
    /// Step 1 sent; awaiting `AckLeadTime`, `DeclineUnsupported`, or `StageReady`.
    Offered,
    /// Step 2 acknowledged with estimated ready timestamp.
    Acknowledged {
        /// Generator's estimated completion timestamp in ns.
        estimated_ready_ns: u64,
    },
    /// Step 3 complete: all PCM/score data pre-pinned in memory prior to cutoff.
    Staged {
        /// Opaque buffer/score handle ready to commit.
        handle: String,
        /// Verified musical tick span.
        verified_span: TickSpan,
    },
    /// Step 4 finalized.
    Resolved(MaterializationOutcome),
}

/// Deterministic 4-step Layer-3 `Materialization` handshake state machine.
///
/// Enforces the All-or-Nothing Pre-Pinned rule: a realization rung is committed at
/// `cutoff_tick` **if and only if** `StageReady` arrived strictly prior to `cutoff_tick`
/// with a span covering `expected_span_ticks` and active [`QualityTier`] permits it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaterializationSession {
    request_id: u64,
    rung_index: usize,
    ladder_len: usize,
    expected_span_ticks: u64,
    cutoff_tick: u64,
    cutoff_presentation_ns: u64,
    fallback_rung_index: Option<usize>,
    safe_loop_span: Option<TickSpan>,
    state: SessionState,
}

/// Configuration parameters for starting Step 1 (`OfferHorizon`) of a [`MaterializationSession`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaterializationOfferConfig {
    /// Monotonic request ID.
    pub request_id: u64,
    /// Offered rung index (`0..ladder_len`).
    pub rung_index: usize,
    /// Total rungs in the realization ladder.
    pub ladder_len: usize,
    /// Minimum musical duration required in ticks.
    pub expected_span_ticks: u64,
    /// Cutoff tick on the active node by which staging MUST complete.
    pub cutoff_tick: u64,
    /// Cutoff presentation timestamp in nanoseconds.
    pub cutoff_presentation_ns: u64,
    /// Ready baseline fallback rung index (`BakedAudio` or `ParametricJoin`) if any.
    pub fallback_rung_index: Option<usize>,
    /// Protective repeat loop span on the active node if no lower fallback exists.
    pub safe_loop_span: Option<TickSpan>,
}

impl MaterializationSession {
    /// Starts Step 1 (`OfferHorizon`) from a [`MaterializationOfferConfig`].
    #[must_use]
    pub fn offer(cfg: MaterializationOfferConfig) -> Self {
        Self {
            request_id: cfg.request_id,
            rung_index: cfg.rung_index,
            ladder_len: cfg.ladder_len,
            expected_span_ticks: cfg.expected_span_ticks,
            cutoff_tick: cfg.cutoff_tick,
            cutoff_presentation_ns: cfg.cutoff_presentation_ns,
            fallback_rung_index: cfg.fallback_rung_index,
            safe_loop_span: cfg.safe_loop_span,
            state: SessionState::Offered,
        }
    }

    /// Current session state.
    #[must_use]
    pub const fn state(&self) -> &SessionState {
        &self.state
    }

    /// Processes Step 2a (`AckLeadTime`). If `estimated_ready_ns > cutoff_presentation_ns` and a
    /// lower fallback rung exists, sheds immediately without waiting for cutoff.
    pub fn on_ack_lead_time(&mut self, estimated_ready_ns: u64) -> Option<MaterializationOutcome> {
        if matches!(self.state, SessionState::Resolved(_)) {
            return None;
        }
        if estimated_ready_ns > self.cutoff_presentation_ns
            && let Some(fallback) = self.fallback_rung_index
        {
            let outcome = MaterializationOutcome::ShedDownLadder {
                request_id: self.request_id,
                failed_rung_index: self.rung_index,
                fallback_rung_index: fallback,
            };
            self.state = SessionState::Resolved(outcome.clone());
            return Some(outcome);
        }
        self.state = SessionState::Acknowledged { estimated_ready_ns };
        None
    }

    /// Processes Step 2b (`DeclineUnsupported`), immediately advancing down the realization ladder.
    pub fn on_decline(&mut self) -> MaterializationOutcome {
        let outcome = if let Some(fallback) = self.fallback_rung_index {
            MaterializationOutcome::ShedDownLadder {
                request_id: self.request_id,
                failed_rung_index: self.rung_index,
                fallback_rung_index: fallback,
            }
        } else if self.rung_index + 1 < self.ladder_len {
            MaterializationOutcome::ShedDownLadder {
                request_id: self.request_id,
                failed_rung_index: self.rung_index,
                fallback_rung_index: self.rung_index + 1,
            }
        } else {
            MaterializationOutcome::HoldSafeLoop {
                request_id: self.request_id,
                loop_span: self.safe_loop_span.unwrap_or(TickSpan {
                    start_tick: 0,
                    end_tick: self.expected_span_ticks.max(1),
                }),
            }
        };
        self.state = SessionState::Resolved(outcome.clone());
        outcome
    }

    /// Processes Step 3 (`StageReady`) when received at `arrival_tick`.
    ///
    /// Late arrivals (`arrival_tick >= cutoff_tick`) or truncated spans (`len_ticks < expected_span_ticks`)
    /// are refused so partial/un-pinned audio can never enter the hardware callback.
    pub fn on_stage_ready(
        &mut self,
        handle: String,
        verified_span: TickSpan,
        arrival_tick: u64,
    ) -> bool {
        if matches!(self.state, SessionState::Resolved(_)) {
            return false;
        }
        if arrival_tick >= self.cutoff_tick || verified_span.len_ticks() < self.expected_span_ticks
        {
            return false;
        }
        self.state = SessionState::Staged {
            handle,
            verified_span,
        };
        true
    }

    /// Finalizes Step 4 at `cutoff_tick`, producing an atomic [`MaterializationOutcome`].
    pub fn evaluate_at_cutoff(
        &mut self,
        start_output_frame: u64,
        quality_tier: QualityTier,
    ) -> MaterializationOutcome {
        if let SessionState::Resolved(existing) = &self.state {
            return existing.clone();
        }
        let outcome = match (&self.state, quality_tier) {
            // Under BypassDsp load-shedding, generative rungs shed down to baseline if available.
            (_, QualityTier::BypassDsp) if self.fallback_rung_index.is_some() => {
                MaterializationOutcome::ShedDownLadder {
                    request_id: self.request_id,
                    failed_rung_index: self.rung_index,
                    fallback_rung_index: self.fallback_rung_index.unwrap_or(self.rung_index),
                }
            }
            (SessionState::Staged { handle, .. }, _) => MaterializationOutcome::CommitAtCutoff {
                request_id: self.request_id,
                rung_index: self.rung_index,
                handle: handle.clone(),
                start_output_frame,
            },
            _ => {
                if let Some(fallback) = self.fallback_rung_index {
                    MaterializationOutcome::ShedDownLadder {
                        request_id: self.request_id,
                        failed_rung_index: self.rung_index,
                        fallback_rung_index: fallback,
                    }
                } else {
                    MaterializationOutcome::HoldSafeLoop {
                        request_id: self.request_id,
                        loop_span: self.safe_loop_span.unwrap_or(TickSpan {
                            start_tick: 0,
                            end_tick: self.expected_span_ticks.max(1),
                        }),
                    }
                }
            }
        };
        self.state = SessionState::Resolved(outcome.clone());
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn quality_tier_demotes_instantly_and_waits_10s_cooldown_before_promotion() {
        let mut mon = QualityTierMonitor::new();
        assert_eq!(mon.tier(), QualityTier::Full);
        // 42% budget (> 35% ceiling) -> immediate demotion to Reduced.
        assert_eq!(mon.observe_block(420, 1_000_000), QualityTier::Reduced);
        // Recovering to 10% budget 5 seconds later must NOT promote yet (anti-flutter hysteresis).
        assert_eq!(mon.observe_block(100, 5_001_000_000), QualityTier::Reduced);
        // At +10.001s, promotes back to Full.
        assert_eq!(mon.observe_block(100, 10_002_000_000), QualityTier::Full);
        // Hard stall (1000 permille) jumps straight to BypassDsp.
        assert_eq!(
            mon.observe_block(1_200, 11_000_000_000),
            QualityTier::BypassDsp
        );
    }

    #[test]
    fn materialization_commits_when_staged_before_cutoff_and_sheds_when_late_or_declined() {
        let mut ok_sess = MaterializationSession::offer(MaterializationOfferConfig {
            request_id: 7,
            rung_index: 0,
            ladder_len: 2,
            expected_span_ticks: 3_840,
            cutoff_tick: 15_360,
            cutoff_presentation_ns: 2_000_000_000,
            fallback_rung_index: Some(1),
            safe_loop_span: None,
        });
        assert!(ok_sess.on_ack_lead_time(1_500_000_000).is_none());
        assert!(ok_sess.on_stage_ready(
            "buf-07".to_string(),
            TickSpan {
                start_tick: 0,
                end_tick: 3_840
            },
            14_400
        ));
        assert_eq!(
            ok_sess.evaluate_at_cutoff(96_000, QualityTier::Full),
            MaterializationOutcome::CommitAtCutoff {
                request_id: 7,
                rung_index: 0,
                handle: "buf-07".to_string(),
                start_output_frame: 96_000,
            }
        );

        // Late arrival at cutoff_tick is refused and sheds cleanly to rung 1.
        let mut late_sess = MaterializationSession::offer(MaterializationOfferConfig {
            request_id: 8,
            rung_index: 0,
            ladder_len: 2,
            expected_span_ticks: 3_840,
            cutoff_tick: 15_360,
            cutoff_presentation_ns: 2_000_000_000,
            fallback_rung_index: Some(1),
            safe_loop_span: None,
        });
        assert!(!late_sess.on_stage_ready(
            "buf-late".to_string(),
            TickSpan {
                start_tick: 0,
                end_tick: 3_840
            },
            15_360
        ));
        assert_eq!(
            late_sess.evaluate_at_cutoff(96_000, QualityTier::Full),
            MaterializationOutcome::ShedDownLadder {
                request_id: 8,
                failed_rung_index: 0,
                fallback_rung_index: 1,
            }
        );

        // Only viable external rung late with safe_loop_span -> HoldSafeLoop.
        let safe_span = TickSpan {
            start_tick: 3_840,
            end_tick: 11_520,
        };
        let mut hold_sess = MaterializationSession::offer(MaterializationOfferConfig {
            request_id: 9,
            rung_index: 0,
            ladder_len: 1,
            expected_span_ticks: 3_840,
            cutoff_tick: 15_360,
            cutoff_presentation_ns: 2_000_000_000,
            fallback_rung_index: None,
            safe_loop_span: Some(safe_span),
        });
        assert_eq!(
            hold_sess.evaluate_at_cutoff(96_000, QualityTier::Full),
            MaterializationOutcome::HoldSafeLoop {
                request_id: 9,
                loop_span: safe_span,
            }
        );
    }
}
