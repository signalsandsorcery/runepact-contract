# Signals & Sorcery Interactive Music Contract (`.sasplay`)

<a href="https://github.com/signalsandsorcery/studio"><img src="https://raw.githubusercontent.com/signalsandsorcery/studio/60cc73241a7406a4a0564e6053d763034f7464d7/sas-app/assets/icon.svg" alt="Blue Signals &amp; Sorcery Studio icon" width="96"></a>

**An open, versioned format for nonlinear and interactive music, designed for Studio exports and playback in Minstrel, web players and game engines.**

**Status: Draft (`0.1.0`) — open for format evolution during M0/M3 benchmarking.**

[Version 1 schema](v1/schema.json) · [Validator fixtures](fixtures/) · [Studio](https://github.com/signalsandsorcery/studio) · [Minstrel](https://github.com/signalsandsorcery/minstrel-audio-player) · [Grimoire](https://github.com/signalsandsorcery/grimoire-daw-engine)

## Design Goals

1. **Streaming-first for remote networks:** Supports both loose remote stem URLs (with `Range` coalescing) and time-interleaved chunk containers, with `manifest.json` readable in a single initial fetch.
2. **Exact musical timing:** Themes and bridges carry `orrery-time` tempo/meter maps, exit grids (`beat`, `bar`, `bars(n)`, `cue`, `immediate`), pre-entry pickups, and post-exit decay tails.
3. **Interactive & Passive:** Encodes both explicit interaction triggers/RTPC macros *and* autonomous weighted progression rules so a song plays coherently with a phone locked in a pocket.

## Planned scene and song addressing

The first Lab export phase packages one song. It carries rendered scene and transition assets, musical timing, directed endpoints, and an arranged scene order when provided. Each ordered pair of distinct scenes has its own transition. Silence is an explicit endpoint for each entrance and exit. With scenes A and B there are six required transitions, including both directions between A and B.

The second phase adds multiple songs per project. Song-level transitions identify authored exit and entry points. Scene-level transitions can name a scene in another song by its song and scene identities. The reader must resolve either kind of destination without relying on display names. These are planned requirements for versioned changes. The published draft schema and its compatibility rules are the current contract. [Lab workflow](https://signalsandsorcery.com/app/#from-studio-to-lab)

## Check the validator

The Rust workspace contains a parser and validator. With Rust 1.99.1 or later, run the fixture tests from the repository root.

```sh
cargo test --locked -p sas-interactive-contract
```

## Licence

MIT. See [LICENSE](LICENSE).
