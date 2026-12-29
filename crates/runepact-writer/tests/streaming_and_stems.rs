//! End-to-end bounded-RAM streaming (`256 KiB` LRU cache) and `multi-stem-v1` / `qoa-stems-v1` round-trip tests.

use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use runepact_reader::{
    AudioCodec, CHANNELS, CallbackReadAt, Code, ReadAt, open_streaming, open_streaming_lazy, read,
};
use runepact_writer::{
    AudioFormat, Join, Scene, Song, SongMeta, Stay, Stem, WriteOptions, equal_power_join,
    quiet_ends, write, write_extended,
};

/// Generates deterministic, non-trivial pseudo-random + harmonic stereo PCM so FLAC compression stays realistic
/// (~55–75% of raw PCM, producing a genuine multi-megabyte `.sasplay` archive).
fn rich_stereo_pcm(seed: u64, frames: usize, stay: Option<&std::ops::Range<usize>>) -> Vec<i16> {
    let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
    let mut out = Vec::with_capacity(frames * CHANNELS);
    for n in 0..frames {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let dither_l = ((state & 0x0FFF) as i32) - 2048;
        let dither_r = (((state >> 16) & 0x0FFF) as i32) - 2048;
        let tone_l = (((n as u64 * (137 + seed * 19)) % 24_000) as i32) - 12_000;
        let tone_r = 11_000 - (((n as u64 * (193 + seed * 23)) % 22_000) as i32);
        out.push((tone_l + dither_l).clamp(-32_000, 32_000) as i16);
        out.push((tone_r + dither_r).clamp(-32_000, 32_000) as i16);
    }
    if let Some(stay_range) = stay {
        quiet_ends(&mut out, stay_range);
    }
    out
}

