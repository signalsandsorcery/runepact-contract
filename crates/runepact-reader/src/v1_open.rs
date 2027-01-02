//! Reads a 4-layer Runepact 1.x (`protocolVersion: "1.x"`) Stored-ZIP `.sasplay` container. [`plan`] says what the song
//! is made of from its manifest alone; [`open_v1_open`] decodes all of it into a [`Song`], and the streaming reader takes
//! the same plan and decodes what it is asked for.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::f64::consts::FRAC_PI_2;

use runepact_container::{ContainerError, ContainerErrorCode, open_sasplay_archive};
use runepact_core::{
    ArtistPact, AudioCodec as CoreAudioCodec, BakedAudioAsset, CoreError, CoreErrorCode, JoinCurve,
    RealizationSpec, RunepactWork, SILENCE_NODE_ID, parse_work_json, ticks_to_frames,
    verify_reader,
};
use scriptorium_flac::decode_stereo_16;

use crate::seam::SEAM_FRAMES;
use crate::song::{CHANNELS, Clip, Edge, Join, ParsedSceneMeta, RATE, Scene, Song, Stay, seam};
use crate::vfs::ReadAt;
use crate::{Code, Limits, Refusal};

const FINAL_SILENCE_FRAMES: usize = 12_000;

/// Whether the archive's `manifest.json` declares `"protocolVersion"`, wherever the directory says it is, or else if it is
/// the first member.
pub(crate) fn looks_like_v1_open(source: &impl ReadAt) -> bool {
    let manifest = crate::archive::peek_at(source).or_else(|| first_local_manifest(source));
    manifest.is_some_and(|manifest| manifest.get("protocolVersion").is_some())
}

fn first_local_manifest(source: &impl ReadAt) -> Option<serde_json::Value> {
    let read = |at: u64, len: usize| {
        let fits = at.checked_add(len as u64)? <= source.len();
        let mut bytes = vec![0; if fits { len } else { return None }];
        source.read_exact_at(at, &mut bytes).ok()?;
        Some(bytes)
    };
    let head = read(0, 30)?;
    let u16_at = |at: usize| usize::from(u16::from_le_bytes([head[at], head[at + 1]]));
    let size = u32::from_le_bytes([head[18], head[19], head[20], head[21]]) as usize;
    let (name, extra) = (u16_at(26), u16_at(28));
    if head[..4] != *b"PK\x03\x04" || u16_at(8) != 0 || read(30, name)? != b"manifest.json" {
        return None;
    }
    serde_json::from_slice(&read((30 + name + extra) as u64, size)?).ok()
}

