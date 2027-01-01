//! A large song opened lazily: nothing of its sound is read before it is due, each chunk is checked before it is decoded,
//! and what comes out is what the whole song holds.

use std::cell::RefCell;

use runepact_reader::{
    Code, Limits, ReadAt, ReadAtError, StreamingSong, open_streaming_lazy_with,
    open_streaming_unlooped_with, open_with,
};
use runepact_writer::{AudioFormat, Scene, Song, Stay, WriteOptions, quiet_ends, write_extended};

const FIRST: usize = 1_600_000;

struct Watched {
    bytes: Vec<u8>,
    reads: RefCell<Vec<(u64, usize)>>,
}

impl ReadAt for Watched {
    fn len(&self) -> u64 {
        ReadAt::len(&self.bytes)
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ReadAtError> {
        self.reads.borrow_mut().push((offset, buf.len()));
        self.bytes.read_exact_at(offset, buf)
    }
}

fn song(codec: AudioFormat) -> Vec<u8> {
    ordered(codec, &[0, 1, 2])
}

/// A song of the first scenes, in this order.
fn ordered(codec: AudioFormat, order: &[usize]) -> Vec<u8> {
    let stay = 96_000..192_000;
    let used = order.iter().max().map_or(0, |last| last + 1);
    let sounds: Vec<Vec<i16>> = [FIRST, 240_000, 264_000][..used]
        .iter()
        .enumerate()
        .map(|(seed, &frames)| {
            let mut sound: Vec<i16> = (0..frames * 2)
                .map(|n| ((n * (seed * 7 + 13)) % 12_000) as i16 - 6_000)
                .collect();
            quiet_ends(&mut sound, &stay);
            sound
        })
        .collect();
    let scenes = (sounds.iter().zip(["a", "b", "c"]))
        .map(|(samples, id)| Scene {
            id,
            name: id,
            bpm: 120,
            samples,
        })
        .collect();
    let song = Song {
        id: "a-song",
        scenes,
        order: order.to_vec(),
        joins: vec![],
        stay: Stay {
            place: 0,
            frames: stay,
        },
        final_silence_frames: 12_000,
    };
    let options = WriteOptions {
        primary_codec: codec,
        ..WriteOptions::default()
    };
    write_extended(&song, &options).unwrap()
}

fn limits() -> Limits {
    Limits {
        decoded_frames: u64::MAX,
        ..Limits::default()
    }
}

fn lazy(bytes: Vec<u8>) -> StreamingSong<Watched> {
    let reads = RefCell::default();
    open_streaming_lazy_with(Watched { bytes, reads }, 1 << 22, &limits()).unwrap()
}

fn read(song: &StreamingSong<Watched>) -> usize {
    song.source()
        .reads
        .borrow()
        .iter()
        .map(|(_, len)| len)
        .sum()
}

/// Where the manifest is: the file's first member.
fn manifest(bytes: &[u8]) -> std::ops::Range<usize> {
    let size = u32::from_le_bytes(bytes[18..22].try_into().unwrap()) as usize;
    let from = 30 + usize::from(u16::from_le_bytes([bytes[26], bytes[27]]));
    from..from + size
}

/// The place in the file of a member's first byte, and its chunks' lengths.
fn member(bytes: &[u8], asset: &str) -> (usize, Vec<usize>) {
    let at = manifest(bytes);
    let manifest: serde_json::Value = serde_json::from_slice(&bytes[at.clone()]).unwrap();
    let pin = &manifest["assets"][asset];
    let path = pin["path"].as_str().unwrap().as_bytes();
    let name = bytes.windows(path.len()).enumerate().skip(at.end);
    let at = name.into_iter().find(|(_, w)| *w == path).unwrap().0;
    let lengths = pin["chunks"].as_array().unwrap().iter();
    (
        at + path.len(),
        lengths.map(|c| c[2].as_u64().unwrap() as usize).collect(),
    )
}

#[test]
fn the_sound_is_the_same_and_is_read_when_it_is_due() {
    for codec in [AudioFormat::Flac, AudioFormat::Qoa] {
        let bytes = song(codec);
        let whole = open_with(&bytes, &limits()).unwrap();
        let mut song = lazy(bytes.clone());
        let opened = read(&song);
        let (_, chunks) = member(&bytes, "clip-a");
        assert!(chunks.len() >= 3, "{chunks:?}");

        let mut start = vec![0.0; 2 * 4096];
        assert_eq!(song.read_audio_frames("clip-a", 0, &mut start), Ok(4096));
        let first = read(&song) - opened;
        assert!(first <= chunks[0] + 64, "{first} bytes, {chunks:?}");
        println!(
            "{codec:?}: {} bytes; {opened} read to open it in {} reads, {first} more for the first sound",
            bytes.len(),
            song.source().reads.borrow().len() - 2,
        );

        // In order, in reads that fit nothing, and then from a place in the middle of each chunk.
        for (id, scene) in ["clip-a", "clip-b", "clip-c"].iter().zip(&whole.scenes) {
            let want: Vec<f32> = (scene.clip.samples().iter())
                .map(|s| f32::from(*s) / 32_768.0)
                .collect();
            let (mut got, mut piece) = (Vec::new(), vec![0.0; 2 * 1_777]);
            loop {
                let from = got.len() as u64 / 2;
                match song.read_audio_frames(*id, from, &mut piece).unwrap() {
                    0 => break,
                    frames => got.extend_from_slice(&piece[..frames * 2]),
                }
            }
            assert!(got == want, "{codec:?} {id}");
            for from in (0..want.len() / 2 - 1_777).step_by(98_765).rev() {
                song.clear_cache();
                song.read_audio_frames(*id, from as u64, &mut piece)
                    .unwrap();
                assert!(
                    piece == want[from * 2..][..piece.len()],
                    "{codec:?} {id} {from}"
                );
            }
        }
    }
}

#[test]
fn a_damaged_chunk_is_refused_and_those_before_it_play() {
    for codec in [AudioFormat::Flac, AudioFormat::Qoa] {
        let mut bytes = song(codec);
        let (at, chunks) = member(&bytes, "clip-a");
        bytes[at + chunks[0] + chunks[1] / 2] ^= 1;
        let mut song = lazy(bytes);
        let mut piece = vec![0.0; 2 * 4096];
        assert_eq!(song.read_audio_frames("clip-a", 0, &mut piece), Ok(4096));
        // The first block of the second chunk is whole, but nothing of a chunk is given out before all of it is checked.
        let second = if codec == AudioFormat::Qoa {
            5120
        } else {
            4096
        } * 128;
        let refused = song.read_audio_frames("clip-a", second, &mut piece);
        assert_eq!(refused.unwrap_err().code, Some(Code::ChunkHashMismatch));
        assert_eq!(song.read_audio_frames("clip-b", 0, &mut piece), Ok(4096));
    }
}

/// Every chunk is right and the whole is not: the entry plays to its end, and nothing follows.
#[test]
fn a_wrong_member_plays_to_its_end_and_then_the_song_stops() {
    let good = song(AudioFormat::Flac);
    let whole = open_with(&good, &limits()).unwrap();
    let pin = {
        let song = lazy(good.clone());
        let entry = song.entry("clip-a").unwrap();
        let (at, _) = member(&good, "clip-a");
        sha256(&good[at..at + entry.stored_bytes as usize])
    };
    let bad = with_manifest_text(&good, &pin, &pin.chars().rev().collect::<String>());
    let mut song = lazy(bad);
    let frames = whole.scenes[0].clip.samples().len() as u64 / 2;
    let mut piece = vec![0.0; 2 * 4096];
    let mut heard = 0;
    while heard < frames {
        heard += song.read_audio_frames("clip-a", heard, &mut piece).unwrap() as u64;
    }
    assert_eq!(heard, frames);
    let refused = song.read_audio_frames("clip-b", 0, &mut piece);
    assert_eq!(refused.unwrap_err().code, Some(Code::MemberHashMismatch));
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::Digest;
    (sha2::Sha256::digest(bytes).iter())
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The song with a text of its manifest changed everywhere for one as long, and the manifest's own checksums made right.
fn with_manifest_text(bytes: &[u8], from: &str, to: &str) -> Vec<u8> {
    let crc = |data: &[u8]| {
        !data.iter().fold(u32::MAX, |crc, &b| {
            (0..8).fold(crc ^ u32::from(b), |crc, _| {
                (crc >> 1) ^ (0xEDB8_8320 * (crc & 1))
            })
        })
    };
    let body = manifest(bytes);
    let before = crc(&bytes[body.clone()]).to_le_bytes();
    let mut out = bytes.to_vec();
    for at in body.clone() {
        if out[at..].starts_with(from.as_bytes()) {
            out[at..at + to.len()].copy_from_slice(to.as_bytes());
        }
    }
    let after = crc(&out[body]).to_le_bytes();
    let mut changed = 0;
    for at in 0..out.len() - 4 {
        if out[at..at + 4] == before {
            out[at..at + 4].copy_from_slice(&after);
            changed += 1;
        }
    }
    assert_eq!(changed, 2);
    out
}

#[test]
fn the_loop_of_one_scene_can_be_left_out_and_only_that_one() {
    for (order, left_out) in [(&[0][..], true), (&[0, 1, 0], false)] {
        let bytes = ordered(AudioFormat::Flac, order);
        assert!(
            open_with(&bytes, &limits())
                .unwrap()
                .join(Some(0), Some(0))
                .is_some()
        );
        let watched = || Watched {
            bytes: bytes.clone(),
            reads: RefCell::default(),
        };
        let lazy = open_streaming_lazy_with(watched(), 0, &limits()).unwrap();
        assert!(lazy.join(Some(0), Some(0)).is_some());
        let unlooped = open_streaming_unlooped_with(watched(), 0, &limits()).unwrap();
        assert_eq!(unlooped.join(Some(0), Some(0)).is_none(), left_out);
        let read = |song: &StreamingSong<Watched>| -> usize {
            song.source()
                .reads
                .borrow()
                .iter()
                .map(|(_, len)| len)
                .sum()
        };
        assert_eq!(read(&unlooped) * 2 < read(&lazy), left_out);
    }
}
