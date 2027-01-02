# Changelog

Changes to the `.sasplay` format and to `runepact`, its Rust parser and validator. Both are drafts: a minor release may change them.

## Unreleased

### Added

- The optional extension `runepact.visual.v1`: a scene's still, loop and part of a film, and how the film joins at a
  transition ([`docs/extensions/runepact.visual.v1.md`](docs/extensions/runepact.visual.v1.md)). Format 3's schema takes it; no sound
  depends on it, and a reader that does not know it plays the song as before.
- `runepact-reader`: `open` reads Runepact 1.x songs beside versions 2 and 3.
- `runepact-reader`: `open_streaming` plays a song from any source that can be read at a place (`ReadAt`), such as a file or a
  game's package, and keeps a limited amount of sound in memory.
- `runepact-reader` and `runepact-writer`: a scene or a join can have stems (`multi-stem-v1`), and they can be QOA
  (`qoa-stems-v1`).
- `runepact-reader`: a scene's tags, energy, valence, beats, pickup and tail. `runepact-writer` writes them with
  `write_with_meta`.
- `runepact-core`, `runepact-wire` and `runepact-container`, three new crates, not on crates.io yet: the layers of Runepact 1.0,
  without `std`.
- `python/`: a package and a command that make and check `.sasplay` songs of version 3 and 1.0, with nothing but Python 3.10.
- `runepact-mir`, a new crate, not on crates.io yet: measures a song's scenes for the `expression` and `occupancy` of a
  Runepact work, in ticks and without a model. Vocal windows and drum strikes come only from a voice and drums given by
  themselves. The numbers are the same bits on every computer and in a browser.
- `runepact-reader`: `Song::pact` and `StreamingSong::pact` tell what the artist lets others do with a song: speak over it,
  process it, steer it, change its harmony. Before, a player could not know. The format is the same.
- `runepact-reader`: `open_streaming` and `open_streaming_lazy` read Runepact 1.x songs. Before, only `open` did. The lazy one
  reads the directory and the manifest, and then each member a piece of 1 MiB at a time, checked against its `chunkSha256`
  before anything of it is decoded. A scene that is the sum of several members, and a join that is a fade, are made when
  they are asked for, sample for sample as `open` makes them. They are entries with an empty path.
- `runepact-reader`: `open_streaming_unlooped_with` also opens a song of one scene without reading its sound, so that it can
  begin while it is still arriving. How the scene meets itself is then the player's to find, with the new `SeamScan`, from
  the sound as it comes.
- `runepact-reader`: `open_streaming_lazy` reads a large song a chunk at a time, by the rules of the kit's `chunked_reader.py`,
  so that it can begin while it is still arriving. Before, opening read a frame of every chunk of the song, and the first
  sample of a scene needed the whole scene. Each chunk is checked before anything of it is decoded. One is held, at most
  1 MiB. Songs that are not large, and songs with stems, are read as before.
- The conformance kit's guide has a sentence for the listener for every refusal code, and its tools explain their arguments
  with `-h`. The songs of the kit are the same.
- `runepact-writer`, a new crate, not on crates.io yet: writes a `.sasplay` song of format version 3 from its scenes as
  samples, its order, the passage a listener may repeat and any joins of your own. The other joins are fades of 10 ms, the
  same as the conformance kit's. The file is read by `runepact-reader` before you get it. It writes no provenance records.
  `QUIET_FRAMES` says how far `quiet_ends` reaches, so that an app need not keep that number a second time.
- `runepact-writer` writes a song in about a sixth of the time, with the same bytes: the FLAC encoder below it is faster.
- The READMEs say what reads and writes the songs of today, and `runepact`, the parser of the first draft, has one of
  its own. Their examples are tests.

- A song may have several sounds for the same way between two scenes, so that it need not sound the same each time. In
  version 3 they are a treatment's `alternateOverlapAssets`, in a song that lists `large-archive-v1`; in Runepact 1.x they are
  edges with the same `from` and `to`. `runepact-reader` gives them in the song's order with `Song::alternates` and
  `StreamingSong::alternates`, and reads them with `StreamingSong::read_alternate_frames`.

### Changed

- `runepact-reader`: where a Runepact 1.x song has several edges between the same scenes, `join` is the first of them. It was
  the last, and the others were lost.
- `runepact-reader`: in a Runepact 1.x song, a jump between two scenes that no edge names is a linear fade of 10 ms. It was an
  equal-power one, which is 3 dB louder where both scenes have the same music there.
- A join of a large song may be 960,000 frames long, 20 seconds (it was 499,999). The kit's `large_archive.py` packs such a
  bridge; it refused the WAV of one.
- `runepact-writer`: a join of more than 499,999 frames makes any song a large one. A short song of three scenes with such a
  join was refused.
- The Python kit's `pack --scene` takes a Windows path with its drive, such as `a:C:\songs\a.wav:120`.
- `runepact-reader` refuses a version 3 song whose members do not lie in the order of play, with the new code
  `ARCHIVE_NOT_IN_PLAY_ORDER`. It took such a song before.

## runepact-reader 0.1.0 (2026-12-24)

First release of `runepact-reader`, which reads a whole `.sasplay` song. The library `runepact` is unchanged since 0.1.0.

### Added

- A conformance kit in `conformance/`, for checking other players and exporters. It is not part of the crate.

### Changed

- `runepact-reader` takes `scriptorium-flac` by its commit, no longer by a path to a folder beside this repository, so it
  builds from this repository alone. From crates.io it takes version 0.3.0.
- `runepact-reader`: the archive's checksums are checked four times as fast. What is refused, and why, is the same.

### Fixed

- `runepact-reader`, where a `usize` has 32 bits (a browser, a 32-bit phone): a directory or a member whose place and size
  add up past 4 GiB made it panic. It is damage now, as everywhere else.
- `runepact-reader`: on the same machines a Stay past frame 4,294,967,295 was read as another one. It is damage now.

## 0.1.0 (2026-12-19)

First release: the parser and validator for the `0.1.0-draft` manifest.
