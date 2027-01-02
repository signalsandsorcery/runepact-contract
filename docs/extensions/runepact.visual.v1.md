# `runepact.visual.v1`: a song's own pictures

An optional extension. It gives a scene a still picture, a short loop and its part of a film, so that a player can
show the film of the scene that plays. Nothing about the sound depends on it: a reader that does not know the
extension plays the song exactly as before, and a song without the extension is unchanged.

A song that uses it lists `runepact.visual.v1` in `extensionsUsed`. It is never listed in `extensionsRequired`.

## Where it is written

The same three objects, under the key `runepact.visual.v1`, in both formats:

| What | Format 3 (`manifest.json`, [`v3/schema.json`](../../v3/schema.json)) | Protocol 1.0 |
|---|---|---|
| The song's films and its usual join | top level | top level |
| One scene's pictures | `song.scenes[<id>]` | `nodes[i]` |
| One transition's join | `edits.treatments[i]` | `edges[i]` |

### The song

```json
"runepact.visual.v1": {
  "defaultJoinStyle": "dissolve",
  "defaultDissolveTicks": 960,
  "stageAssets": {
    "film": {
      "mime": "video/mp4", "codecs": "avc1.640028", "width": 1280, "height": 720,
      "durationMs": 96000, "gopMs": 1000, "bytes": 12345678,
      "sha256": "<64 hex digits>",
      "uris": ["https://media.example.org/films/night-drive-3f478a83.mp4"]
    }
  }
}
```

- `stageAssets` names the films (at most 16). A film stands **outside** the archive, at one of its `uris` (1 to 4,
  tried in order). An address is `https`, or relative to the place the song came from.
- `mime` is `video/mp4` or `video/webm`. `gopMs` is the time between key frames: a player can jump no finer.
- `sha256` and `bytes` are of the file at the address. They let a publisher check that an address still holds the
  film that was chosen; a player is not asked to hash a film before it shows it.
- `defaultJoinStyle` is `dissolve` or `cut`; `defaultDissolveTicks` is a hint a player may replace by its own length.

### A scene

```json
"runepact.visual.v1": {
  "posterUri": "https://media.example.org/films/a-poster-0a1b2c3d.webp", "posterSha256": "<64 hex digits>",
  "nodeLoopUri": "https://media.example.org/films/a-loop-4e5f6a7b.mp4", "nodeLoopSha256": "<64 hex digits>",
  "focalPoint": [0.5, 0.4],
  "stage": { "asset": "film", "inMs": 4000, "outMs": 20000, "tailHandleMs": 1500, "overflow": "crossfade-loop" }
}
```

- `posterUri` is a still for the scene; `nodeLoopUri` a short, small, silent loop for a small view of it.
- `focalPoint` is the point that stays in view when the picture is cropped: x and y from 0 to 1, from the top left.
- `stage` is the scene's clip: from `inMs` to `outMs` of the film named by `asset`. `tailHandleMs` is film after
  `outMs` that a transition out of the scene may run into; it is never shown while the scene repeats.
- `overflow` says what a clip shorter than its scene does: `crossfade-loop` starts it again under a short fade,
  `fit-rate` runs it up to a quarter slower or faster.

### A transition

```json
"runepact.visual.v1": { "joinStyle": "cut", "dissolveTicks": 1920 }
```

Without it the transition takes the song's `defaultJoinStyle`.

## What a player does

1. **The sound leads.** The film follows the position of the sound that is heard. A picture that is late, missing
   or refused never delays or stops the sound.
2. **A film is silent.** A player mutes it, whatever it holds.
3. **A player chooses the places it loads from.** An address in a song is a request, not a permission: a player
   loads pictures only from places it trusts, and shows the scene without a picture otherwise.
4. **No picture, no change.** A scene without this object, and a song without the extension, look as they did.
5. **Unknown members are passed over**, here as everywhere in the format.

## What a writer checks

The schema checks each value by itself. A writer or a publisher also checks what a schema cannot say:

- every `stage.asset` is a name in `stageAssets`;
- `outMs` is at least 100 ms after `inMs`, and `outMs + tailHandleMs` is not past the film's `durationMs`;
- the object is present only when `extensionsUsed` lists the extension, and the other way round;
- the archive holds no member for a picture: the archive's members stay the sound and the manifest.

## Fixtures

[`fixtures/visual/cases.json`](../../fixtures/visual/cases.json) holds manifests that pass and ones that must fail,
each as a change to one base song. `python3 -EB conformance/tests/test_visual_extension.py` checks them against
the schema.
