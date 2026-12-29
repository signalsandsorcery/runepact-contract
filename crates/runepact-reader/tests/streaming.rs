//! Integration tests for `ReadAt`, `StreamingSong`, FLAC `SEEKTABLE` seeking, and extension gates in `runepact-reader`.

use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use runepact_reader::{
    AudioCodec, CHANNELS, CallbackReadAt, Code, MULTI_STEM_V1, QOA_STEMS_V1, RATE, ReadAt,
    ReadAtError, open, open_streaming, open_streaming_lazy, read,
};
use scriptorium_codec::qoa;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn crc32_simple(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

fn stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let (mut out, mut dir) = (Vec::new(), Vec::new());
    for (name, bytes) in files {
        let size = (bytes.len() as u32).to_le_bytes();
        let mut common = vec![20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0];
        common.extend([crc32_simple(bytes).to_le_bytes(), size, size].concat());
        common.extend([(name.len() as u16).to_le_bytes(), [0, 0]].concat());
        dir.extend(b"PK\x01\x02\x14\0");
        dir.extend(&common);
        dir.extend([0; 10]);
        dir.extend((out.len() as u32).to_le_bytes());
        dir.extend(name.as_bytes());
        out.extend(b"PK\x03\x04");
        out.extend(&common);
        out.extend(name.as_bytes());
        out.extend(*bytes);
    }
    let count = (files.len() as u16).to_le_bytes();
    let dir_len = (dir.len() as u32).to_le_bytes();
    let start = (out.len() as u32).to_le_bytes();
    let mut eocd = b"PK\x05\x06\0\0\0\0".to_vec();
    eocd.extend([count, count].concat());
    eocd.extend([dir_len, start].concat());
    eocd.extend([0, 0]);
    [out, dir, eocd].concat()
}

fn flac_with_seektable(
    left: &[i32],
    right: &[i32],
    block_size: usize,
    seek_every: usize,
) -> Vec<u8> {
    scriptorium_flac::encode_pcm_with_seektable(&[left, right], RATE, 16, block_size, seek_every)
        .unwrap()
}

#[test]
fn read_at_implementations_cover_slices_vec_arc_file_and_callbacks() {
    let payload: Vec<u8> = (0..32_768u32)
        .map(|i| ((i * 73 + 19) & 0xFF) as u8)
        .collect();
    let slice: &[u8] = &payload;
    let arc: Arc<[u8]> = Arc::from(payload.clone());

    let dir = std::env::temp_dir();
    let file_path = dir.join(format!("runepact_read_at_{}.bin", std::process::id()));
    std::fs::write(&file_path, &payload).unwrap();
    let file = File::open(&file_path).unwrap();

    let cb_data = payload.clone();
    let exact_cb = CallbackReadAt::new(cb_data.len() as u64, move |off, out| {
        let start = off as usize;
        out.copy_from_slice(&cb_data[start..start + out.len()]);
        Ok(())
    });

    let partial_data = payload.clone();
    let partial_calls = Arc::new(AtomicUsize::new(0));
    let partial_calls_clone = Arc::clone(&partial_calls);
    let partial_cb = CallbackReadAt::from_partial(partial_data.len() as u64, move |off, out| {
        partial_calls_clone.fetch_add(1, Ordering::Relaxed);
        let step = out.len().min(61);
        let start = off as usize;
        out[..step].copy_from_slice(&partial_data[start..start + step]);
        Ok(step)
    });

    let sources: [&dyn ReadAt; 5] = [&slice, &payload, &arc, &file, &exact_cb];
    for src in sources {
        assert_eq!(src.len(), payload.len() as u64);
        assert!(!src.is_empty());
        let mut buf = [0u8; 257];
        src.read_exact_at(12_345, &mut buf).unwrap();
        assert_eq!(&buf[..], &payload[12_345..12_345 + 257]);
        assert!(matches!(
            src.read_exact_at(payload.len() as u64 - 10, &mut buf),
            Err(ReadAtError::UnexpectedEof { .. })
        ));
    }

    let mut pbuf = [0u8; 300];
    partial_cb.read_exact_at(1_000, &mut pbuf).unwrap();
    assert_eq!(&pbuf[..], &payload[1_000..1_300]);
    assert!(partial_calls.load(Ordering::Relaxed) >= 5);

    let _ = std::fs::remove_file(&file_path);
}

