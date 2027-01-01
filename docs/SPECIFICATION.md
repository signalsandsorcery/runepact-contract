# Runepact 1.0 Open Musical Protocol Specification

**Version:** `1.0.0`  
**Specification License:** Dual-licensed under the **Open Web Foundation Final Specification Agreement 1.0 (OWFa 1.0)** and **Creative Commons CC0 1.0 Universal (Public Domain Dedication)**.  
**Reference Crates (`runepact-core`, `runepact-wire`, `runepact-container`):** **MIT License** (`#![no_std]`, `#![forbid(unsafe_code)]`).

---

## 1. Scope & Design Principles

Runepact 1.0 is an open, vendor-neutral musical protocol and container specification for non-linear, adaptive, and generative music. Inspired by the longevity of MIDI 1.0, Runepact separates timeless musical structure from synthesis engines, audio codecs, and neural model implementations across four strictly decoupled layers:

1. **Layer 1 · `runepact-core` (Timeless Musical Ontology):** Pure rational musical ticks (`ticksPerQuarter`, canonical `960` PPQ), piecewise tempo curves (`milliBpm`), additive meters, 12-TET and microtonal `HarmonicMap` lattices, pre-computed `occupancy` windows (`vocalWindows`, `subBassWindows`, `drumTransientTicks`), extensible ensemble `RoleId`s, normalized `[0.0, 1.0]` `ExpressionAxes`, directed form hypergraphs (`"SILENCE"` boundary sentinel), and the artist's constitutional `pact`. Zero physical PCM frame counts or codec block sizes appear in Layer 1.
2. **Layer 2 · `runepact-core` (`RealizationSpec` Ladders):** Ordered `1..K` fallback rungs per node or edge:
   - `realtime-generative` (live causal synthesis over the conditioning bus)
   - `aot-generative` (ahead-of-time `MusicalConditioningPacket` boundary-value problem)
   - `symbolic-score` (rational-tick note/MPE events + abstract `patchFamily`)
   - `baked-audio` (codec-tagged slices where sample rates, de-click trims, and `flac`-only `4096`-frame chunk alignment live)
   - `parametric-join` (zero-byte beat-aligned `equal-power`, `linear`, or `hard-cut` join). Use `linear` where both sides have the same music under the join, as scenes that follow each other do: `equal-power` is 3 dB louder there. `runepact-reader` joins two scenes that no edge names with a `linear` fade of 10 ms
   Vendor-specific parameters live strictly inside `"vendor": { "<reverse-dns>": { ... } }` (`SysEx` isolation) and are safely ignorable by every other producer and consumer.
3. **Layer 3 · `runepact-wire` (Live Bidirectional Protocol):** Transport-independent messages and state machines (`HorizonClock`, `MusicalIntent`, 4-stage `QualityTier` load-shedding with 10-second anti-flutter promotion cooldown, and the 4-step `MaterializationSession` handshake: `OfferHorizon -> AckLeadTime / DeclineUnsupported -> StageReady -> CommitAtCutoff | ShedDownLadder | HoldSafeLoop`).
4. **Layer 4 · `runepact-container` (Container & Seed Profiles):**
   - **Profile A (`.sasplay` Progressive Stored ZIP):** Uncompressed (`method = 0`) PKZIP archive with `manifest.json` first, SHA-256 + 1-MiB progressive `chunkSha256` verification on all referenced `BakedAudioAsset` members, and forward-compatible skipping of unreferenced optional archive members.
   - **Profile B (`.sasseed` Pure Symbolic / Generative Seed):** UTF-8 JSON document `<= 50 KiB` (`51,200` bytes) containing zero `baked-audio` rungs.

---

## 2. Five Extensibility & Interoperability Rules

