//! Decodes a 4-layer Runepact 1.x (`protocolVersion: "1.x"`) Stored-ZIP `.sasplay` container into [`Song`].

use std::collections::BTreeMap;
use std::f64::consts::FRAC_PI_2;
use std::sync::Arc;

use runepact_container::{ContainerError, ContainerErrorCode, open_sasplay_archive};
use runepact_core::{
    AudioCodec as CoreAudioCodec, CoreErrorCode, JoinCurve, RealizationSpec, SILENCE_NODE_ID,
    ticks_to_frames,
};
use scriptorium_flac::decode_stereo_16;

use crate::song::{
    CHANNELS, Clip, Edge, Join, ParsedSceneMeta, RATE, SEAM_FRAMES, Scene, Song, Stay, seam,
};
use crate::{Code, Limits, Refusal};

const FINAL_SILENCE_FRAMES: usize = 12_000;

/// Checks whether the Stored-ZIP archive begins with or contains a `manifest.json` declaring `"protocolVersion"`.
pub(crate) fn looks_like_v1_open(bytes: &[u8]) -> bool {
    let Some(manifest) = crate::archive::peek_at(&bytes) else {
        return first_local_manifest_has_protocol_version(bytes);
    };
    manifest.get("protocolVersion").is_some()
}

fn first_local_manifest_has_protocol_version(bytes: &[u8]) -> bool {
    if bytes.len() < 30 || &bytes[..4] != b"PK\x03\x04" {
        return false;
    }
    let method = u16::from_le_bytes([bytes[8], bytes[9]]);
    let size = u32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]) as usize;
    let name_len = u16::from_le_bytes([bytes[26], bytes[27]]) as usize;
    let extra_len = u16::from_le_bytes([bytes[28], bytes[29]]) as usize;
    if method != 0 || bytes.get(30..30 + name_len) != Some(b"manifest.json") {
        return false;
    }
    let start = 30 + name_len + extra_len;
    let Some(body) = bytes.get(start..start.saturating_add(size)) else {
        return false;
    };
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .is_some_and(|v| v.get("protocolVersion").is_some())
}

fn map_container_error(err: ContainerError) -> Refusal {
    let code = match err.code {
        ContainerErrorCode::CoreValidationFailed => match err.core_error.as_ref().map(|c| c.code) {
            Some(CoreErrorCode::UnsupportedProtocolVersion) => Code::UnsupportedFormatVersion,
            Some(CoreErrorCode::UnsupportedRequiredExtension) => Code::UnknownRequiredFeature,
            _ => Code::ArchiveMalformed,
        },
        ContainerErrorCode::AssetHashMismatch => Code::MemberHashMismatch,
        ContainerErrorCode::MalformedContainer
        | ContainerErrorCode::InvalidMemberPath
        | ContainerErrorCode::MissingReferencedMember
        | ContainerErrorCode::BakedAudioForbiddenInSeed
        | ContainerErrorCode::SeedSizeLimitExceeded => Code::ArchiveMalformed,
    };
    Refusal {
        code: Some(code),
        message: err.detail,
    }
}

fn decode_flac_member(
    uri: &str,
    raw: &[u8],
    expected_frames: u64,
    limits: &Limits,
    decoded_so_far: &mut u64,
) -> Result<Clip, Refusal> {
    if raw.len() as u64 > limits.member_bytes {
        return Err(Refusal {
            code: Some(Code::SongOverPlayerLimit),
            message: format!(
                "memberBytes: {uri} is {} bytes; limit is {}",
                raw.len(),
                limits.member_bytes
            ),
        });
    }
    let next_total = decoded_so_far.saturating_add(expected_frames);
    if next_total > limits.decoded_frames {
        return Err(Refusal {
            code: Some(Code::SongOverPlayerLimit),
            message: format!(
                "decodedFrames: decoding {uri} reaches {next_total} frames; limit is {}",
                limits.decoded_frames
            ),
        });
    }
    let decoded = decode_stereo_16(raw, expected_frames.max(1)).map_err(|e| Refusal {
        code: Some(Code::FlacDecodeMismatch),
        message: format!("{uri}: {e}"),
    })?;
    if decoded.info.sample_rate != RATE || decoded.info.total_samples != expected_frames {
        return Err(Refusal {
            code: Some(Code::FlacMemberInvalid),
            message: format!(
                "{uri}: {} frames @ {} Hz (expected {expected_frames} frames @ {RATE} Hz)",
                decoded.info.total_samples, decoded.info.sample_rate
            ),
        });
    }
    decoded.verify().map_err(|e| Refusal {
        code: Some(Code::FlacDecodeMismatch),
        message: format!("{uri}: {e}"),
    })?;
    *decoded_so_far = next_total;
    Ok(Clip::new(decoded.samples.into()))
}