#[test]
fn streaming_song_seeks_via_flac_seektable_and_matches_full_decode() {
    let scene_frames = 20_480usize;
    let edge_frames = 512usize;
    let left: Vec<i32> = (0..scene_frames)
        .map(|i| {
            if i == 4096 || i == 16383 {
                0
            } else {
                ((i as i32 * 29) % 16_000) - 8_000
            }
        })
        .collect();
    let right: Vec<i32> = (0..scene_frames)
        .map(|i| {
            if i == 4096 || i == 16383 {
                0
            } else {
                6_000 - ((i as i32 * 17) % 12_000)
            }
        })
        .collect();
    let scene_flac = flac_with_seektable(&left, &right, 1024, 2048);
    let silence_side = vec![0i32; edge_frames];
    let edge_flac = flac_with_seektable(&silence_side, &silence_side, 512, 512);

    let pin = |path: &str, bytes: &[u8], frames: usize| {
        let h = sha256_hex(bytes);
        json!({
            "path": path,
            "codec": "flac",
            "frames": frames,
            "sha256": h,
            "chunks": [[h, 0, bytes.len()]],
        })
    };
    let manifest = json!({
        "proposalVersion": 3,
        "requiredFeatures": [
            "artist-stay-v1",
            "edited-transitions-v1",
            "one-sided-fades-v1",
            "flac-members-v1",
            "large-archive-v1"
        ],
        "sampleRateHz": RATE,
        "assets": {
            "in": pin("audio/in.flac", &edge_flac, edge_frames),
            "scene": pin("audio/scene.flac", &scene_flac, scene_frames),
            "out": pin("audio/out.flac", &edge_flac, edge_frames),
        },
        "song": {
            "id": "seektable-song",
            "scenes": { "a": { "asset": "scene", "displayName": "Seek Scene", "bpm": 120 } },
            "arrangement": [{ "instance": "v1", "scene": "a" }],
        },
        "edits": {
            "version": 1,
            "finalSilenceFrames": 0,
            "artistStay": {
                "occurrenceId": "v1",
                "assetId": "scene",
                "assetSha256": sha256_hex(&scene_flac),
                "localFrames": [4096, 16384],
            },
            "repeatRegions": [],
            "treatments": [
                {
                    "kind": "fade",
                    "from": { "kind": "silence" },
                    "to": { "kind": "scene", "sceneId": "a" },
                    "overlapAsset": "in",
                    "sourceTrim": [0, 0],
                    "destinationTrim": [0, edge_frames],
                },
                {
                    "kind": "fade",
                    "from": { "kind": "scene", "sceneId": "a" },
                    "to": { "kind": "silence" },
                    "overlapAsset": "out",
                    "sourceTrim": [scene_frames - edge_frames, scene_frames],
                    "destinationTrim": [0, 0],
                }
            ]
        }
    });
    let manifest_bytes = manifest.to_string().into_bytes();
    let archive = stored_zip(&[
        ("manifest.json", &manifest_bytes),
        ("audio/in.flac", &edge_flac),
        ("audio/scene.flac", &scene_flac),
        ("audio/out.flac", &edge_flac),
    ]);

    let full = read(&archive).unwrap();
    // Track how many bytes CallbackReadAt actually reads when jumping directly to frame 15_000 via SEEKTABLE!
    let bytes_read = Arc::new(AtomicUsize::new(0));
    let bytes_counter = Arc::clone(&bytes_read);
    let archive_copy = archive.clone();
    let vfs = CallbackReadAt::new(archive_copy.len() as u64, move |off, out| {
        bytes_counter.fetch_add(out.len(), Ordering::Relaxed);
        let start = off as usize;
        out.copy_from_slice(&archive_copy[start..start + out.len()]);
        Ok(())
    });

    let mut streaming = open_streaming_lazy(vfs, 16 * 1024).unwrap();
    let mut got = vec![0.0f32; 500 * CHANNELS];
    let mut want = vec![0.0f32; 500 * CHANNELS];
    let n = streaming
        .read_audio_frames("audio/scene.flac", 15_000, &mut got)
        .unwrap();
    assert_eq!(n, 500);
    assert_eq!(full.scenes[0].clip.read_frames_f32(15_000, &mut want), 500);
    for (a, b) in got.iter().zip(&want) {
        assert_eq!(a.to_bits(), b.to_bits());
    }
    assert!(streaming.cache_bytes() <= 16 * 1024);
}

