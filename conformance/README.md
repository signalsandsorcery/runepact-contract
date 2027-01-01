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

The kit's own tests check that this page is true and that `check` finds a fault. Without `SASPLAY_KIT` they take seconds and
leave out the tests that need a kit:

```
SASPLAY_KIT=KIT_DIR python3 -EB conformance/tests/test_conformance_kit.py
```

## What is in kit 3

- **8 songs that play**, each with the route a reader must reproduce (6 steps, and 3 steps then the exit), chained
  digests, and the first byte at which audio may start.
- **44 songs that are refused**, one per coded refusal, each made from a playing song by one change.
- **`limits`**: for a short song and a large one (`play-v3.sasplay`, `play-large.sasplay`) and each player limit (stored
  bytes, one member's bytes, decoded frames, scenes), the song plays at its own figure and is refused one below it with
  `SONG_OVER_PLAYER_LIMIT`.
- **`answerCodes`**: the numbers 0 to 18 of the scene-request and Stay answers.

Nine songs are new in version 3: three large songs that play (one scene, one scene with a fading seam, two scenes) and six
`SCENE_COUNT_OUT_OF_RANGE` refusals (a large song has 1 to 15 scenes, any other song exactly 3). The other 43 are
unchanged from version 2.

## What to tell a listener

A reader's message starts with the code and is for logs. For the person who wanted to hear the song, a sentence of this kind
says what happened and what to do. The wording is yours to change; the codes are not.

| Code | A sentence for the listener |
|---|---|
| `READER_FAULT` | The player hit a problem reading this song, so it didn't play it; please report it. |
| `ARCHIVE_MALFORMED` | This song file is damaged or incomplete, so it can't play; try downloading it again. |
| `UNSUPPORTED_FORMAT_VERSION` | This song was made for a newer version of the player, so update the app to hear it. |
| `UNKNOWN_REQUIRED_FEATURE` | This song uses something this player can't do yet, so update the app to hear it. |
| `MISSING_REQUIRED_FEATURE` | This song file leaves out something every song of its kind declares, so it can't play; ask whoever shared it to export it again. |
| `UNKNOWN_EDITS_VERSION` | This song's edits were saved by a newer version of the app, so update the app to hear it. |
| `UNKNOWN_KIND` | This song file describes a transition in a way the player doesn't recognise, so it can't play; ask whoever shared it to export it again. |
| `MEMBER_CODEC_MISMATCH` | Part of this song isn't stored the way the file says, so it can't play safely; ask whoever shared it to export it again. |
| `PROVENANCE_INVALID` | This song's notes on how its transitions were made are damaged, so it won't play; ask whoever shared it to export it again. |
| `FLAC_MEMBER_INVALID` | Some of this song's audio isn't in the form the player expects, so it can't play; try downloading it again. |
| `FLAC_DECODE_MISMATCH` | Some of this song's audio is damaged, so it can't play; try downloading it again. |
| `CHUNK_TABLE_INVALID` | Part of this song's audio isn't laid out the way the file says, so it can't play safely; ask whoever shared it to export it again. |
| `CHUNK_HASH_MISMATCH` | Part of this song arrived damaged, so it stopped; try again on a steadier connection. |
| `MEMBER_HASH_MISMATCH` | Part of this song arrived damaged, so it can't play; try downloading it again. |
| `ASSET_SHA_MISMATCH` | This song was changed after it was saved, and its parts no longer agree, so it can't play safely; ask whoever shared it to export it again. |
| `SCENE_COUNT_OUT_OF_RANGE` | This song has more scenes, or fewer, than this kind of song file holds, so it can't play; update the app, or ask whoever shared it to export it again. |
| `SONG_OVER_PLAYER_LIMIT` | This song is larger than this player can open, so it didn't play it; try it on another device. |
| `TRIM_NOT_AT_SCENE_EDGE`, `TRIM_LONGER_THAN_JOIN`, `SILENCE_ENTRANCE_TRIM`, `SILENCE_EXIT_TRIM`, `BRIDGE_TRIMS_MIXED`, `BRIDGE_TRIMS_UNEQUAL` | This song describes a change between two scenes in a way that can't be played; ask whoever shared it to export it again. |

`READER_FAULT` is never the song's fault: the reader itself failed.