1. **`extensionsUsed` vs. `extensionsRequired`:** Consumers MUST reject any document declaring an entry in `extensionsRequired` that the consumer does not support (`UNSUPPORTED_REQUIRED_EXTENSION`). Consumers MUST ignore unrecognized entries in `extensionsUsed` and fall back down the Layer-2 realization ladder.
2. **Forward-Compatible Unknown-Field & Unknown-Member Skipping:** `verify_reader` MUST allow unknown JSON fields and unreferenced `.sasplay` ZIP archive members (such as spatial HRTFs, visual shader tracks, or auxiliary metadata) while strictly verifying SHA-256 digests on all referenced `BakedAudioAsset` files.
3. **Codec Isolation:** `firstSample % 4096 == 0` alignment applies **only** to `baked-audio` assets with `codec == "flac"`, never to `opus`, `qoa`, `wav`, or symbolic rungs.
4. **Reader vs. Writer Validation Asymmetry:**
   - `verify_reader(work, supported_extensions)` validates playback safety and forward compatibility.
   - `verify_writer(work)` enforces strict authoring hygiene: exact protocol version `"1.0.0"`, every `extensionsRequired` entry also listed in `extensionsUsed`, and at least one universal baseline fallback (`baked-audio` or `parametric-join`) on every ladder unless `extensionsRequired` is non-empty.
5. **Two-Implementation Conformance Vectors:** Language-agnostic vectors under `conformance/v1_open_protocol/` (`golden/`, `forward-compat/`, `ladder-fallback/`, `hostile/`) are verified independently by the Rust `runepact-core` suite and the zero-dependency Python `python/runepact_v1_open.py` validator.
6. **Baseline Multi-Bus Mixing & Default Traversal Order:** When a selected `baked-audio` realization contains multiple role-bus assets (`busLayout: "role-buses"`), baseline stereo consumers MUST sum all active role-bus assets in phase (clamping to sample bounds) rather than playing only the first asset. When `defaultRoute` is omitted, baseline hands-off playback MUST start at `entryNode`, follow outgoing non-self edges (`to != "SILENCE"`), and append any remaining unvisited nodes in `nodes` declaration order.

---

## 3. Normative Error Codes

| Layer | Code | Trigger |
|---|---|---|
| Core | `UNSUPPORTED_PROTOCOL_VERSION` | Major version != `1.` (reader) or != `"1.0.0"` (writer) |
| Core | `UNSUPPORTED_REQUIRED_EXTENSION` | Consumer lacks an entry in `extensionsRequired` |
| Core | `REQUIRED_EXTENSION_NOT_DECLARED_IN_USED` | Writer omitted an `extensionsRequired` entry from `extensionsUsed` |
| Core | `INVALID_MUSICAL_TIME` | Invalid `ticksPerQuarter`, `milliBpm`, meter denominator, additive groupings, or zero `lengthTicks` |
| Core | `INVALID_GRAPH_TOPOLOGY` | Empty nodes, duplicate IDs, node named `"SILENCE"`, unknown `entryNode`/endpoint, or `SILENCE -> SILENCE` edge |
| Core | `EXPRESSION_OUT_OF_RANGE` | Expression axis, contour value, velocity, or tension outside `[0.0, 1.0]` |
| Core | `INVALID_TIMELINE_WINDOW` | Chord span, `safeLoopSpan`, `vocalWindows`, or `drumTransientTicks` outside `[0, lengthTicks]` |
| Core | `INVALID_REALIZATION_LADDER` | Empty ladder, `HardCut` with non-zero overlap, or missing baseline rung on strict writer check |
| Core | `INVALID_BAKED_AUDIO_BINDING` | Zero sample rate/frames, malformed SHA-256, or `flac` `firstSample % 4096 != 0` |
| Core | `UNKNOWN_CUE_MARKER` | `cue` edge quantization references a cue absent on `from` |
| Container | `BAKED_AUDIO_FORBIDDEN_IN_SEED` | `.sasseed` document contains a `baked-audio` rung |
| Container | `SEED_SIZE_LIMIT_EXCEEDED` | `.sasseed` document exceeds `51,200` bytes (`50 KiB`) |
| Container | `MISSING_REFERENCED_MEMBER` | `.sasplay` archive lacks `manifest.json` or a referenced `BakedAudioAsset` URI |
| Container | `ASSET_HASH_MISMATCH` | Referenced `BakedAudioAsset` SHA-256 or 1-MiB `chunkSha256` mismatch |
| Container | `INVALID_MEMBER_PATH` | Path traversal (`..`, leading `/`, `\`) or duplicate archive member |
