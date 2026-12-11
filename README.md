# Signals & Sorcery Interactive Music Contract (`.sasplay`)

**The open, versioned format for nonlinear and interactive music exported by Signals & Sorcery Studio and played by Minstrel, Web players, and game engines.**

**Status: Draft (`0.1.0`) — open for format evolution during M0/M3 benchmarking.**

## Design Goals

1. **Streaming-first for remote networks:** Supports both loose remote stem URLs (with `Range` coalescing) and time-interleaved chunk containers, with `manifest.json` readable in a single initial fetch.
2. **Exact musical timing:** Themes and bridges carry `orrery-time` tempo/meter maps, exit grids (`beat`, `bar`, `bars(n)`, `cue`, `immediate`), pre-entry pickups, and post-exit decay tails.
3. **Interactive & Passive:** Encodes both explicit interaction triggers/RTPC macros *and* autonomous weighted progression rules so a song plays coherently with a phone locked in a pocket.

## Licence

MIT. See [LICENSE](LICENSE).