fn map_container_error(err: ContainerError) -> Refusal {
    let code = match err.code {
        ContainerErrorCode::CoreValidationFailed => {
            (err.core_error.as_ref()).map_or(Code::ArchiveMalformed, core_code)
        }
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

fn core_code(error: &CoreError) -> Code {
    match error.code {
        CoreErrorCode::UnsupportedProtocolVersion => Code::UnsupportedFormatVersion,
        CoreErrorCode::UnsupportedRequiredExtension => Code::UnknownRequiredFeature,
        _ => Code::ArchiveMalformed,
    }
}

/// The manifest, checked as [`open_sasplay_archive`] checks it.
pub(crate) fn parse_manifest(bytes: &[u8]) -> Result<RunepactWork, Refusal> {
    let work = parse_work_json(bytes).map_err(|message| Refusal {
        code: Some(Code::ArchiveMalformed),
        message,
    })?;
    verify_reader(&work, &[]).map_err(|error| Refusal {
        code: Some(core_code(&error)),
        message: error.to_string(),
    })?;
    Ok(work)
}

pub(crate) fn check_member_size(uri: &str, bytes: u64, limits: &Limits) -> Result<(), Refusal> {
    if bytes > limits.member_bytes {
        return Err(Refusal {
            code: Some(Code::SongOverPlayerLimit),
            message: format!(
                "memberBytes: {uri} is {bytes} bytes; limit is {}",
                limits.member_bytes
            ),
        });
    }
    Ok(())
}

pub(crate) fn check_stream_info(
    uri: &str,
    total_samples: u64,
    sample_rate: u32,
    expected_frames: u64,
) -> Result<(), Refusal> {
    if sample_rate != RATE || total_samples != expected_frames {
        return Err(Refusal {
            code: Some(Code::FlacMemberInvalid),
            message: format!(
                "{uri}: {total_samples} frames @ {sample_rate} Hz (expected {expected_frames} frames @ {RATE} Hz)"
            ),
        });
    }
    Ok(())
}

fn decode_flac_member(
    uri: &str,
    raw: &[u8],
    expected_frames: u64,
    limits: &Limits,
) -> Result<Clip, Refusal> {
    check_member_size(uri, raw.len() as u64, limits)?;
    let decoded = decode_stereo_16(raw, expected_frames.max(1)).map_err(|e| Refusal {
        code: Some(Code::FlacDecodeMismatch),
        message: format!("{uri}: {e}"),
    })?;
    check_stream_info(
        uri,
        decoded.info.total_samples,
        decoded.info.sample_rate,
        expected_frames,
    )?;
    decoded.verify().map_err(|e| Refusal {
        code: Some(Code::FlacDecodeMismatch),
        message: format!("{uri}: {e}"),
    })?;
    Ok(Clip::new(decoded.samples.into()))
}

/// What a song is made of. Every length is known from the manifest, so nothing is decoded for it.
pub(crate) struct Plan {
    pub id: String,
    /// Sorted by id.
    pub scenes: Vec<PlannedScene>,
    pub order: Vec<usize>,
    pub stay: Option<Stay>,
    pub final_silence_frames: usize,
    /// The joins of each way in the work's order, at least one.
    pub joins: BTreeMap<(Edge, Edge), Vec<PlannedJoin>>,
    pub pact: ArtistPact,
}

pub(crate) struct PlannedScene {
    pub id: String,
    pub name: String,
    pub bpm: Option<f64>,
    pub meta: ParsedSceneMeta,
    /// The scene is the sum of these.
    pub assets: Vec<BakedAudioAsset>,
    pub frames: usize,
}

pub(crate) struct PlannedJoin {
    pub sound: JoinSound,
    pub leave_at: usize,
    pub enter_at: usize,
}

pub(crate) enum JoinSound {
    Baked(BakedAudioAsset),
    /// This many frames of the end of one scene over the start of the other. None of them for a cut.
    Fade(usize, JoinCurve),
}

fn parametric_join(
    from_frames: Option<usize>,
    to_frames: Option<usize>,
    frames: usize,
    curve: JoinCurve,
) -> PlannedJoin {
    let sides = [from_frames, to_frames].into_iter().flatten();
    let most = sides.map(|side| side / 2).min().unwrap_or(0);
    let overlap = match curve {
        JoinCurve::HardCut => 0,
        _ => frames.min(most),
    };
    PlannedJoin {
        sound: JoinSound::Fade(overlap, curve),
        leave_at: from_frames.unwrap_or(0) - overlap.min(from_frames.unwrap_or(0)),
        enter_at: to_frames.map_or(0, |_| overlap),
    }
}

/// Frame `at` of a fade of `frames`, from the samples of its two sides there.
pub(crate) fn fade(
    from: Option<[i16; CHANNELS]>,
    to: Option<[i16; CHANNELS]>,
    at: usize,
    frames: usize,
    curve: JoinCurve,
) -> [i16; CHANNELS] {
    let t = at as f64 / (frames.saturating_sub(1)).max(1) as f64;
    let (out, into) = match curve {
        JoinCurve::EqualPower if from.is_some() && to.is_some() => {
            ((t * FRAC_PI_2).cos(), (t * FRAC_PI_2).sin())
        }
        _ => (1.0 - t, t),
    };
    let (from, to) = (from.unwrap_or_default(), to.unwrap_or_default());
    std::array::from_fn(|c| {
        let mixed = f64::from(from[c]) * out + f64::from(to[c]) * into;
        mixed.round().clamp(-32_768.0, 32_767.0) as i16
    })
}

/// Counts the audio that a member adds to what the player has to hold.
fn count_frames(asset: &BakedAudioAsset, limits: &Limits, so_far: &mut u64) -> Result<(), Refusal> {
    *so_far = so_far.saturating_add(asset.frame_count);
    if *so_far > limits.decoded_frames {
        return Err(Refusal {
            code: Some(Code::SongOverPlayerLimit),
            message: format!(
                "decodedFrames: decoding {} reaches {so_far} frames; limit is {}",
                asset.uri, limits.decoded_frames
            ),
        });
    }
    Ok(())
}

/// What the song of a checked manifest is made of, within a player's limits.
pub(crate) fn plan(work: &RunepactWork, limits: &Limits) -> Result<Plan, Refusal> {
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
        let assets: Vec<BakedAudioAsset> = node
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
                        .cloned()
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

        let (mut frames, mut max_trim_start) = (0, 0);
        for asset in &assets {
            count_frames(asset, limits, &mut decoded_frames)?;
            frames = frames.max(asset.frame_count as usize);
            max_trim_start =
                max_trim_start.max(usize::try_from(asset.trim_start_frames).unwrap_or(0));
        }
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
        scenes.push(PlannedScene {
            id: node.id.clone(),
            name: node.title.clone().unwrap_or_else(|| node.id.clone()),
            bpm: Some(f64::from(node.milli_bpm) / 1000.0),
            assets,
            frames,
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
        let total = scenes[first_scene_idx].frames;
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

    let length = |edge: Edge| edge.map(|scene| scenes[scene].frames);
    let mut joins: BTreeMap<(Edge, Edge), Vec<PlannedJoin>> = BTreeMap::new();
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
            count_frames(asset, limits, &mut decoded_frames)?;
            let from_frames = length(from_edge).unwrap_or(0);
            PlannedJoin {
                sound: JoinSound::Baked(asset.clone()),
                leave_at: from_frames - overlap_frames.min(from_frames),
                enter_at: overlap_frames.min(length(to_edge).unwrap_or(0)),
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
            parametric_join(length(from_edge), length(to_edge), p_frames, curve)
        };
        joins.entry((from_edge, to_edge)).or_default().push(join);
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
            // Scenes that follow each other share the music under the join: at equal power it would be 3 dB louder.
            joins.insert(
                (f, t),
                vec![parametric_join(
                    length(f),
                    length(t),
                    SEAM_FRAMES,
                    JoinCurve::Linear,
                )],
            );
        }
    }

    Ok(Plan {
        id: work.work_id.clone(),
        scenes,
        order,
        stay,
        final_silence_frames: FINAL_SILENCE_FRAMES,
        joins,
        pact: work.pact.clone(),
    })
}

/// The sum of clips that begin together, each sample kept within 16 bits.
fn mixed(mut clips: Vec<Clip>) -> Clip {
    if clips.len() == 1 {
        return clips.remove(0);
    }
    let longest = clips.iter().map(|c| c.samples().len()).max().unwrap_or(0);
    let mut sum = vec![0i32; longest];
    for clip in &clips {
        for (into, &sample) in sum.iter_mut().zip(clip.samples()) {
            *into += i32::from(sample);
        }
    }
    Clip::new(sum.into_iter().map(whole_sample).collect())
}

pub(crate) fn whole_sample(sum: i32) -> i16 {
    sum.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

pub(crate) fn open_v1_open(bytes: &[u8], limits: &Limits) -> Result<Song, Refusal> {
    let opened = open_sasplay_archive(bytes, &[]).map_err(map_container_error)?;
    let plan = plan(&opened.work, limits)?;
    let decode = |asset: &BakedAudioAsset| {
        let raw = opened.member(&asset.uri).ok_or_else(|| Refusal {
            code: Some(Code::ArchiveMalformed),
            message: format!("missing referenced member '{}'", asset.uri),
        })?;
        decode_flac_member(&asset.uri, raw, asset.frame_count, limits)
    };
    let mut scenes = Vec::with_capacity(plan.scenes.len());
    for scene in plan.scenes {
        let clips: Result<Vec<Clip>, Refusal> = scene.assets.iter().map(decode).collect();
        scenes.push(Scene {
            id: scene.id,
            name: scene.name,
            bpm: scene.bpm,
            clip: mixed(clips?),
            meta: scene.meta,
        });
    }
    let (mut joins, mut alternates) = (BTreeMap::new(), BTreeMap::<_, Vec<Join>>::new());
    let ways = plan.joins.into_iter();
    for ((from, to), join) in
        ways.flat_map(|(way, all)| all.into_iter().map(move |join| (way, join)))
    {
        let clip = match &join.sound {
            JoinSound::Baked(asset) => decode(asset)?,
            JoinSound::Fade(frames, curve) => {
                let side = |edge: Edge, first: usize| {
                    edge.map(|scene| &scenes[scene].clip.samples().as_chunks().0[first..])
                };
                let (out_of, into) = (side(from, join.leave_at), side(to, 0));
                let faded = (0..*frames).flat_map(|at| {
                    fade(
                        out_of.map(|s| s[at]),
                        into.map(|s| s[at]),
                        at,
                        *frames,
                        *curve,
                    )
                });
                Clip::new(faded.collect())
            }
        };
        let made = Join {
            clip,
            leave_at: join.leave_at,
            enter_at: join.enter_at,
            stems: Vec::new(),
        };
        if let Entry::Vacant(first) = joins.entry((from, to)) {
            first.insert(made);
        } else {
            alternates.entry((from, to)).or_default().push(made);
        }
    }
    let order = plan.order;
    if let [only] = order.as_slice() {
        joins
            .entry((Some(*only), Some(*only)))
            .or_insert_with(|| seam(&scenes[*only].clip));
    }

    Ok(Song {
        format_version: 4,
        id: plan.id,
        scenes,
        order,
        stay: plan.stay,
        final_silence_frames: plan.final_silence_frames,
        joins,
        alternates,
        multi_stem: false,
        qoa_stems: false,
        pact: plan.pact,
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
        // Windows' Python has no `python3`; there that name opens the Store.
        let python = if cfg!(windows) { "python" } else { "python3" };
        let out = Command::new(python)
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
            .expect("Python must run");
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

        // The jump that no edge names is a straight fade: two scenes together are never louder than the louder one.
        let peak = |from: usize, to: usize| {
            let join = song.join(Some(from), Some(to)).expect("join");
            join.clip.samples().iter().copied().max().expect("samples")
        };
        assert_eq!(peak(song.order[2], z_idx), 7_500);
        // The curve that an edge names stays: 7,500 and 2,000 at equal power.
        assert_eq!(peak(z_idx, song.order[1]), 7_762);
    }
}
