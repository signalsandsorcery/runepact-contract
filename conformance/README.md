# The `.sasplay` conformance kit

Songs that every reader and player of the format must treat alike: some play, the rest are refused with a named code.
Every song is made from generated tones, so the kit is not stored here; these fifteen Python modules make it. They need
Python 3.9 or later and nothing else, and they download and send nothing. This is version 3 of the kit, for the draft format.

```
python3 -EB conformance/generator/conformance_kit.py make NEW_DIR     # writes 52 songs and expected.json (3 to 15 minutes)
python3 -EB conformance/generator/conformance_kit.py check KIT_DIR    # the Python reference readers against expected.json
```

A correct run writes an `expected.json` whose SHA-256 is

    fd56f2eb3e2090b7ffcf46e07bc5e7d6bc3d3d39d3c61fdc91fc1a8eea90c128

and 52 songs whose digests it lists. A reader test points at the folder (`SASPLAY_KIT=NEW_DIR`).

## What is in kit 3

- **8 songs that play**, each with the route a reader must reproduce (6 steps, and 3 steps then the exit), chained
  digests, and the first byte at which audio may start.
- **44 songs that are refused**, one per coded refusal, each made from a playing song by one change.
- **`limits`**: for each playing song and each player limit (stored bytes, one member's bytes, decoded frames), the
  song plays at its own figure and is refused one below it with `SONG_OVER_PLAYER_LIMIT`.
- **`answerCodes`**: the numbers 0 to 18 of the scene-request and Stay answers.

Nine songs are new in version 3: three large songs that play (one scene, one scene with a fading seam, two scenes) and six
`SCENE_COUNT_OUT_OF_RANGE` refusals (a large song has 1 to 15 scenes, any other song exactly 3). The other 43 are
unchanged from version 2.
