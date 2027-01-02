# runepact-writer

Writes a song in the open [`.sasplay` format](https://github.com/signalsandsorcery/runepact-contract): its scenes as sound, the joins
between them, and the order they are played in. You get the file's bytes, after
[`runepact-reader`](https://crates.io/crates/runepact-reader) has read them.

```rust
use runepact_writer::{Scene, Song, Stay, quiet_ends, write};

// Two bars at 120 beats a minute: 192,000 frames of left and right.
let mut samples: Vec<i16> = (0..192_000 * 2).map(|n| (n / 2 * 40 % 8_000 - 4_000) as i16).collect();
let stay = Stay { place: 0, frames: 48_000..144_000 };
quiet_ends(&mut samples, &stay.frames);
let bytes = write(&Song {
    id: "one-loop",
    scenes: vec![Scene { id: "loop", name: "The loop", bpm: 120, samples: &samples }],
    order: vec![0],
    joins: vec![],
    stay,
    final_silence_frames: 12_000,
})?;
assert_eq!(runepact_reader::open(&bytes)?.scenes[0].name, "The loop");
# Ok::<(), Box<dyn std::error::Error>>(())
```

- **A join you leave out** is a fade of 10 ms, so a song needs no more than its scenes, its order and its `Stay`: the passage that may
  repeat while a listener wants to stay.
- **A join of your own** can be 20 seconds long (960,000 frames). Over 499,999 frames the song becomes a large one
  (`large-archive-v1`) by itself.
- **Sound** is 16-bit stereo at 48,000 samples a second.
- It reads no files and starts no threads. It does not write provenance records.

## Licence

MIT. See [LICENSE](LICENSE).
