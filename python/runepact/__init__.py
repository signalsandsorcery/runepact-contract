"""Runepact Python SDK — zero-dependency `.sasplay` v3 packer, inspector, and duration cutter."""

from .pack import (
    FADE_FRAMES,
    QUIET_FRAMES,
    Pack,
    align_frames_to_ticks,
    auto_stay_window,
    cut_to_wav_bytes,
    equal_power_join,
    inspect_archive,
    quiet_ends,
)
from .flac import CHANNELS, RATE

__all__ = [
    "CHANNELS",
    "FADE_FRAMES",
    "Pack",
    "QUIET_FRAMES",
    "RATE",
    "align_frames_to_ticks",
    "auto_stay_window",
    "cut_to_wav_bytes",
    "equal_power_join",
    "inspect_archive",
    "quiet_ends",
]