#[test]
fn multi_megabyte_sasplay_streams_bit_identically_with_256_kib_lru_cache() {
    // 3 scenes of 960,000 frames (20 s each at 48 kHz = 60 s total, ~11.5 MiB raw PCM) -> ~4+ MiB .sasplay ZIP!
    let frames_per_scene = 960_000usize;
    let stay_range = 96_000..864_000;
    let s0 = rich_stereo_pcm(1, frames_per_scene, Some(&stay_range));
    let s1 = rich_stereo_pcm(2, frames_per_scene, None);
    let s2 = rich_stereo_pcm(3, frames_per_scene, None);
    let bridge_01 = equal_power_join(&s0, &s1, 24_000);
    let bridge_12 = equal_power_join(&s1, &s2, 24_000);

    let archive_bytes = write(&Song {
        id: "pak-stream-suite",
        scenes: vec![
            Scene {
                id: "explore",
                name: "Explore",
                bpm: 120,
                samples: &s0,
            },
            Scene {
                id: "skirmish",
                name: "Skirmish",
                bpm: 120,
                samples: &s1,
            },
            Scene {
                id: "finale",
                name: "Finale",
                bpm: 120,
                samples: &s2,
            },
        ],
        order: vec![0, 1, 2],
        joins: vec![
            Join {
                from: Some(0),
                to: Some(1),
                samples: &bridge_01,
                trim: 24_000,
            },
            Join {
                from: Some(1),
                to: Some(2),
                samples: &bridge_12,
                trim: 24_000,
            },
        ],
        stay: Stay {
            place: 0,
            frames: stay_range,
        },
        final_silence_frames: 4_800,
    })
    .expect("write multi-megabyte song");

    assert!(
        archive_bytes.len() > 3 * 1024 * 1024,
        "expected multi-megabyte .sasplay archive, got {} bytes",
        archive_bytes.len()
    );

    // Reference eager in-memory decode.
    let eager = read(&archive_bytes).expect("eager read");

    // Write archive to disk and stream from a real OS `std::fs::File` AND a `CallbackReadAt` pak VFS
    // tracking maximum single-call read size to prove bounded-RAM I/O!
    let temp_path = std::env::temp_dir().join(format!(
        "runepact_streaming_256k_{}.sasplay",
        std::process::id()
    ));
    std::fs::write(&temp_path, &archive_bytes).unwrap();
    let file = Arc::new(File::open(&temp_path).unwrap());

    let max_single_read = Arc::new(AtomicUsize::new(0));
    let max_read_tracker = Arc::clone(&max_single_read);
    let file_for_cb = Arc::clone(&file);
    let pak_vfs = CallbackReadAt::new(file.len(), move |offset, buf| {
        max_read_tracker.fetch_max(buf.len(), Ordering::Relaxed);
        file_for_cb.read_exact_at(offset, buf)
    });

    let cache_budget = 256 * 1024; // 256 KiB (~8 decoded 4096-frame stereo blocks)
    let mut streaming =
        open_streaming(pak_vfs, cache_budget).expect("open_streaming with 256 KiB cache");
    assert_eq!(streaming.cache_budget_bytes(), cache_budget);
    assert!(streaming.cache_bytes() <= cache_budget);
    // Neither open_streaming nor streaming hash verification ever reads a buffer > 64 KiB!
    assert!(
        max_single_read.load(Ordering::Relaxed) <= 64 * 1024,
        "expected bounded <= 64 KiB VFS reads, saw {}",
        max_single_read.load(Ordering::Relaxed)
    );

    // 1. Sequential multi-block streaming across ALL 3 scenes with non-power-of-two chunk sizes (1_337 frames)
    //    must decode 100% bit-identically to `runepact_reader::read(&bytes)` while never exceeding 256 KiB cache!
    let mut stream_buf = vec![0.0f32; 1_337 * CHANNELS];
    let mut eager_buf = vec![0.0f32; 1_337 * CHANNELS];
    for (scene_idx, eager_scene) in eager.scenes.iter().enumerate() {
        let stream_scene_path = streaming.scenes()[scene_idx].path.clone();
        let total_frames = eager_scene.clip.frames() as u64;
        let mut cursor = 0u64;
        while cursor < total_frames {
            let got = streaming
                .read_audio_frames(&stream_scene_path, cursor, &mut stream_buf)
                .unwrap();
            let want = eager_scene.clip.read_frames_f32(cursor, &mut eager_buf);
            assert_eq!(got, want, "scene {scene_idx} @ frame {cursor}");
            assert!(got > 0);
            for i in 0..got * CHANNELS {
                assert_eq!(
                    stream_buf[i].to_bits(),
                    eager_buf[i].to_bits(),
                    "bit mismatch in scene {scene_idx} at frame {}, sample {i}",
                    cursor + (i / CHANNELS) as u64
                );
            }
            assert!(
                streaming.cache_bytes() <= cache_budget,
                "cache budget exceeded: {} > {}",
                streaming.cache_bytes(),
                cache_budget
            );
            cursor += got as u64;
        }
        // Reading at or past EOF returns 0 frames cleanly.
        assert_eq!(
            streaming
                .read_audio_frames(
                    streaming.scenes()[scene_idx].entry_index,
                    total_frames,
                    &mut stream_buf
                )
                .unwrap(),
            0
        );
    }

    // 2. Arbitrary random seeks forward and backward across scenes and joins (crossing FLAC block boundaries).
    let mut rng = 0xCAFE_BABE_1234_5678u64;
    let mut seek_stream = vec![0.0f32; 6_000 * CHANNELS];
    let mut seek_eager = vec![0.0f32; 6_000 * CHANNELS];
    for iter in 0..120 {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        let scene_idx = (rng as usize) % eager.scenes.len();
        let total = eager.scenes[scene_idx].clip.frames() as u64;
        let start = (rng >> 8) % total;
        let req_frames = (((rng >> 24) as usize) % 5_500) + 1;
        let entry_idx = streaming.scenes()[scene_idx].entry_index;

        let got = streaming
            .read_audio_frames(entry_idx, start, &mut seek_stream[..req_frames * CHANNELS])
            .unwrap();
        let want = eager.scenes[scene_idx]
            .clip
            .read_frames_f32(start, &mut seek_eager[..req_frames * CHANNELS]);
        assert_eq!(got, want, "seek iter {iter}");
        for i in 0..got * CHANNELS {
            assert_eq!(
                seek_stream[i].to_bits(),
                seek_eager[i].to_bits(),
                "random seek mismatch iter {iter} scene {scene_idx} start {start}"
            );
        }
        assert!(streaming.cache_bytes() <= cache_budget);
    }

    // Verify joins match bit-identically too.
    for (from, to) in [
        (None, Some(0)),
        (Some(0), Some(1)),
        (Some(1), Some(2)),
        (Some(2), None),
    ] {
        let eager_join = eager.join(from, to).unwrap();
        let mut j_stream = vec![0.0f32; eager_join.clip.frames() * CHANNELS];
        let mut j_eager = vec![0.0f32; eager_join.clip.frames() * CHANNELS];
        let got = streaming
            .read_join_frames(from, to, 17, &mut j_stream)
            .unwrap();
        let want = eager_join.clip.read_frames_f32(17, &mut j_eager);
        assert_eq!(got, want);
        for i in 0..got * CHANNELS {
            assert_eq!(j_stream[i].to_bits(), j_eager[i].to_bits());
        }
    }

    assert!(streaming.cache_hits() > 50);
    assert!(streaming.cache_misses() > 20);
    assert!(streaming.cache_bytes() <= cache_budget);

    // 3. Also verify `open_streaming_lazy` directly on `std::fs::File` detects a single flipped audio byte on first access!
    let mut corrupted = archive_bytes.clone();
    let last_audio_byte = corrupted.len() - 5_000;
    corrupted[last_audio_byte] ^= 0x01;
    let corrupt_path = std::env::temp_dir().join(format!(
        "runepact_streaming_corrupt_{}.sasplay",
        std::process::id()
    ));
    std::fs::write(&corrupt_path, &corrupted).unwrap();
    let corrupt_file = File::open(&corrupt_path).unwrap();
    // Eager streaming open refuses immediately at open time with hash mismatch!
    let eager_stream_err = open_streaming(corrupt_file, cache_budget).unwrap_err();
    assert!(matches!(
        eager_stream_err.code,
        Some(Code::MemberHashMismatch | Code::ChunkHashMismatch | Code::ArchiveMalformed)
    ));
    // Lazy streaming open defers member scan until that entry is read, then refuses before returning corrupted PCM!
    let corrupt_file_lazy = File::open(&corrupt_path).unwrap();
    if let Ok(mut lazy_song) = open_streaming_lazy(corrupt_file_lazy, cache_budget) {
        let mut probe = [0.0f32; 64];
        let mut saw_hash_refusal = false;
        for idx in 0..lazy_song.entries().len() {
            if let Err(err) = lazy_song.read_audio_frames(idx, 0, &mut probe) {
                assert!(matches!(
                    err.code,
                    Some(Code::MemberHashMismatch | Code::ChunkHashMismatch)
                ));
                saw_hash_refusal = true;
                break;
            }
        }
        assert!(saw_hash_refusal, "lazy reader must refuse corrupted entry");
    }

    let _ = std::fs::remove_file(&temp_path);
    let _ = std::fs::remove_file(&corrupt_path);
}