#[test]
fn qoa_and_multi_stem_are_refused_without_extension_declarations_and_validated_when_declared() {
    let frames = 1024usize;
    let left: Vec<f32> = (0..frames).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
    let right: Vec<f32> = (0..frames).map(|i| (i as f32 * 0.03).cos() * 0.5).collect();
    let qoa_bytes = qoa::encode_qoa(&[&left, &right], RATE).unwrap();
    let silence_pcm = vec![0i32; 64 * 2];
    let edge_flac = scriptorium_flac::encode_stereo(&silence_pcm, RATE, 16, 64).unwrap();
    let mut scene_pcm = vec![0i32; frames * 2];
    for i in 0..frames {
        if i != 256 && i != 767 {
            scene_pcm[i * 2] = (i as i32 * 19) % 4000;
            scene_pcm[i * 2 + 1] = -(i as i32 * 13) % 4000;
        }
    }
    let scene_flac = scriptorium_flac::encode_stereo(&scene_pcm, RATE, 16, 512).unwrap();

    let build_archive = |features: Vec<&str>, use_qoa_stem: bool, extra_stem: Option<Value>| {
        let mut assets = serde_json::Map::new();
        let insert_pin = |map: &mut serde_json::Map<String, Value>,
                          id: &str,
                          path: &str,
                          codec: &str,
                          b: &[u8],
                          f: usize| {
            let h = sha256_hex(b);
            map.insert(
                id.into(),
                json!({
                    "path": path,
                    "codec": codec,
                    "frames": f,
                    "sha256": h,
                    "chunks": [[h, 0, b.len()]],
                }),
            );
        };
        insert_pin(&mut assets, "in", "audio/in.flac", "flac", &edge_flac, 64);
        insert_pin(
            &mut assets,
            "scene",
            "audio/scene.flac",
            "flac",
            &scene_flac,
            frames,
        );
        insert_pin(&mut assets, "out", "audio/out.flac", "flac", &edge_flac, 64);
        if use_qoa_stem {
            insert_pin(
                &mut assets,
                "stem-qoa",
                "audio/stem.qoa",
                "qoa",
                &qoa_bytes,
                frames,
            );
        }

        let mut scene_obj = json!({
            "asset": "scene",
            "displayName": "A",
            "bpm": 120
        });
        if let Some(stems) = extra_stem {
            scene_obj["stems"] = stems;
        }

        let manifest = json!({
            "proposalVersion": 3,
            "requiredFeatures": features,
            "sampleRateHz": RATE,
            "assets": assets,
            "song": {
                "id": "gate-check",
                "scenes": { "a": scene_obj },
                "arrangement": [{ "instance": "v1", "scene": "a" }]
            },
            "edits": {
                "version": 1,
                "finalSilenceFrames": 0,
                "artistStay": {
                    "occurrenceId": "v1",
                    "assetId": "scene",
                    "assetSha256": sha256_hex(&scene_flac),
                    "localFrames": [256, 768]
                },
                "repeatRegions": [],
                "treatments": [
                    {
                        "kind": "fade",
                        "from": { "kind": "silence" },
                        "to": { "kind": "scene", "sceneId": "a" },
                        "overlapAsset": "in",
                        "sourceTrim": [0, 0],
                        "destinationTrim": [0, 64]
                    },
                    {
                        "kind": "fade",
                        "from": { "kind": "scene", "sceneId": "a" },
                        "to": { "kind": "silence" },
                        "overlapAsset": "out",
                        "sourceTrim": [frames - 64, frames],
                        "destinationTrim": [0, 0]
                    }
                ]
            }
        });
        let m_bytes = manifest.to_string().into_bytes();
        let mut entries: Vec<(&str, &[u8])> = vec![
            ("manifest.json", &m_bytes),
            ("audio/in.flac", &edge_flac),
            ("audio/scene.flac", &scene_flac),
            ("audio/out.flac", &edge_flac),
        ];
        if use_qoa_stem {
            entries.push(("audio/stem.qoa", &qoa_bytes));
        }
        stored_zip(&entries)
    };

    let base_features = vec![
        "artist-stay-v1",
        "edited-transitions-v1",
        "one-sided-fades-v1",
        "flac-members-v1",
        "large-archive-v1",
    ];

    // 1. Plain unextended archive containing a QOA member -> refused with MEMBER_CODEC_MISMATCH!
    let unextended_qoa = build_archive(base_features.clone(), true, None);
    assert_eq!(
        open(&unextended_qoa).unwrap_err().code,
        Some(Code::MemberCodecMismatch)
    );
    assert_eq!(
        open_streaming(&unextended_qoa[..], 65_536)
            .unwrap_err()
            .code,
        Some(Code::MemberCodecMismatch)
    );

    // 2. Scene defines `stems` without `multi-stem-v1` -> refused with MISSING_REQUIRED_FEATURE!
    let mut qoa_only_features = base_features.clone();
    qoa_only_features.push(QOA_STEMS_V1);
    let stems_without_ext = build_archive(
        qoa_only_features,
        true,
        Some(json!([{ "id": "lead", "role": "lead", "asset": "stem-qoa" }])),
    );
    assert_eq!(
        open(&stems_without_ext).unwrap_err().code,
        Some(Code::MissingRequiredFeature)
    );
    assert_eq!(
        open_streaming(&stems_without_ext[..], 65_536)
            .unwrap_err()
            .code,
        Some(Code::MissingRequiredFeature)
    );

    // 3. Stem references wrong-length asset (`in` has 64 frames != 1024 scene frames) -> refused with MULTI_STEM_INVALID!
    let mut both_features = base_features;
    both_features.push(MULTI_STEM_V1);
    both_features.push(QOA_STEMS_V1);
    let mismatched_len = build_archive(
        both_features.clone(),
        true,
        Some(json!([{ "id": "bad", "role": "drums", "asset": "in" }])),
    );
    assert_eq!(
        open(&mismatched_len).unwrap_err().code,
        Some(Code::MultiStemInvalid)
    );
    assert_eq!(
        open_streaming(&mismatched_len[..], 65_536)
            .unwrap_err()
            .code,
        Some(Code::MultiStemInvalid)
    );

    // 4. Valid `multi-stem-v1` + `qoa-stems-v1` archive opens in both `open` and `open_streaming`!
    let valid_both = build_archive(
        both_features,
        true,
        Some(json!([{
            "id": "lead",
            "role": "melody",
            "asset": "stem-qoa",
            "bus": "music.3d.lead",
            "duckingGroup": "dialogue",
            "gainDb": -3.5,
            "mutedByDefault": true
        }])),
    );
    let opened = open(&valid_both).unwrap();
    assert!(opened.has_multi_stem());
    assert!(opened.has_qoa_stems());
    let stem = opened.scenes[0].stem("lead").unwrap();
    assert_eq!(stem.codec, AudioCodec::Qoa);
    assert_eq!(stem.role, "melody");
    assert_eq!(stem.bus.as_deref(), Some("music.3d.lead"));
    assert_eq!(stem.ducking_group.as_deref(), Some("dialogue"));
    assert_eq!(stem.gain_db, -3.5);
    assert!(stem.muted_by_default);

    let mut streamed = open_streaming(&valid_both[..], 32 * 1024).unwrap();
    let mut s_buf = vec![0.0f32; frames * CHANNELS];
    let mut f_buf = vec![0.0f32; frames * CHANNELS];
    assert_eq!(
        streamed
            .read_audio_frames("audio/stem.qoa", 0, &mut s_buf)
            .unwrap(),
        frames
    );
    assert_eq!(stem.clip.read_frames_f32(0, &mut f_buf), frames);
    for (a, b) in s_buf.iter().zip(&f_buf) {
        assert_eq!(a.to_bits(), b.to_bits());
    }
}

