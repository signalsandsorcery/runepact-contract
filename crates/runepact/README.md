# runepact

**Reads and checks the first draft of the `.sasplay` manifest: a JSON file that names themes, their parts and the transitions between them.**

> **To open a song that was made with Signals & Sorcery Studio, use
> [`runepact-reader`](https://github.com/signalsandsorcery/runepact-contract/tree/main/crates/runepact-reader).** Such a
> song is one file with its audio inside (format version 2 or 3). This crate reads version 1, which is only a manifest.

Part of [Signals & Sorcery](https://signalsandsorcery.com/). It is for experiments with music that changes: a game that keeps its sounds as separate files, for example, and wants its themes and transitions written down in one place.

```rust
use runepact::{SasplayManifest, SyncMode};

let manifest = SasplayManifest::parse_and_validate(
    r#"{
        "contractVersion": "0.1.0-draft",
        "title": "Dungeon",
        "initialTheme": "explore",
        "containerLayout": "loose-files",
        "themes": {
            "explore": {
                "bpm": 110,
                "meter": { "numerator": 4, "denominator": 4 },
                "lengthTicks": 3840,
                "defaultSync": "bar",
                "stems": [{ "id": "pad", "role": "pads", "uri": "pad.wav", "codec": "wav" }]
            }
        },
        "transitions": []
    }"#,
)?;
assert_eq!(manifest.themes["explore"].default_sync, SyncMode::Bar);
# Ok::<(), runepact::ContractError>(())
```

A manifest that breaks a rule is refused, and the error says which one: a theme without parts, a transition to a theme that is not there, a tempo of 0. The rules are also written as a [JSON Schema](https://github.com/signalsandsorcery/runepact-contract/blob/main/v1/schema.json).

It opens no audio and plays nothing.

**Status** · A draft (0.1.0), and no longer the format that Studio writes.

MIT.
