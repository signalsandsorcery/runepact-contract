# runepact-mir

Measures the scenes of a song, for the `expression` and `occupancy` of a Runepact work:

- **energy, density, tension and warmth**, each from 0 to 1;
- **when the drums are struck**: kick, snare, hat, and any of them;
- **when the voice and the sub-bass sound**.

Times are whole musical ticks. It is plain arithmetic, with no model and no randomness: the same samples give the same bits
on every computer and in a browser. It needs no standard library. Not on crates.io yet.

The example at the top of [`src/lib.rs`](src/lib.rs) shows it all: `measure` each scene, then `axes` of all scenes together.

## What you give it

| | Needed for |
| --- | --- |
| The mix, its sample rate, tempo and length in ticks | The axes, and the sub-bass |
| The drums by themselves | The strikes |
| The voice by itself | The vocal windows |
| All four parts (an empty one for a part the song does not have) | A density that counts who plays |
| The chords | A tension that counts dominant sevenths |

**What is not given is not guessed.** Without the voice by itself there are no vocal windows, and without the drums no
strikes. An empty list then means "not known", and not "nobody sings".

## What to know

- Energy and density are partly relative to the song's other scenes. Measure all scenes before you ask for the axes.
- The tempo holds for the whole scene.
- The voice and the sub-bass are judged a quarter of a second at a time.
- A strike is found where the sound jumps, usually within a tick. Strikes softer than a tenth of the loudest are left out.
- The snare is known by its rattle from 400 to 2,600 Hz. A snare without one is not heard, and a kick or a tom with
  a long noisy click may count as one.
- It was tested with sounds made for the test and not yet with recordings.

## Beside Athanor

[Athanor](https://github.com/signalsandsorcery/athanor-packer) measures the same in Python, and the formulas of the axes are
its own. The tests compare the two on one made song of three scenes: loudness within 0.01 LU, energy within 0.02, density
within 0.03, tension within 0.04 when both have the same chords, warmth within 0.08, and the same vocal windows. Athanor's
strikes come some 6 ms later, and it misses one on the first frame. Its valence and its chords are not here.
[`tests/athanor/measure.py`](tests/athanor/measure.py) makes its answers again.

## License

MIT
