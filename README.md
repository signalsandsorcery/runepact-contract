# Runepact: the `.sasplay` song format

<p align="center">
  <img src="docs/images/interactive-music.png" alt="A musical score branches into two paths and rejoins on an open book" width="100%">
</p>

**A song that can change while it plays, in one file: its scenes, the transitions between them, and the order the artist chose.**

Part of [Signals & Sorcery](https://signalsandsorcery.com/), a platform for creating and playing interactive music. A `.sasplay` file is what passes from the authoring app to a player. Runepact is the name of this repository and of its Rust crates.

A listener who does nothing hears the song as it was arranged. A player may also let the listener stay in a part, go to another scene, or let the song wander. The file can hold a transition for each way from one scene to another, so that such a change is not a hard cut.

**Status: draft.** The format has a version number, and a reader refuses a version it does not know. It may still change until it is called 1.0.

## What is here

| | For what |
|---|---|
| [`runepact-reader`](crates/runepact-reader) | Open a song. Checks the file, every hash and every transition, and decodes the audio. Reads format versions 2 and 3 ([v3 JSON Schema](v3/schema.json)), and songs of the [1.0 protocol](docs/SPECIFICATION.md) whose scenes have 48 kHz FLAC audio. |
| [`runepact-writer`](crates/runepact-writer) | Make a song from scenes as samples (`auto_stay`, `equal_power_join`, `write_with_meta`, and `render_for_duration` for exact-length video/cue cuts). Writes format version 3 ([v3 JSON Schema](v3/schema.json)). |
| [`runepact-mir`](crates/runepact-mir) | Measure scenes: energy, density, tension and warmth, and when drums, voice and sub-bass sound, in ticks. The same bits on every computer and in a browser. |
| [`python/runepact`](python/) | Zero-dependency Python SDK & CLI (`python3 -m runepact pack / inspect / cut`) so third-party AI audio generators, stem splitters, and DAW scripts can emit verified `.sasplay` archives in 10 lines of Python. |
| [`transition-conditioning`](v3/transition-conditioning.schema.json) | Model-agnostic JSON Schema (*"AI as the Seam"*) for pluggable third-party transition and inpaint generators. |
| [Conformance kit](conformance/) | 52 generated songs to check a reader of your own: eight that play, and 44 that must be refused, each with its code. |
| [`runepact`](crates/runepact) | The parser of an earlier draft, a [JSON manifest](v1/schema.json) (version 1) with separate files for each part. It does not open the songs of Lab. |

## Format versions (v1 vs v3)

- **Version 3 ([`v3/schema.json`](v3/schema.json))** is the current `.sasplay` published song format: a single stored-ZIP archive holding `manifest.json` (`proposalVersion: 3`) and 48 kHz 16-bit stereo FLAC audio members. Plain songs hold 3 scenes (16 archive members); songs listing `large-archive-v1` hold 1 to 15 scenes with chunked FLAC hashes and optional `provenance.json`.
- **Version 2** uses the same stored-ZIP manifest structure with WAV audio members instead of FLAC. `runepact-reader` still opens version 2 archives.
- **Version 1 ([`v1/schema.json`](v1/schema.json))** is a historical multi-stem loose-file draft (`contractVersion: "0.1.0-draft"`) parsed by the `runepact` crate. It is separate from the playable `.sasplay` format.
- **Protocol 1.0 ([`docs/SPECIFICATION.md`](docs/SPECIFICATION.md))** is a newer, wider design (`protocolVersion: "1.0.0"`), not the version 1 above. In this repository, `runepact-reader` reads its `.sasplay` songs, whole and while they arrive; the release on crates.io does not yet.
- **Optional extensions** add to a song without changing how it sounds: [`runepact.visual.v1`](docs/extensions/runepact.visual.v1.md) gives a scene a still, a loop and its part of a film.
- **Note on extensions:** Published/player songs in this format are `.sasplay` stored-ZIP archives; authoring project files use `.sasproj`.

## Open a song

```rust,no_run
let bytes = std::fs::read("song.sasplay")?;
let song = runepact_reader::open(&bytes)?;
for &place in &song.order {
    let scene = &song.scenes[place];
    let seconds = scene.clip.frames() as f64 / f64::from(runepact_reader::RATE);
    println!("{}: {seconds:.1} s", scene.name);
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

`open` checks everything before it returns: a song that it gives back can be played without another check. A song that it refuses names one code, such as `MEMBER_HASH_MISMATCH`. The codes are the same in every reader, so two players can be compared.

For your own project, take the reader by a commit of this repository:

```toml
[dependencies]
runepact-reader = { git = "https://github.com/signalsandsorcery/runepact-contract", rev = "<a commit>" }
```

To make a song, start with the example at the top of [`runepact-writer`](crates/runepact-writer/src/lib.rs).

## Where the songs come from, and what plays them

- [**Web Lab**](https://signalsandsorceryapi.com/lab/) exports and publishes songs in this format, in the browser.
- **Lab**, the desktop app, does too. This is new (December 2026): it is in the [source](https://github.com/signalsandsorcery/studio), and not yet in the installers of the [downloads page](https://signalsandsorcery.com/downloads/).
- [**Minstrel**](https://github.com/signalsandsorcery/minstrel-audio-player) plays them, as a Rust library.
- The [**song inspector**](https://signalsandsorcery.com/examples/song-inspector/) shows in your browser what is in a song. [**Song from text**](https://signalsandsorcery.com/examples/song-from-text/) writes one.

## Limits today

- One song in a file. A file with several songs, and transitions between songs, are planned.
- 48 kHz, stereo, 16 bits. Version 3 stores the audio as FLAC, version 2 as WAV.
- 1 to 15 scenes.
- A transition of up to 20 seconds (960,000 frames). One of more than 499,999 frames, about 10.4 seconds, needs a song that lists
  `large-archive-v1`; `runepact-writer` lists it by itself.
- Several sounds for the same way between two scenes also need `large-archive-v1`.

## Work on it

With the Rust version of [`rust-toolchain.toml`](rust-toolchain.toml), from the root of the repository:

```sh
cargo test --locked --workspace
```

[Changelog](CHANGELOG.md) · [Notes for contributors](AGENTS.md)

## Questions, bugs and changes

Ask in [Discussions](https://github.com/orgs/signalsandsorcery/discussions). Report a bug in [this repository's issues](https://github.com/signalsandsorcery/runepact-contract/issues).
Before you send a change, read [how to contribute](https://github.com/signalsandsorcery/.github/blob/main/CONTRIBUTING.md). A security problem goes by
[this way](https://github.com/signalsandsorcery/.github/blob/main/SECURITY.md), not into an issue.

## Licence

MIT. See [LICENSE](LICENSE).