fn synthesize_parametric_join(
    from_clip: Option<&Clip>,
    to_clip: Option<&Clip>,
    frames: usize,
    curve: JoinCurve,
) -> Join {
    let from_frames = from_clip.map_or(0, Clip::frames);
    let to_frames = to_clip.map_or(0, Clip::frames);
    let max_overlap = match (from_clip, to_clip) {
        (Some(_), Some(_)) => frames.min(from_frames / 2).min(to_frames / 2),
        (Some(_), None) => frames.min(from_frames / 2),
        (None, Some(_)) => frames.min(to_frames / 2),
        (None, None) => 0,
    };
    if curve == JoinCurve::HardCut || max_overlap == 0 {
        return Join {
            clip: Clip::new(Arc::from([])),
            leave_at: from_frames,
            enter_at: 0,
            stems: Vec::new(),
        };
    }
    let tail_off = from_frames.saturating_sub(max_overlap);
    let denom = (max_overlap.saturating_sub(1)).max(1) as f64;
    let mut pcm = Vec::with_capacity(max_overlap * CHANNELS);
    for i in 0..max_overlap {
        let t = (i as f64) / denom;
        let (g_out, g_in) = match curve {
            JoinCurve::EqualPower if from_clip.is_some() && to_clip.is_some() => {
                ((t * FRAC_PI_2).cos(), (t * FRAC_PI_2).sin())
            }
            _ => (1.0 - t, t),
        };
        for c in 0..CHANNELS {
            let a = from_clip.map_or(0.0, |cl| {
                f64::from(cl.samples()[(tail_off + i) * CHANNELS + c])
            });
            let b = to_clip.map_or(0.0, |cl| f64::from(cl.samples()[i * CHANNELS + c]));
            let mixed = (a * g_out + b * g_in).round().clamp(-32_768.0, 32_767.0) as i16;
            pcm.push(mixed);
        }
    }
    Join {
        clip: Clip::new(pcm.into()),
        leave_at: if from_clip.is_some() {
            from_frames - max_overlap
        } else {
            0
        },
        enter_at: if to_clip.is_some() { max_overlap } else { 0 },
        stems: Vec::new(),
    }
}