#[test]
fn multi_stem_v1_and_qoa_stems_v1_round_trip_and_stream_bit_identically() {
    let frames = 96_000usize; // 2 seconds = 1 bar at 120 BPM (exact tick boundary)
    let stay_range = 24_000..72_000;

    let mix_a = rich_stereo_pcm(10, frames, Some(&stay_range));
    let drums_a = rich_stereo_pcm(11, frames, Some(&stay_range));
    let bass_a = rich_stereo_pcm(12, frames, Some(&stay_range));
    let melody_a: Vec<i16> = (0..frames * CHANNELS)
        .map(|i| {
            let t = (i / CHANNELS) as f32 / 48_000.0;
            ((t * 440.0 * core::f32::consts::TAU).sin() * 14_000.0) as i16
        })
        .collect();
    let ambience_a: Vec<i16> = (0..frames * CHANNELS)
        .map(|i| {
            let t = (i / CHANNELS) as f32 / 48_000.0;
            ((t * 220.0 * core::f32::consts::TAU).cos() * 9_000.0) as i16
        })
        .collect();

    let mix_b = rich_stereo_pcm(20, frames, None);
    let drums_b = rich_stereo_pcm(21, frames, None);
    let ambience_b: Vec<i16> = (0..frames * CHANNELS)
        .map(|i| {
            let t = (i / CHANNELS) as f32 / 48_000.0;
            ((t * 330.0 * core::f32::consts::TAU).sin() * 10_000.0) as i16
        })
        .collect();

    let join_frames = 4_800usize;
    let join_mix = equal_power_join(&mix_a, &mix_b, join_frames);
    let join_drums = equal_power_join(&drums_a, &drums_b, join_frames);
    let join_amb = equal_power_join(&ambience_a, &ambience_b, join_frames);

    let stems_scene_a = [
        Stem {
            id: "drums",
            role: "drums",
            bus: Some("music.percussion"),
            ducking_group: Some("combat_sfx"),
            gain_db: 0.0,
            muted_by_default: false,
            codec: AudioFormat::Flac,
            samples: &drums_a,
        },
        Stem {
            id: "bass",
            role: "bass",
            bus: Some("music.low"),
            ducking_group: None,
            gain_db: -1.5,
            muted_by_default: false,
            codec: AudioFormat::Flac,
            samples: &bass_a,
        },
        Stem {
            id: "melody",
            role: "melody",
            bus: Some("music.lead"),
            ducking_group: Some("dialogue"),
            gain_db: -2.0,
            muted_by_default: false,
            codec: AudioFormat::Qoa,
            samples: &melody_a,
        },
        Stem {
            id: "ambience",
            role: "ambience",
            bus: Some("world.3d.ambience"),
            ducking_group: Some("dialogue"),
            gain_db: -6.0,
            muted_by_default: true,
            codec: AudioFormat::Qoa,
            samples: &ambience_a,
        },
    ];
    let stems_scene_b = [
        Stem {
            id: "drums",
            role: "drums",
            bus: Some("music.percussion"),
            ducking_group: Some("combat_sfx"),
            gain_db: 0.0,
            muted_by_default: false,
            codec: AudioFormat::Flac,
            samples: &drums_b,
        },
        Stem {
            id: "ambience",
            role: "ambience",
            bus: Some("world.3d.ambience"),
            ducking_group: Some("dialogue"),
            gain_db: -4.0,
            muted_by_default: false,
            codec: AudioFormat::Qoa,
            samples: &ambience_b,
        },
    ];
    let join_ab_stems = [
        Stem {
            id: "drums",
            role: "drums",
            bus: Some("music.percussion"),
            ducking_group: None,
            gain_db: 0.0,
            muted_by_default: false,
            codec: AudioFormat::Flac,
            samples: &join_drums,
        },
        Stem {
            id: "ambience",
            role: "ambience",
            bus: Some("world.3d.ambience"),
            ducking_group: Some("dialogue"),
            gain_db: -5.0,
            muted_by_default: false,
            codec: AudioFormat::Qoa,
            samples: &join_amb,
        },
    ];

    let song = Song {
        id: "spatial-stems",
        scenes: vec![
            Scene {
                id: "alpha",
                name: "Alpha Explore",
                bpm: 120,
                samples: &mix_a,
            },
            Scene {
                id: "bravo",
                name: "Bravo Combat",
                bpm: 120,
                samples: &mix_b,
            },
        ],
        order: vec![0, 1],
        joins: vec![Join {
            from: Some(0),
            to: Some(1),
            samples: &join_mix,
            trim: join_frames,
        }],
        stay: Stay {
            place: 0,
            frames: stay_range,
        },
        final_silence_frames: 2_400,
    };

    let scene_stem_slices: &[&[Stem<'_>]] = &[&stems_scene_a, &stems_scene_b];
    let join_stem_slices = [(Some(0), Some(1), &join_ab_stems[..])];
    let bytes = write_extended(
        &song,
        &WriteOptions {
            meta: SongMeta::default(),
            primary_codec: AudioFormat::Flac,
            scene_stems: scene_stem_slices,
            join_stems: &join_stem_slices,
        },
    )
    .expect("write_extended with multi-stem-v1 and qoa-stems-v1");

    let eager = read(&bytes).expect("eager read multi-stem QOA song");
    assert!(eager.has_multi_stem());
    assert!(eager.has_qoa_stems());
    assert_eq!(eager.scenes[0].stems().len(), 4);
    assert_eq!(eager.scenes[1].stems().len(), 2);

    let amb = eager.scenes[0].stem("ambience").unwrap();
    assert_eq!(amb.codec, AudioCodec::Qoa);
    assert_eq!(amb.bus.as_deref(), Some("world.3d.ambience"));
    assert_eq!(amb.ducking_group.as_deref(), Some("dialogue"));
    assert_eq!(amb.gain_db, -6.0);
    assert!(amb.muted_by_default);
    assert_eq!(amb.clip.frames(), frames);

    let join_01 = eager.join(Some(0), Some(1)).unwrap();
    assert_eq!(join_01.stems().len(), 2);
    assert_eq!(join_01.stem("ambience").unwrap().codec, AudioCodec::Qoa);

    // Stream with a tiny 128 KiB cache and verify EVERY stem (FLAC & QOA) decodes bit-identically across seeks!
    let mut streaming = open_streaming(&bytes[..], 128 * 1024).expect("open_streaming multi-stem");
    assert!(streaming.has_multi_stem());
    assert!(streaming.has_qoa_stems());
    assert_eq!(streaming.scenes()[0].stems().len(), 4);

    // Check QOA compression ratio (~3.2 bits/sample => < 90 KiB for 96,000 stereo frames vs 384 KiB raw PCM16).
    let stream_amb = streaming.scenes()[0].stem("ambience").unwrap().clone();
    let amb_entry = streaming.entry(stream_amb.entry_index).unwrap();
    assert!(
        amb_entry.stored_bytes < 90_000,
        "expected QOA ~5x compression, got {} bytes",
        amb_entry.stored_bytes
    );

    // Random-access seeks across QOA frame boundaries (QOA_FRAME_LEN = 5120) must be bit-identical!
    for &seek_pos in &[0u64, 137, 5_119, 5_120, 5_121, 15_360, 42_777, 90_880] {
        let mut s_out = vec![0.0f32; 2_500 * CHANNELS];
        let mut e_out = vec![0.0f32; 2_500 * CHANNELS];
        let n_s = streaming
            .read_audio_frames(&stream_amb.path, seek_pos, &mut s_out)
            .unwrap();
        let n_e = amb.clip.read_frames_f32(seek_pos, &mut e_out);
        assert_eq!(n_s, n_e);
        for i in 0..n_s * CHANNELS {
            assert_eq!(
                s_out[i].to_bits(),
                e_out[i].to_bits(),
                "QOA bit mismatch at seek {seek_pos} sample {i}"
            );
        }
        assert!(streaming.cache_bytes() <= 128 * 1024);
    }

    // Also verify all-QOA primary song (`primary_codec: AudioFormat::Qoa`) round-trips cleanly!
    let all_qoa_bytes = write_extended(
        &song,
        &WriteOptions {
            meta: SongMeta::default(),
            primary_codec: AudioFormat::Qoa,
            scene_stems: &[],
            join_stems: &[],
        },
    )
    .expect("write_extended all-QOA primary song");
    let all_qoa_eager = read(&all_qoa_bytes).unwrap();
    assert!(!all_qoa_eager.has_multi_stem());
    assert!(all_qoa_eager.has_qoa_stems());
    let mut all_qoa_stream = open_streaming(&all_qoa_bytes[..], 64 * 1024).unwrap();
    let mut sq = vec![0.0f32; 8_000 * CHANNELS];
    let mut eq = vec![0.0f32; 8_000 * CHANNELS];
    assert_eq!(
        all_qoa_stream
            .read_audio_frames("clip-alpha", 12_345, &mut sq)
            .unwrap(),
        8_000
    );
    assert_eq!(
        all_qoa_eager.scenes[0]
            .clip
            .read_frames_f32(12_345, &mut eq),
        8_000
    );
    for i in 0..8_000 * CHANNELS {
        assert_eq!(sq[i].to_bits(), eq[i].to_bits());
    }
}
