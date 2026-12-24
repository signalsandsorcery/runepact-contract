# Changelog

Changes to the `.sasplay` format and to `runepact`, its Rust parser and validator. Both are drafts: a minor release may change them.

## runepact-reader 0.1.0 (2026-12-24)

First release of `runepact-reader`, which reads a whole `.sasplay` song. The library `runepact` is unchanged since 0.1.0.

### Added

- A conformance kit in `conformance/`, for checking other players and exporters. It is not part of the crate.

### Changed

- `runepact-reader` takes `scriptorium-flac` by its commit, no longer by a path to a folder beside this repository, so it
  builds from this repository alone. From crates.io it takes version 0.3.0.

### Fixed

- `runepact-reader`, where a `usize` has 32 bits (a browser, a 32-bit phone): a directory or a member whose place and size
  add up past 4 GiB made it panic. It is damage now, as everywhere else.
- `runepact-reader`: on the same machines a Stay past frame 4,294,967,295 was read as another one. It is damage now.

## 0.1.0 (2026-12-19)

First release: the parser and validator for the `0.1.0-draft` manifest.