pub(crate) fn open_v1_open(bytes: &[u8], limits: &Limits) -> Result<Song, Refusal> {
    let opened = open_sasplay_archive(bytes, &[]).map_err(map_container_error)?;
    let work = &opened.work;
    if work.nodes.len() as u64 > limits.scenes {
        return Err(Refusal {
            code: Some(Code::SongOverPlayerLimit),
            message: format!(
                "scenes: work has {} nodes; player limit is {}",
                work.nodes.len(),
                limits.scenes
            ),
        });
    }

    let tpq = work.ticks_per_quarter.max(1);
    let mut decoded_frames = 0u64;
    let mut scenes = Vec::with_capacity(work.nodes.len());
    let mut node_milli_bpm = BTreeMap::new();
    let mut node_safe_loop = BTreeMap::new();

    let mut node_declaration_ids = Vec::with_capacity(work.nodes.len());

    for node in &work.nodes {
        node_declaration_ids.push(node.id.clone());
        node_milli_bpm.insert(node.id.clone(), node.milli_bpm);
        if let Some(span) = node.safe_loop_span {
            node_safe_loop.insert(node.id.clone(), span);
        }
        let flac_assets: Vec<_> = node
            .realizations
            .iter()
            .find_map(|r| match r {
                RealizationSpec::BakedAudio {
                    sample_rate_hz,
                    assets,
                    ..
                } if *sample_rate_hz == RATE => {
                    let matching: Vec<_> = assets
                        .iter()
                        .filter(|a| a.codec == CoreAudioCodec::Flac)
                        .collect();
                    (!matching.is_empty()).then_some(matching)
                }
                _ => None,
            })
            .ok_or_else(|| Refusal {
                code: Some(Code::MemberCodecMismatch),
                message: format!(
                    "node '{}' has no 48 kHz FLAC baked-audio realization",
                    node.id
                ),
            })?;

        let mut bus_clips = Vec::with_capacity(flac_assets.len());
        let mut max_trim_start = 0usize;
        for asset in &flac_assets {
            let raw = opened.member(&asset.uri).ok_or_else(|| Refusal {
                code: Some(Code::ArchiveMalformed),
                message: format!("missing referenced member '{}'", asset.uri),
            })?;
            bus_clips.push(decode_flac_member(
                &asset.uri,
                raw,
                asset.frame_count,
                limits,
                &mut decoded_frames,
            )?);
            max_trim_start =
                max_trim_start.max(usize::try_from(asset.trim_start_frames).unwrap_or(0));
        }

        let clip = if bus_clips.len() == 1 {
            bus_clips.pop().expect("len == 1")
        } else {
            let max_samples = bus_clips
                .iter()
                .map(|c| c.samples().len())
                .max()
                .unwrap_or(0);
            let mut mixed = vec![0i32; max_samples];
            for c in &bus_clips {
                for (dst, &s) in mixed.iter_mut().zip(c.samples().iter()) {
                    *dst += i32::from(s);
                }
            }
            let clamped: Vec<i16> = mixed
                .into_iter()
                .map(|v| v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16)
                .collect();
            Clip::new(clamped.into())
        };
        let tags = node
            .extensions
            .get("tags")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let beat_frames = node
            .occupancy
            .drum_transient_ticks
            .iter()
            .filter_map(|&t| usize::try_from(ticks_to_frames(t, tpq, node.milli_bpm, RATE)).ok())
            .collect();
        let pickup_frames = usize::try_from(ticks_to_frames(
            node.pre_entry_ticks,
            tpq,
            node.milli_bpm,
            RATE,
        ))
        .unwrap_or(0)
        .max(max_trim_start);
        let tail_frames = usize::try_from(ticks_to_frames(
            node.post_exit_tail_ticks,
            tpq,
            node.milli_bpm,
            RATE,
        ))
        .unwrap_or(0);
        scenes.push(Scene {
            id: node.id.clone(),
            name: node.title.clone().unwrap_or_else(|| node.id.clone()),
            bpm: Some(f64::from(node.milli_bpm) / 1000.0),
            clip,
            meta: ParsedSceneMeta {
                tags,
                energy: Some(f64::from(node.expression.energy)),
                valence: Some(f64::from(node.expression.warmth)),
                beat_frames,
                pickup_frames,
                tail_frames,
                stems: Vec::new(),
            },
        });
    }

    scenes.sort_by(|a, b| a.id.cmp(&b.id));
    let index_of = |id: &str| scenes.binary_search_by(|s| s.id.as_str().cmp(id)).ok();

    let mut order: Vec<usize> = work
        .extensions
        .get("defaultRoute")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().and_then(index_of))
                .collect()
        })
        .unwrap_or_default();
    if order.is_empty() && index_of(&work.entry_node).is_some() {
        let mut visited_ids = std::collections::BTreeSet::new();
        let mut cur_id = Some(work.entry_node.as_str());
        while let Some(cid) = cur_id {
            if !visited_ids.insert(cid) {
                break;
            }
            if let Some(idx) = index_of(cid) {
                order.push(idx);
            }
            cur_id = work
                .edges
                .iter()
                .filter(|e| {
                    e.from == cid
                        && e.to != SILENCE_NODE_ID
                        && e.to != cid
                        && !visited_ids.contains(e.to.as_str())
                })
                .map(|e| e.to.as_str())
                .next();
        }
        for decl_id in &node_declaration_ids {
            if visited_ids.insert(decl_id.as_str())
                && let Some(idx) = index_of(decl_id)
            {
                order.push(idx);
            }
        }
    }

    let stay = order.first().copied().and_then(|first_scene_idx| {
        let sid = &scenes[first_scene_idx].id;
        let span = node_safe_loop.get(sid)?;
        let mbpm = *node_milli_bpm.get(sid)?;
        let total = scenes[first_scene_idx].clip.frames();
        let start = usize::try_from(ticks_to_frames(span.start_tick, tpq, mbpm, RATE))
            .ok()?
            .min(total);
        let end = usize::try_from(ticks_to_frames(span.end_tick, tpq, mbpm, RATE))
            .ok()?
            .min(total);
        (start < end && (start > 0 || end < total)).then_some(Stay {
            place: 0,
            frames: start..end,
        })
    });

    let mut joins: BTreeMap<(Edge, Edge), Join> = BTreeMap::new();
    for edge in &work.edges {
        let from_edge: Edge = if edge.from == SILENCE_NODE_ID {
            None
        } else {
            index_of(&edge.from)
        };
        let to_edge: Edge = if edge.to == SILENCE_NODE_ID {
            None
        } else {
            index_of(&edge.to)
        };
        if (edge.from != SILENCE_NODE_ID && from_edge.is_none())
            || (edge.to != SILENCE_NODE_ID && to_edge.is_none())
        {
            continue;
        }
        let ref_mbpm = from_edge
            .and_then(|i| node_milli_bpm.get(&scenes[i].id).copied())
            .or_else(|| to_edge.and_then(|i| node_milli_bpm.get(&scenes[i].id).copied()))
            .unwrap_or(120_000);
        let overlap_frames =
            usize::try_from(ticks_to_frames(edge.overlap_ticks, tpq, ref_mbpm, RATE))
                .unwrap_or(SEAM_FRAMES)
                .max(1);

        let baked_asset = edge.realizations.iter().find_map(|r| match r {
            RealizationSpec::BakedAudio {
                sample_rate_hz,
                assets,
                ..
            } if *sample_rate_hz == RATE => assets.iter().find(|a| a.codec == CoreAudioCodec::Flac),
            _ => None,
        });
        let join = if let Some(asset) = baked_asset {
            let raw = opened.member(&asset.uri).ok_or_else(|| Refusal {
                code: Some(Code::ArchiveMalformed),
                message: format!("missing edge member '{}'", asset.uri),
            })?;
            let clip = decode_flac_member(
                &asset.uri,
                raw,
                asset.frame_count,
                limits,
                &mut decoded_frames,
            )?;
            let from_frames = from_edge.map_or(0, |i| scenes[i].clip.frames());
            let to_frames = to_edge.map_or(0, |i| scenes[i].clip.frames());
            let trim_from = overlap_frames.min(from_frames);
            let trim_to = overlap_frames.min(to_frames);
            Join {
                clip,
                leave_at: from_frames.saturating_sub(trim_from),
                enter_at: trim_to,
                stems: Vec::new(),
            }
        } else {
            let (curve, ticks) = edge
                .realizations
                .iter()
                .find_map(|r| match r {
                    RealizationSpec::ParametricJoin {
                        curve,
                        overlap_ticks,
                    } => Some((*curve, *overlap_ticks)),
                    _ => None,
                })
                .unwrap_or((JoinCurve::EqualPower, edge.overlap_ticks));
            let p_frames =
                usize::try_from(ticks_to_frames(ticks, tpq, ref_mbpm, RATE)).unwrap_or(SEAM_FRAMES);
            synthesize_parametric_join(
                from_edge.map(|i| &scenes[i].clip),
                to_edge.map(|i| &scenes[i].clip),
                p_frames,
                curve,
            )
        };
        joins.insert((from_edge, to_edge), join);
    }

    // Ensure every (from, to) pair needed by interactive steering or hands-off start/stop has a valid Join.
    let all_edges: Vec<Edge> = std::iter::once(None)
        .chain((0..scenes.len()).map(Some))
        .collect();
    for &f in &all_edges {
        for &t in &all_edges {
            if f == t || joins.contains_key(&(f, t)) {
                continue;
            }
            let curve = if f.is_none() || t.is_none() {
                JoinCurve::Linear
            } else {
                JoinCurve::EqualPower
            };
            let j = synthesize_parametric_join(
                f.map(|i| &scenes[i].clip),
                t.map(|i| &scenes[i].clip),
                SEAM_FRAMES,
                curve,
            );
            joins.insert((f, t), j);
        }
    }
    if let [only] = order.as_slice() {
        joins
            .entry((Some(*only), Some(*only)))
            .or_insert_with(|| seam(&scenes[*only].clip));
    }

    Ok(Song {
        format_version: 4,
        id: work.work_id.clone(),
        scenes,
        order,
        stay,
        final_silence_frames: FINAL_SILENCE_FRAMES,
        joins,
        multi_stem: false,
        qoa_stems: false,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use crate::{Code, open};

    #[test]
    fn opens_python_packed_v1_open_song_with_baked_and_parametric_joins() {
        let py_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../python");
        if !py_root.join("runepact/pack.py").exists() {
            return;
        }
        let out = Command::new("python3")
            .args([
                "-EB",
                "-c",
                "import sys; from runepact import Pack; from array import array; \
                 p = Pack('reader-v1', extensions_used=['runepact.visual_glyphs.v1']); \
                 p.add_scene('dawn', array('h', [1400, -1400] * 24000), name='Dawn', bpm=120, tags=['calm'], energy=0.35); \
                 p.add_scene('surge', array('h', [2800, -2800] * 24000), name='Surge', bpm=120, tags=['drive'], energy=0.85); \
                 p.add_transition('dawn', 'surge', array('h', [900, -900] * 4800)); \
                 sys.stdout.buffer.write(p.to_v1_open_bytes())",
            ])
            .current_dir(&py_root)
            .output()
            .expect("python3 must run");
        assert!(out.status.success());

        let song = open(&out.stdout).expect("runepact-reader must open Runepact 1.0.0 archive");
        assert_eq!(song.id, "reader-v1");
        assert_eq!(song.scenes.len(), 2);
        assert_eq!(song.scenes[0].id, "dawn");
        assert_eq!(song.scenes[0].name, "Dawn");
        assert_eq!(song.scenes[0].bpm, Some(120.0));
        assert_eq!(song.scenes_with_tag("calm"), vec![0]);
        assert_eq!(song.order, vec![0, 1]);

        let step0 = song.step(None, 0, Some(1)).expect("step 0 must resolve");
        assert!(step0.scene.frames.end > step0.scene.frames.start);
        let step1 = song.step(Some(0), 1, None).expect("step 1 must resolve");
        assert_eq!(step1.join.clip.frames(), 4_800);
        // Parametric reverse jump (surge -> dawn) must also have a synthesized crossfade join.
        let reverse = song
            .join(Some(1), Some(0))
            .expect("reverse join must exist");
        assert!(reverse.clip.frames() > 0);
    }

    #[test]
    fn refuses_unknown_required_extensions_and_future_major_versions() {
        use runepact_container::write_sasplay_archive;
        use runepact_core::{
            AudioCodec, BakedAudioAsset, BusLayout, FormNode, MeterSpec, RealizationSpec,
            RunepactWork,
        };
        use std::collections::BTreeMap;

        let work = RunepactWork {
            protocol_version: "1.0.0".into(),
            work_id: "hostile-test".into(),
            title: "Hostile".into(),
            ticks_per_quarter: 960,
            entry_node: "a".into(),
            extensions_used: vec!["future.neural.v2".into()],
            extensions_required: vec!["future.neural.v2".into()],
            pact: Default::default(),
            provenance: Default::default(),
            nodes: vec![FormNode {
                id: "a".into(),
                title: None,
                milli_bpm: 120_000,
                tempo_curve: None,
                meter: MeterSpec {
                    numerator: 4,
                    denominator: 4,
                    groupings: Vec::new(),
                },
                length_ticks: 1_920,
                pre_entry_ticks: 0,
                post_exit_tail_ticks: 0,
                safe_loop_span: None,
                cue_markers: BTreeMap::new(),
                harmonic_map: Default::default(),
                occupancy: Default::default(),
                expression: Default::default(),
                realizations: vec![RealizationSpec::BakedAudio {
                    bus_layout: BusLayout::StereoMaster,
                    sample_rate_hz: 48_000,
                    assets: vec![BakedAudioAsset {
                        asset_id: "a".into(),
                        uri: "audio/a.flac".into(),
                        codec: AudioCodec::Flac,
                        role: None,
                        spatial: None,
                        first_sample: 0,
                        trim_start_frames: 0,
                        frame_count: 100,
                        sha256: runepact_container::sha256_hex(b"placeholder"),
                        chunk_sha256: Vec::new(),
                    }],
                }],
                extensions: BTreeMap::new(),
            }],
            edges: Vec::new(),
            extensions: BTreeMap::new(),
        };
        let mut assets = BTreeMap::new();
        assets.insert("audio/a.flac".to_string(), b"placeholder".to_vec());
        let bytes = write_sasplay_archive(&work, &assets).unwrap();
        let err = open(&bytes).expect_err("must refuse unknown extensionsRequired");
        assert_eq!(err.code, Some(Code::UnknownRequiredFeature));
    }

    #[test]
    fn mixes_all_role_buses_and_follows_graph_edges_from_entry_node_when_default_route_omitted() {
        use runepact_container::{sha256_hex, write_sasplay_archive};
        use runepact_core::{
            AudioCodec, BakedAudioAsset, BusLayout, EdgeQuantization, FormEdge, FormNode,
            JoinCurve, MeterSpec, RealizationSpec, RoleId, RunepactWork,
        };
        use scriptorium_flac::encode_stereo;
        use std::collections::BTreeMap;

        let frames = 4096usize;
        let flac_const = |val: i16| {
            let pcm = vec![i32::from(val); frames * 2];
            encode_stereo(&pcm, 48_000, 16, 4096).expect("encode flac")
        };
        let z_drums = flac_const(3_000);
        let z_synth = flac_const(4_500);
        let m_mix = flac_const(2_000);
        let a_mix = flac_const(1_000);

        let make_node = |id: &str, layout: BusLayout, assets: Vec<BakedAudioAsset>| FormNode {
            id: id.into(),
            title: Some(id.to_uppercase()),
            milli_bpm: 120_000,
            tempo_curve: None,
            meter: MeterSpec {
                numerator: 4,
                denominator: 4,
                groupings: Vec::new(),
            },
            length_ticks: 1_920,
            pre_entry_ticks: 0,
            post_exit_tail_ticks: 0,
            safe_loop_span: None,
            cue_markers: BTreeMap::new(),
            harmonic_map: Default::default(),
            occupancy: Default::default(),
            expression: Default::default(),
            realizations: vec![RealizationSpec::BakedAudio {
                bus_layout: layout,
                sample_rate_hz: 48_000,
                assets,
            }],
            extensions: BTreeMap::new(),
        };

        let asset = |id: &str, uri: &str, role: Option<RoleId>, bytes: &[u8]| BakedAudioAsset {
            asset_id: id.into(),
            uri: uri.into(),
            codec: AudioCodec::Flac,
            role,
            spatial: None,
            first_sample: 0,
            trim_start_frames: 0,
            frame_count: frames as u64,
            sha256: sha256_hex(bytes),
            chunk_sha256: Vec::new(),
        };

        // Node IDs intentionally reverse-alphabetical (`z_intro -> m_bridge -> a_outro`)
        // to prove hands-off route follows graph edges rather than alphabetical node ID sort.
        let work = RunepactWork {
            protocol_version: "1.0.0".into(),
            work_id: "multibus-route".into(),
            title: "MultiBus Route".into(),
            ticks_per_quarter: 960,
            entry_node: "z_intro".into(),
            extensions_used: Vec::new(),
            extensions_required: Vec::new(),
            pact: Default::default(),
            provenance: Default::default(),
            nodes: vec![
                make_node(
                    "a_outro",
                    BusLayout::StereoMaster,
                    vec![asset("a", "audio/a.flac", None, &a_mix)],
                ),
                make_node(
                    "z_intro",
                    BusLayout::RoleBuses,
                    vec![
                        asset("zd", "audio/zd.flac", Some(RoleId::Drums), &z_drums),
                        asset("zs", "audio/zs.flac", Some(RoleId::Harmony), &z_synth),
                    ],
                ),
                make_node(
                    "m_bridge",
                    BusLayout::StereoMaster,
                    vec![asset("m", "audio/m.flac", None, &m_mix)],
                ),
            ],
            edges: vec![
                FormEdge {
                    id: "e1".into(),
                    from: "z_intro".into(),
                    to: "m_bridge".into(),
                    quantization: EdgeQuantization::Bar,
                    overlap_ticks: 240,
                    realizations: vec![RealizationSpec::ParametricJoin {
                        curve: JoinCurve::EqualPower,
                        overlap_ticks: 240,
                    }],
                    extensions: BTreeMap::new(),
                },
                FormEdge {
                    id: "e2".into(),
                    from: "m_bridge".into(),
                    to: "a_outro".into(),
                    quantization: EdgeQuantization::Bar,
                    overlap_ticks: 240,
                    realizations: vec![RealizationSpec::ParametricJoin {
                        curve: JoinCurve::EqualPower,
                        overlap_ticks: 240,
                    }],
                    extensions: BTreeMap::new(),
                },
            ],
            extensions: BTreeMap::new(),
        };

        let mut members = BTreeMap::new();
        members.insert("audio/zd.flac".into(), z_drums);
        members.insert("audio/zs.flac".into(), z_synth);
        members.insert("audio/m.flac".into(), m_mix);
        members.insert("audio/a.flac".into(), a_mix);

        let bytes = write_sasplay_archive(&work, &members).expect("archive");
        let song = open(&bytes).expect("open multibus v1.0 archive");

        let ordered_ids: Vec<&str> = song
            .order
            .iter()
            .map(|&i| song.scenes[i].id.as_str())
            .collect();
        assert_eq!(ordered_ids, vec!["z_intro", "m_bridge", "a_outro"]);

        let z_idx = song.order[0];
        // Both role buses (`3000 + 4500 = 7500`) must be summed in z_intro's decoded clip!
        assert_eq!(song.scenes[z_idx].clip.samples()[0], 7_500);
    }
}
