# Signals & Sorcery Interactive Music Contract (`.sasplay`)

<p align="center">
  <img src="docs/images/interactive-music.png" alt="A musical score branches into two paths and rejoins on an open book" width="540">
</p>

**An open, versioned format for nonlinear and interactive music, designed for exports from the Signals & Sorcery desktop app and playback in Minstrel, web players and game engines.**

Part of [Signals & Sorcery](https://signalsandsorcery.com/), a platform for creating and playing interactive music. A `.sasplay` file is what passes from the authoring app to the player. Runepact is the name of this repository and of its Rust crate.

**Draft `0.1.0-draft`.** The schema and validator are available for experiments. Studio currently exports fixed arrangements. Interactive export is in development.

[Version 1 schema](v1/schema.json) · [Validator fixtures](fixtures/) · [Studio](https://github.com/signalsandsorcery/studio) · [Minstrel](https://github.com/signalsandsorcery/minstrel-audio-player) · [Grimoire](https://github.com/signalsandsorcery/grimoire-daw-engine)

## How a song plays

The goal is a complete listening experience even when nobody touches a control. An artist can choose a default route through the song and offer alternate paths to the listener.

- **Local and streamed audio.** A song can combine packaged audio with remote assets. The player should verify and buffer both the transition and the start of the destination before committing to a change.
- **Musical timing.** If either part misses the decision deadline, repeat the current authorized loop and try again at the next musical boundary. A buffering loop should never consume a listener’s request to stay.
- **Compatibility.** These are playback goals. Use the linked schema and fixtures to check what the current validator accepts.

## Planned scene and song addressing

The first Lab export phase packages one song. It carries rendered scene and transition assets, musical timing, directed endpoints, and an arranged scene order when provided. Each ordered pair of distinct scenes has its own transition. Silence is an explicit endpoint for each entrance and exit. With scenes A and B there are six required transitions, including both directions between A and B.

The second phase adds multiple songs per project. Song-level transitions identify authored exit and entry points. Scene-level transitions can name a scene in another song by its song and scene identities. The reader must resolve either kind of destination without relying on display names. These are planned requirements for versioned changes. The published draft schema and its compatibility rules are the current contract. [Lab workflow](https://signalsandsorcery.com/app/#from-studio-to-lab)

## Check the validator

Releases are on [crates.io](https://crates.io/crates/runepact): `cargo add runepact`.

The Rust workspace contains a parser and validator. With Rust 1.99.1 or later, run the fixture tests from the repository root.

```sh
cargo test --locked -p runepact
```

## Licence

MIT. See [LICENSE](LICENSE).