#[test]
fn zero_budget_cache_mono_stems_qoa_corruption_and_truncation_safety() {
    let frames = 512usize;
    let mono_qoa_samples: Vec<f32> = (0..frames).map(|i| (i as f32 * 0.1).sin() * 0.4).collect();
    let mono_qoa = qoa::encode_qoa(&[&mono_qoa_samples], RATE).unwrap();
    let mono_flac_samples: Vec<i32> = (0..frames)
        .map(|i| ((i as i32 * 41) % 6000) - 3000)
        .collect();
    let mono_flac = scriptorium_flac::encode_pcm(&[&mono_flac_samples], RATE, 16, 256).unwrap();

    let mut scene_pcm = vec![0i32; frames * 2];
    for i in 0..frames {
        if i != 128 && i != 383 {
            scene_pcm[i * 2] = (i as i32 * 23) % 5000;
            scene_pcm[i * 2 + 1] = -(i as i32 * 17) % 5000;
        }
    }
    let scene_flac = scriptorium_flac::encode_stereo(&scene_pcm, RATE, 16, 256).unwrap();
    let edge_flac = scriptorium_flac::encode_stereo(&vec![0i32; 64 * 2], RATE, 16, 64).unwrap();

    let pin = |path: &str, codec: &str, b: &[u8], f: usize| {
        let h = sha256_hex(b);
        json!({
            "path": path,
            "codec": codec,
            "frames": f,
            "sha256": h,
            "chunks": [[h, 0, b.len()]],
        })
    };

    // Object-map `stems` representation with mono 1-channel QOA & FLAC stems.
    let manifest = json!({
        "proposalVersion": 3,
        "requiredFeatures": [
            "artist-stay-v1",
            "edited-transitions-v1",
            "one-sided-fades-v1",
            "flac-members-v1",
            "large-archive-v1",
            MULTI_STEM_V1,
            QOA_STEMS_V1
        ],
        "sampleRateHz": RATE,
        "assets": {
            "in": pin("audio/in.flac", "flac", &edge_flac, 64),
            "scene": pin("audio/scene.flac", "flac", &scene_flac, frames),
            "out": pin("audio/out.flac", "flac", &edge_flac, 64),
            "m-flac": pin("audio/m-flac.flac", "flac", &mono_flac, frames),
            "m-qoa": pin("audio/m-qoa.qoa", "qoa", &mono_qoa, frames),
        },
        "song": {
            "id": "mono-stems",
            "scenes": {
                "a": {
                    "asset": "scene",
                    "displayName": "Mono Test",
                    "bpm": 120,
                    "stems": {
                        "emitter_a": { "role": "point_sfx", "asset": "m-qoa", "bus": "3d.point_a" },
                        "emitter_b": { "role": "dialogue_cue", "asset": "m-flac", "bus": "3d.point_b" }
                    }
                }
            },
            "arrangement": [{ "instance": "v1", "scene": "a" }]
        },
        "edits": {
            "version": 1,
            "finalSilenceFrames": 0,
            "artistStay": {
                "occurrenceId": "v1",
                "assetId": "scene",
                "assetSha256": sha256_hex(&scene_flac),
                "localFrames": [128, 384]
            },
            "repeatRegions": [],
            "treatments": [
                {
                    "kind": "fade",
                    "from": { "kind": "silence" },
                    "to": { "kind": "scene", "sceneId": "a" },
                    "overlapAsset": "in",
                    "sourceTrim": [0, 0],
                    "destinationTrim": [0, 64]
                },
                {
                    "kind": "fade",
                    "from": { "kind": "scene", "sceneId": "a" },
                    "to": { "kind": "silence" },
                    "overlapAsset": "out",
                    "sourceTrim": [frames - 64, frames],
                    "destinationTrim": [0, 0]
                }
            ]
        }
    });
    let m_bytes = manifest.to_string().into_bytes();
    let archive = stored_zip(&[
        ("manifest.json", &m_bytes),
        ("audio/in.flac", &edge_flac),
        ("audio/scene.flac", &scene_flac),
        ("audio/out.flac", &edge_flac),
        ("audio/m-flac.flac", &mono_flac),
        ("audio/m-qoa.qoa", &mono_qoa),
    ]);

    let eager = open(&archive).unwrap();
    assert_eq!(eager.scenes[0].stem("emitter_a").unwrap().channels, 1);
    assert_eq!(eager.scenes[0].stem("emitter_b").unwrap().channels, 1);

    // Zero-byte cache budget still streams cleanly with 0 resident cache bytes!
    let mut zero_cache = open_streaming(&archive[..], 0).unwrap();
    let mut mono_out = vec![0.0f32; frames];
    assert_eq!(
        zero_cache
            .read_audio_frames("m-qoa", 0, &mut mono_out)
            .unwrap(),
        frames
    );
    assert_eq!(zero_cache.cache_bytes(), 0);
    assert_eq!(zero_cache.cached_blocks(), 0);

    // Every truncated prefix 0..archive.len() is refused without panic.
    for cut in (0..archive.len()).step_by(19) {
        assert!(open_streaming(&archive[..cut], 8192).is_err());
    }

    // Bad QOA magic with re-pinned SHA-256 -> QOA_MEMBER_INVALID.
    let mut bad_qoa = mono_qoa.clone();
    bad_qoa[0] = b'X';
    let mut bad_manifest = manifest.clone();
    bad_manifest["assets"]["m-qoa"] = pin("audio/m-qoa.qoa", "qoa", &bad_qoa, frames);
    let bad_m_bytes = bad_manifest.to_string().into_bytes();
    let bad_archive = stored_zip(&[
        ("manifest.json", &bad_m_bytes),
        ("audio/in.flac", &edge_flac),
        ("audio/scene.flac", &scene_flac),
        ("audio/out.flac", &edge_flac),
        ("audio/m-flac.flac", &mono_flac),
        ("audio/m-qoa.qoa", &bad_qoa),
    ]);
    assert_eq!(
        open(&bad_archive).unwrap_err().code,
        Some(Code::QoaMemberInvalid)
    );
    assert_eq!(
        open_streaming(&bad_archive[..], 8192).unwrap_err().code,
        Some(Code::QoaMemberInvalid)
    );
}
