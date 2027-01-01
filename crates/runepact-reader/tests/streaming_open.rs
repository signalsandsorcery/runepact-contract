//! A Runepact 1.x song read a piece at a time is the song that is read whole, and what is damaged is refused before it
//! sounds.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use runepact_container::{progressive_chunk_hashes, sha256_hex, write_sasplay_archive};
use runepact_reader::{
    CHANNELS, Code, Edge, Limits, RATE, ReadAt, ReadAtError, Refusal, Seam, SeamScan, Song,
    StreamingSong, open, open_streaming, open_streaming_lazy, open_streaming_lazy_with,
    open_streaming_unlooped_with, open_with,
};
use serde_json::{Value, json};

const PIECE: usize = 1 << 20;

/// Noise, which FLAC cannot make smaller: about 4 bytes a frame.
fn noise(frames: usize, seed: u32, loud: i32) -> Vec<i32> {
    let mut state = seed;
    let mut next = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 16) as i32 - 32_768
    };
    (0..frames * 2).map(|_| next() * loud / 100).collect()
}

fn flac(sound: &[i32], block: usize) -> Vec<u8> {
    scriptorium_flac::encode_stereo(sound, RATE, 16, block).unwrap()
}

/// The same FLAC with a picture of this many bytes before its sound.
fn with_picture(flac: &[u8], bytes: usize) -> Vec<u8> {
    let mut out = flac[..42].to_vec();
    out[4] &= 0x7F;
    out.push(0x80 | 6);
    out.extend(&(bytes as u32).to_be_bytes()[1..]);
    out.extend(vec![0x55; bytes]);
    out.extend(&flac[42..]);
    out
}

struct Builder {
    members: BTreeMap<String, Vec<u8>>,
}

impl Builder {
    fn asset(&mut self, id: &str, bytes: Vec<u8>, frames: usize, pieces: bool) -> Value {
        let uri = format!("audio/{id}.flac");
        let hashes = pieces.then(|| progressive_chunk_hashes(&bytes));
        let asset = json!({
            "assetId": id, "uri": uri, "codec": "flac", "firstSample": 0, "trimStartFrames": 0,
            "frameCount": frames, "sha256": sha256_hex(&bytes), "chunkSha256": hashes.unwrap_or_default(),
        });
        self.members.insert(uri, bytes);
        asset
    }
}

fn baked(layout: &str, assets: &[Value]) -> Value {
    json!({ "kind": "baked-audio", "busLayout": layout, "sampleRateHz": RATE, "assets": assets })
}

fn node(id: &str, sound: Value) -> Value {
    json!({
        "id": id, "title": id.to_uppercase(), "milliBpm": 120_000, "meter": {"numerator": 4, "denominator": 4},
        "lengthTicks": 3840, "realizations": [sound],
    })
}

fn edge(from: &str, to: &str, ticks: u32, how: &[Value]) -> Value {
    json!({
        "id": format!("{from}-{to}"), "from": from, "to": to, "quantization": {"kind": "bar"},
        "overlapTicks": ticks, "realizations": how,
    })
}

fn fade(curve: &str, ticks: u32) -> Value {
    json!({ "kind": "parametric-join", "curve": curve, "overlapTicks": ticks })
}

fn pack(
    route: &[&str],
    nodes: &[Value],
    edges: &[Value],
    members: &BTreeMap<String, Vec<u8>>,
) -> Vec<u8> {
    pack_with(&json!({}), route, nodes, edges, members)
}

fn pack_with(
    pact: &Value,
    route: &[&str],
    nodes: &[Value],
    edges: &[Value],
    members: &BTreeMap<String, Vec<u8>>,
) -> Vec<u8> {
    let work = json!({
        "protocolVersion": "1.0.0", "workId": "pieces", "title": "Pieces", "ticksPerQuarter": 960,
        "entryNode": route[0], "nodes": nodes, "edges": edges, "defaultRoute": route, "pact": pact,
    });
    write_sasplay_archive(&serde_json::from_value(work).unwrap(), members).unwrap()
}

/// `long` has three pieces; `buses` is a sum that goes over 16 bits, of parts of different lengths; `plain` has no
/// `chunkSha256`, a picture and another block length. The joins are of every kind.
fn song() -> Vec<u8> {
    let mut b = Builder {
        members: BTreeMap::new(),
    };
    let frames = 600_000;
    let long = flac(&noise(frames, 1, 90), 4096);
    assert!(long.len() > 2 * PIECE);
    let long = b.asset("long", long, frames, true);
    let buses: Vec<Value> = [(40_000, 2), (33_333, 3), (51_001, 4)]
        .into_iter()
        .map(|(frames, seed)| {
            b.asset(
                &format!("bus{seed}"),
                flac(&noise(frames, seed, 70), 4096),
                frames,
                true,
            )
        })
        .collect();
    let plain = with_picture(&flac(&noise(50_000, 5, 80), 4608), 100_000);
    let plain = b.asset("plain", plain, 50_000, false);
    let bridge = b.asset("bridge", flac(&noise(9_000, 6, 50), 4096), 9_000, true);
    let nodes = [
        node("long", baked("stereo-master", &[long])),
        node("buses", baked("role-buses", &buses)),
        node("plain", baked("stereo-master", &[plain])),
    ];
    let edges = [
        edge("SILENCE", "long", 20, &[fade("linear", 20)]),
        edge(
            "long",
            "buses",
            240,
            &[baked("stereo-master", &[bridge]), fade("equal-power", 240)],
        ),
        // 10,000 frames: more than two blocks.
        edge("buses", "plain", 400, &[fade("equal-power", 400)]),
        edge("plain", "buses", 400, &[fade("linear", 400)]),
        edge("plain", "long", 400, &[fade("hard-cut", 0)]),
        edge("buses", "buses", 100, &[fade("equal-power", 100)]),
    ];
    pack(&["long", "buses", "plain"], &nodes, &edges, &b.members)
}

/// Keeps a list of what is read, and can be cut.
struct Line<'a> {
    bytes: &'a [u8],
    reads: RefCell<Vec<(u64, usize)>>,
    cut: Cell<bool>,
}

impl<'a> Line<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            reads: RefCell::default(),
            cut: Cell::new(false),
        }
    }

    fn total(&self) -> usize {
        self.reads.borrow().iter().map(|(_, len)| len).sum()
    }
}

impl ReadAt for Line<'_> {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_exact_at(&self, offset: u64, out: &mut [u8]) -> Result<(), ReadAtError> {
        if self.cut.get() {
            return Err(ReadAtError::Io(std::io::ErrorKind::ConnectionReset));
        }
        self.reads.borrow_mut().push((offset, out.len()));
        self.bytes.read_exact_at(offset, out)
    }
}

fn whole(samples: &[f32]) -> Vec<i16> {
    samples.iter().map(|s| (s * 32_768.0) as i16).collect()
}

fn read_entry<R: ReadAt>(
    song: &mut StreamingSong<R>,
    entry: usize,
    step: usize,
) -> Result<Vec<i16>, Refusal> {
    let (mut at, mut all) = (0, Vec::new());
    let mut out = vec![0.0; step * CHANNELS];
    loop {
        let got = song.read_audio_frames(entry, at, &mut out)?;
        if got == 0 {
            return Ok(all);
        }
        all.extend(whole(&out[..got * CHANNELS]));
        at += got as u64;
    }
}

fn same<R: ReadAt>(song: &Song, streamed: &mut StreamingSong<R>, step: usize) {
    assert_eq!(
        (streamed.format_version(), streamed.id()),
        (song.format_version, song.id.as_str())
    );
    assert_eq!(streamed.order(), song.order);
    assert_eq!(streamed.stay(), song.stay.as_ref());
    assert_eq!(streamed.final_silence_frames(), song.final_silence_frames);
    assert_eq!(streamed.scenes().len(), song.scenes.len());
    for (index, scene) in song.scenes.iter().enumerate() {
        let other = streamed.scenes()[index].clone();
        assert_eq!(
            (&other.id, &other.name, other.bpm),
            (&scene.id, &scene.name, scene.bpm)
        );
        assert_eq!(other.frames as usize, scene.clip.frames());
        assert!(
            read_entry(streamed, other.entry_index, step).unwrap() == scene.clip.samples(),
            "{}",
            scene.id
        );
    }
    let edges: Vec<Edge> = std::iter::once(None)
        .chain((0..song.scenes.len()).map(Some))
        .collect();
    for &from in &edges {
        for &to in &edges {
            let (Some(join), Some(other)) = (song.join(from, to), streamed.join(from, to)) else {
                assert!(song.join(from, to).is_none() && streamed.join(from, to).is_none());
                continue;
            };
            let other = other.clone();
            assert_eq!(
                (other.leave_at, other.enter_at),
                (join.leave_at, join.enter_at),
                "{from:?} {to:?}"
            );
            assert_eq!(other.frames as usize, join.clip.frames(), "{from:?} {to:?}");
            let mut out = vec![0.0; join.clip.samples().len()];
            assert_eq!(
                streamed.read_join_frames(from, to, 0, &mut out).unwrap(),
                join.clip.frames()
            );
            assert!(whole(&out) == join.clip.samples(), "{from:?} {to:?}");
        }
    }
}

#[test]
fn a_song_read_a_piece_at_a_time_is_the_song_read_whole() {
    let bytes = song();
    let song = open(&bytes).unwrap();
    let clips = |index: usize| song.scenes[index].clip.samples();
    assert!(
        clips(0).contains(&i16::MAX) && clips(0).contains(&i16::MIN),
        "the mix never went over"
    );
    assert_eq!(song.join(Some(0), Some(2)).unwrap().clip.frames(), 10_000);
    assert_eq!(song.join(Some(2), Some(1)).unwrap().clip.frames(), 0);
    for (budget, step) in [(4 << 20, 4096), (64 * 1024, 1000), (0, 6000)] {
        same(
            &song,
            &mut open_streaming(&bytes[..], budget).unwrap(),
            step,
        );
        same(
            &song,
            &mut open_streaming_lazy(&bytes[..], budget).unwrap(),
            step,
        );
    }
}

/// Three ways from `a` to `b`, each with an overlap of its own: a sound, a fade and another sound.
#[test]
fn edges_between_the_same_scenes_are_all_kept_in_the_work_s_order() {
    let mut b = Builder {
        members: BTreeMap::new(),
    };
    let mut sound = |name: &str, frames, seed| {
        let bytes = flac(&noise(frames, seed, 60), 4096);
        baked("stereo-master", &[b.asset(name, bytes, frames, true)])
    };
    let nodes = [
        node("a", sound("a", 60_000, 1)),
        node("b", sound("b", 50_000, 2)),
    ];
    let mut edges = [
        edge("a", "b", 100, &[sound("one", 9_000, 3)]),
        edge("a", "b", 200, &[fade("linear", 200)]),
        edge("a", "b", 300, &[sound("three", 20_000, 4)]),
    ];
    for (number, edge) in edges.iter_mut().enumerate() {
        edge["id"] = json!(format!("way-{number}"));
    }
    let members = b.members;
    let bytes = pack(&["a", "b"], &nodes, &edges, &members);
    let song = open(&bytes).unwrap();
    let way = (Some(0), Some(1));
    let all = || {
        song.join(way.0, way.1)
            .into_iter()
            .chain(song.alternates(way.0, way.1))
    };
    assert_eq!(
        all().map(|join| join.clip.frames()).collect::<Vec<_>>(),
        [9_000, 5_000, 20_000]
    );
    assert_eq!(
        all()
            .map(|join| (join.leave_at, join.enter_at))
            .collect::<Vec<_>>(),
        [(57_500, 2_500), (55_000, 5_000), (52_500, 7_500)]
    );

    // Each of them is what it is as the only one.
    for (number, join) in all().enumerate() {
        let alone = open(&pack(
            &["a", "b"],
            &nodes,
            &edges[number..=number],
            &members,
        ))
        .unwrap();
        assert!(alone.join(way.0, way.1) == Some(join), "{number}");
        assert!(alone.alternates(way.0, way.1).is_empty());
    }

    for streamed in [
        open_streaming(&bytes[..], 1 << 20),
        open_streaming_lazy(&bytes[..], 1 << 20),
    ] {
        let mut streamed = streamed.unwrap();
        same(&song, &mut streamed, 4096);
        // Two scenes, their three ways, and the fades from and to silence and back.
        assert_eq!(streamed.entries().len(), 2 + 3 + 5);
        let others = streamed.alternates(way.0, way.1).to_vec();
        assert_eq!(others.len(), 2);
        for (number, (other, join)) in others.iter().zip(song.alternates(way.0, way.1)).enumerate()
        {
            assert_eq!(
                (other.leave_at, other.enter_at, other.frames as usize),
                (join.leave_at, join.enter_at, join.clip.frames())
            );
            let mut out = vec![0.0; join.clip.samples().len()];
            streamed
                .read_alternate_frames(way.0, way.1, number, 0, &mut out)
                .unwrap();
            assert!(whole(&out) == join.clip.samples(), "{number}");
        }
    }
}

#[test]
fn any_frame_can_be_read_first() {
    let bytes = song();
    let song = open(&bytes).unwrap();
    for (at, index) in [(599_990, 1), (262_144, 1), (51_000, 0), (49_999, 2)] {
        let mut streamed = open_streaming_lazy(&bytes[..], 1 << 20).unwrap();
        let mut out = [0.0; 20 * CHANNELS];
        let got = streamed
            .read_audio_frames(index, at as u64, &mut out)
            .unwrap();
        let expected = &song.scenes[index].clip.samples()[at * CHANNELS..];
        assert_eq!(got, 20.min(expected.len() / CHANNELS));
        assert_eq!(whole(&out[..got * CHANNELS]), expected[..got * CHANNELS]);
    }
}

#[test]
fn opening_reads_no_sound_and_playing_reads_it_once() {
    let bytes = song();
    let mut streamed = open_streaming_lazy(Line::new(&bytes), 64 * 1024).unwrap();
    assert!(
        streamed.source().total() < 64 * 1024,
        "{}",
        streamed.source().total()
    );

    streamed.source().reads.borrow_mut().clear();
    let mut out = [0.0; 480 * CHANNELS];
    streamed
        .read_join_frames(None, Some(1), 0, &mut out)
        .unwrap();
    assert!(
        streamed.source().total() <= PIECE + 64,
        "the first sound needs the first piece only"
    );
    read_entry(&mut streamed, 1, 4096).unwrap();
    let stored = streamed.entries()[1].stored_bytes as usize;
    assert!(
        streamed.source().total() <= stored + 64,
        "{} of {stored}",
        streamed.source().total()
    );

    streamed.source().reads.borrow_mut().clear();
    read_entry(&mut streamed, 0, 4096).unwrap();
    let parts: usize = [2, 3, 4].map(|n| bus_bytes(&bytes, n)).iter().sum();
    assert!(
        streamed.source().total() <= parts + 200,
        "{} of {parts}",
        streamed.source().total()
    );
}

fn bus_bytes(song: &[u8], seed: usize) -> usize {
    let archive = runepact_container::open_sasplay_archive(song, &[]).unwrap();
    archive
        .member(&format!("audio/bus{seed}.flac"))
        .unwrap()
        .len()
}

/// Reads all of a song, as playing each of its scenes and joins would.
fn read_all<R: ReadAt>(song: &mut StreamingSong<R>) -> Result<(), Refusal> {
    (0..song.entries().len()).try_for_each(|entry| read_entry(song, entry, 4096).map(|_| ()))
}

#[test]
fn damage_is_refused_and_nothing_of_it_sounds() {
    let bytes = song();
    let song = open(&bytes).unwrap();
    let archive = runepact_container::open_sasplay_archive(&bytes, &[]).unwrap();
    let begins = |name: &str| {
        let member = archive.member(&format!("audio/{name}.flac")).unwrap();
        bytes.windows(64).position(|w| w == &member[..64]).unwrap()
    };
    let long = begins("long");
    for (at, good) in [
        (long + 200, 0),
        (long + PIECE + 5, 200_000),
        (long + 2 * PIECE + 5, 400_000),
    ] {
        let mut bad = bytes.clone();
        bad[at] ^= 4;
        assert!(open(&bad).is_err());
        assert!(open_streaming(&bad[..], 0).is_err());
        let mut streamed = open_streaming_lazy(&bad[..], 64 * 1024).unwrap();
        let (mut heard, mut out) = (Vec::new(), [0.0; 4096 * CHANNELS]);
        let error = loop {
            let frames = (heard.len() / CHANNELS) as u64;
            match streamed.read_audio_frames(1, frames, &mut out) {
                Ok(got) => heard.extend(whole(&out[..got * CHANNELS])),
                Err(error) => break error,
            }
        };
        assert_eq!(error.code, Some(Code::MemberHashMismatch), "{error}");
        assert!(
            heard.len() >= good * CHANNELS
                && heard[..] == song.scenes[1].clip.samples()[..heard.len()]
        );
    }
    for name in ["bus2", "bus3", "bus4", "plain", "bridge"] {
        let mut bad = bytes.clone();
        bad[begins(name) + 20_000] ^= 1;
        assert!(open(&bad).is_err(), "{name}");
        assert!(open_streaming(&bad[..], 0).is_err(), "{name}");
        let error = read_all(&mut open_streaming_lazy(&bad[..], 0).unwrap()).unwrap_err();
        assert_eq!(
            error.code,
            Some(Code::MemberHashMismatch),
            "{name}: {error}"
        );
    }
}

/// The manifest's own claims about a member, changed in place so that only the reader can find out.
#[test]
fn a_member_that_is_not_what_the_manifest_says_as_a_whole_is_refused() {
    let bytes = song();
    let archive = runepact_container::open_sasplay_archive(&bytes, &[]).unwrap();
    let hash = sha256_hex(archive.member("audio/long.flac").unwrap());
    let swapped = replace(&bytes, hash.as_bytes(), "0".repeat(64).as_bytes());
    assert_eq!(
        open(&swapped).unwrap_err().code,
        Some(Code::MemberHashMismatch)
    );
    assert_eq!(
        open_streaming(&swapped[..], 0).unwrap_err().code,
        Some(Code::MemberHashMismatch)
    );
    let mut streamed = open_streaming_lazy(&swapped[..], 0).unwrap();
    for _ in 0..2 {
        assert_eq!(
            read_entry(&mut streamed, 1, 4096).unwrap_err().code,
            Some(Code::MemberHashMismatch)
        );
    }
    // It is known for good: what came before is not given any more either.
    assert!(streamed.read_audio_frames(1, 0, &mut [0.0; 8]).is_err());

    let (wrong, right) = (b"\"frameCount\": 600000", b"\"frameCount\": 600001");
    let longer = replace(&bytes, wrong, right);
    assert_eq!(
        open(&longer).unwrap_err().code,
        Some(Code::FlacMemberInvalid)
    );
    assert_eq!(
        open_streaming(&longer[..], 0).unwrap_err().code,
        Some(Code::FlacMemberInvalid)
    );
    let error = read_all(&mut open_streaming_lazy(&longer[..], 0).unwrap()).unwrap_err();
    assert_eq!(error.code, Some(Code::FlacMemberInvalid));
}

/// Changes the manifest and its two checksums.
fn replace(song: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let crc = |bytes: &[u8]| {
        !bytes.iter().fold(!0u32, |crc, &byte| {
            (0..8).fold(crc ^ u32::from(byte), |crc, _| {
                (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
            })
        })
    };
    let size = u32::from_le_bytes(song[18..22].try_into().unwrap()) as usize;
    let body = 30 + "manifest.json".len()..30 + "manifest.json".len() + size;
    let mut out = song.to_vec();
    let at = out[body.clone()]
        .windows(from.len())
        .position(|w| w == from)
        .unwrap();
    out[body.start + at..body.start + at + to.len()].copy_from_slice(to);
    let sum = crc(&out[body]).to_le_bytes();
    out[14..18].copy_from_slice(&sum);
    let end = out.len() - 22;
    let directory = u32::from_le_bytes(out[end + 16..end + 20].try_into().unwrap()) as usize;
    let entry = (out[directory..]
        .windows(13)
        .position(|w| w == b"manifest.json"))
    .unwrap()
        + directory
        - 46;
    out[entry + 16..entry + 20].copy_from_slice(&sum);
    out
}

#[test]
fn a_line_that_is_cut_loses_nothing() {
    let bytes = song();
    let song = open(&bytes).unwrap();
    let mut streamed = open_streaming_lazy(Line::new(&bytes), 64 * 1024).unwrap();
    for entry in 0..3 {
        streamed.source().cut.set(true);
        let error = streamed
            .read_audio_frames(entry, 0, &mut [0.0; 8])
            .unwrap_err();
        assert!(error.message.contains("I/O"), "{error}");
        streamed.source().cut.set(false);
        assert!(
            read_entry(&mut streamed, entry, 4096).unwrap() == song.scenes[entry].clip.samples()
        );
    }
}

#[test]
fn the_same_archives_open_and_the_same_are_refused() {
    let small = {
        let mut b = Builder {
            members: BTreeMap::new(),
        };
        let one = b.asset("one", flac(&noise(300, 9, 60), 4096), 300, true);
        let two = b.asset("two", flac(&noise(200, 8, 60), 4096), 200, false);
        b.members
            .insert("notes/extra.txt".into(), b"nothing names this".to_vec());
        let nodes = [
            node("one", baked("stereo-master", &[one])),
            node("two", baked("stereo-master", &[two])),
        ];
        pack(&["one", "two"], &nodes, &[], &b.members)
    };
    same(
        &open(&small).unwrap(),
        &mut open_streaming(&small[..], 0).unwrap(),
        512,
    );
    // A comment after the end is allowed.
    let mut noted = small.clone();
    let at = noted.len() - 2;
    noted[at..].copy_from_slice(&5u16.to_le_bytes());
    noted.extend(b"hello");
    same(
        &open(&noted).unwrap(),
        &mut open_streaming_lazy(&noted[..], 0).unwrap(),
        512,
    );

    for cut in (0..small.len()).step_by(97).chain([small.len() - 1]) {
        assert!(
            open_streaming_lazy(&small[..cut], 0).is_err(),
            "cut at {cut}"
        );
    }
    for at in 0..small.len() {
        let mut bad = small.clone();
        bad[at] ^= 0x10;
        let (eager, lazy) = (
            open_streaming(&bad[..], 0),
            open_streaming_lazy(&bad[..], 0),
        );
        assert_eq!(open(&bad).is_ok(), eager.is_ok(), "byte {at}");
        if let Ok(mut lazy) = lazy {
            let read = read_all(&mut lazy);
            assert!(eager.is_err() || read.is_ok(), "byte {at}");
        }
    }
}

#[test]
fn a_song_of_one_scene_meets_itself_as_when_it_is_read_whole() {
    let ramp: Vec<i32> = (0..5_000)
        .flat_map(|at| [at * 4 - 9_000, 9_000 - at * 3])
        .collect();
    for (sound, fades) in [(ramp, 480), (noise(5_000, 3, 50), 0)] {
        let mut b = Builder {
            members: BTreeMap::new(),
        };
        let asset = b.asset("only", flac(&sound, 4096), 5_000, true);
        let bytes = pack(
            &["only"],
            &[node("only", baked("stereo-master", &[asset]))],
            &[],
            &b.members,
        );
        let song = open(&bytes).unwrap();
        assert_eq!(song.join(Some(0), Some(0)).unwrap().clip.frames(), fades);
        same(&song, &mut open_streaming_lazy(&bytes[..], 0).unwrap(), 512);
    }
}

/// A song of one scene with this sound.
fn alone(sound: &[i32]) -> Vec<u8> {
    let mut b = Builder {
        members: BTreeMap::new(),
    };
    let frames = sound.len() / CHANNELS;
    let asset = b.asset("only", flac(sound, 4096), frames, true);
    let only = node("only", baked("stereo-master", &[asset]));
    pack(&["only"], &[only], &[], &b.members)
}

#[test]
fn the_loop_of_a_song_of_one_scene_is_found_from_its_pieces() {
    let ramp = |frames: i32| -> Vec<i32> {
        (0..frames)
            .flat_map(|at| [at * 4 - 9_000, 9_000 - at * 3])
            .collect()
    };
    let mut right_only = vec![0; 10_000];
    right_only[9_999] = 900;
    right_only[9_997] = 450;
    for (sound, fades) in [
        (ramp(5_000), true),
        (ramp(960), true),
        (ramp(959), false),
        (noise(5_000, 3, 50), false),
        (right_only, true),
    ] {
        let bytes = alone(&sound);
        let song = open(&bytes).unwrap();
        let whole = song.join(Some(0), Some(0)).unwrap();
        assert_eq!(whole.clip.frames() > 0, fades);
        let scene = song.scenes[0].clip.samples().as_chunks::<CHANNELS>().0;
        for piece in [1, 7, 479, 480, 481, 4096, scene.len()] {
            let mut scan = SeamScan::new(scene.len());
            for piece in scene.chunks(piece) {
                assert_eq!(scan.clone().finish(), None);
                scan.add(piece);
                scan.add(&[]);
            }
            match scan.clone().finish().unwrap() {
                Seam::Cut => assert!(!fades),
                Seam::Fade(faded) => assert_eq!(faded.as_flattened(), whole.clip.samples()),
            }
            scan.add(&scene[..1]);
            assert_eq!(scan.finish(), None);
        }
    }
}

#[test]
fn a_loop_s_fade_and_its_limit_are_these() {
    let seam = |scene: &[[i16; 2]]| {
        let mut scan = SeamScan::new(scene.len());
        scan.add(scene);
        scan.finish().unwrap()
    };
    // The jump back to the first frame is as large as the largest step inside: clean. One more: not.
    let mut scene = vec![[0, 0]; 1_000];
    scene[500..].fill([0, 700]);
    assert_eq!(seam(&scene), Seam::Cut);
    scene[999] = [0, 701];
    scene[998] = [0, 700];
    let Seam::Fade(faded) = seam(&scene) else {
        panic!("a jump of 701 after steps of 700 fades");
    };
    assert_eq!((faded[0], faded[479]), ([0, 700], [0, 0]));

    let scene: Vec<[i16; 2]> = (0..1_000)
        .map(|at| [at * 31 - 9_001, 8_009 - at * 17])
        .collect();
    let Seam::Fade(faded) = seam(&scene) else {
        panic!("a ramp fades");
    };
    for (at, frame) in faded.iter().enumerate() {
        for channel in 0..CHANNELS {
            let (out, into) = (scene[520 + at][channel], scene[at][channel]);
            let mixed = (f64::from(out) * (479 - at) as f64 + f64::from(into) * at as f64) / 479.0;
            assert_eq!(f64::from(frame[channel]), mixed.round(), "{at}");
        }
    }
}

#[test]
fn a_song_of_one_scene_opens_without_its_sound_when_its_loop_is_left_out() {
    let limits = Limits::default();
    let bytes = alone(&noise(600_000, 1, 90));
    assert!(bytes.len() > 2 * PIECE);
    let mut streamed = open_streaming_unlooped_with(Line::new(&bytes), 0, &limits).unwrap();
    let read = streamed.source().total();
    assert!(read < 64 * 1024, "{read}");
    assert!(streamed.join(Some(0), Some(0)).is_none());
    let mut with_loop = open_streaming_lazy(&bytes[..], 0).unwrap();
    assert!(with_loop.join(Some(0), Some(0)).is_some());
    assert_eq!(
        read_entry(&mut streamed, 0, 4096).unwrap(),
        read_entry(&mut with_loop, 0, 4096).unwrap()
    );

    // The shortest that fades.
    let shortest = alone(&(0..960).flat_map(|at| [at * 9, 0]).collect::<Vec<i32>>());
    let streamed = open_streaming_unlooped_with(&shortest[..], 0, &limits).unwrap();
    assert!(streamed.join(Some(0), Some(0)).is_none());
    let whole = open(&shortest).unwrap();
    assert_eq!(whole.join(Some(0), Some(0)).unwrap().clip.frames(), 480);
    same(
        &whole,
        &mut open_streaming_lazy(&shortest[..], 0).unwrap(),
        512,
    );

    // Too short to fade: known without its sound. Several scenes: as ever.
    for bytes in [alone(&noise(959, 1, 90)), song()] {
        let whole = open(&bytes).unwrap();
        let mut streamed = open_streaming_unlooped_with(&bytes[..], 0, &limits).unwrap();
        same(&whole, &mut streamed, 512);
    }
}

#[test]
fn a_player_s_limits_hold_before_any_sound_is_read() {
    let bytes = song();
    let song = open(&bytes).unwrap();
    let stored = u64::from(u32::MAX);
    let member = open_streaming_lazy(&bytes[..], 0).unwrap().entries()[1].stored_bytes;
    let frames = 600_000 + 40_000 + 33_333 + 51_001 + 50_000 + 9_000;
    let fits = Limits {
        stored_bytes: stored,
        member_bytes: member,
        decoded_frames: frames,
        scenes: 3,
    };
    assert!(open_with(&bytes, &fits).is_ok());
    let line = Line::new(&bytes);
    assert!(open_streaming_lazy_with(line, 0, &fits).is_ok());
    for (limits, name) in [
        (
            Limits {
                member_bytes: member - 1,
                ..fits
            },
            "memberBytes",
        ),
        (
            Limits {
                decoded_frames: frames - 1,
                ..fits
            },
            "decodedFrames",
        ),
        (Limits { scenes: 2, ..fits }, "scenes"),
        (
            Limits {
                stored_bytes: bytes.len() as u64 - 1,
                ..fits
            },
            "storedBytes",
        ),
    ] {
        for error in [
            open_with(&bytes, &limits).unwrap_err(),
            open_streaming_lazy_with(&bytes[..], 0, &limits).unwrap_err(),
        ] {
            assert_eq!(error.code, Some(Code::SongOverPlayerLimit));
            assert!(error.message.starts_with(name), "{error}");
        }
    }
    assert_eq!(song.scenes.len(), 3);
}

#[test]
fn few_pieces_are_held_at_a_time() {
    let bytes = song();
    let mut streamed = open_streaming_lazy(&bytes[..], 64 * 1024).unwrap();
    let mut out = [0.0; 1024 * CHANNELS];
    let mut twos = 0;
    for at in (0..600_000).step_by(1024) {
        streamed.read_audio_frames(1, at, &mut out).unwrap();
        assert!(streamed.piece_bytes() <= 2 * PIECE);
        twos += usize::from(streamed.piece_bytes() > PIECE);
    }
    assert!(twos < 40, "two pieces were held {twos} times of 586");

    let size = |streamed: &StreamingSong<_>, name: &str| streamed.entry(name).unwrap().stored_bytes;
    let bridge = size(&streamed, "bridge");
    for entry in ["long", "bridge"] {
        streamed.read_audio_frames(entry, 0, &mut out).unwrap();
    }
    streamed.read_audio_frames(0, 0, &mut out).unwrap();
    let buses: usize = [2, 3, 4].map(|n| bus_bytes(&bytes, n)).iter().sum();
    assert_eq!(streamed.piece_bytes(), buses + bridge as usize);
    // A whole song that was checked when it was opened needs none.
    let mut checked = open_streaming(&bytes[..], 0).unwrap();
    checked.read_audio_frames(1, 0, &mut out).unwrap();
    assert_eq!(checked.piece_bytes(), 0);
}

#[test]
fn only_what_sounds_by_itself_is_an_entry() {
    let bytes = song();
    let mut streamed = open_streaming_lazy(&bytes[..], 0).unwrap();
    let listed = streamed.entries().len();
    assert!(
        streamed
            .read_audio_frames(listed - 1, 0, &mut [0.0; 8])
            .is_ok()
    );
    assert!(
        streamed
            .read_audio_frames(listed, 0, &mut [0.0; 8])
            .is_err()
    );
    for (index, entry) in streamed.entries().iter().enumerate() {
        assert_eq!(entry.index, index);
        assert_eq!(entry.path.is_empty(), entry.stored_bytes == 0);
    }
}

#[test]
fn checksums_may_be_in_capitals_and_none_may_be_missing() {
    let bytes = song();
    let archive = runepact_container::open_sasplay_archive(&bytes, &[]).unwrap();
    let long = archive.member("audio/long.flac").unwrap();
    let mut capitals = bytes.clone();
    for hash in [sha256_hex(long), sha256_hex(&long[..PIECE])] {
        capitals = replace(&capitals, hash.as_bytes(), hash.to_uppercase().as_bytes());
    }
    assert!(open(&capitals).is_ok());
    read_all(&mut open_streaming_lazy(&capitals[..], 0).unwrap()).unwrap();

    let manifest = archive.member("manifest.json").unwrap();
    let last = sha256_hex(&long[2 * PIECE..]);
    let at = manifest
        .windows(64)
        .position(|w| w == last.as_bytes())
        .unwrap();
    let comma = manifest[..at].iter().rposition(|b| *b == b',').unwrap();
    let entry = &manifest[comma..at + 65];
    let missing = replace(&bytes, entry, &vec![b' '; entry.len()]);
    let code = Some(Code::MemberHashMismatch);
    assert_eq!(open(&missing).unwrap_err().code, code);
    assert_eq!(open_streaming_lazy(&missing[..], 0).unwrap_err().code, code);
}

#[test]
fn a_deeper_sound_is_refused_and_not_cut_to_16_bits() {
    let mut b = Builder {
        members: BTreeMap::new(),
    };
    let deep = scriptorium_flac::encode_stereo(&noise(900, 2, 60), RATE, 24, 4096).unwrap();
    let asset = b.asset("deep", deep, 900, true);
    let other = b.asset("other", flac(&noise(900, 3, 60), 4096), 900, true);
    let nodes = [
        node("deep", baked("stereo-master", &[asset])),
        node("other", baked("stereo-master", &[other])),
    ];
    let bytes = pack(&["deep", "other"], &nodes, &[], &b.members);
    let code = open(&bytes).unwrap_err().code;
    assert_eq!(open_streaming(&bytes[..], 0).unwrap_err().code, code);
    assert_eq!(
        read_all(&mut open_streaming_lazy(&bytes[..], 0).unwrap())
            .unwrap_err()
            .code,
        code
    );
}

#[test]
fn a_directory_that_lies_is_refused_as_by_the_reader_of_a_whole_song() {
    let mut b = Builder {
        members: BTreeMap::new(),
    };
    let one = b.asset("one", flac(&noise(300, 9, 60), 4096), 300, true);
    let two = b.asset("two", flac(&noise(200, 8, 60), 4096), 200, true);
    b.members.insert("audio/a-note.txt".into(), b"a".to_vec());
    b.members.insert("audio/b-note.txt".into(), b"b".to_vec());
    let nodes = [
        node("one", baked("stereo-master", &[one])),
        node("two", baked("stereo-master", &[two])),
    ];
    let bytes = pack(&["one", "two"], &nodes, &[], &b.members);
    assert!(open(&bytes).is_ok());
    for (from, to) in [
        ("audio/a-note.txt", "audio/b-note.txt"),
        ("audio/a-note.txt", "audio/../ote.txt"),
        ("audio/a-note.txt", "/audio/-note.txt"),
        ("audio/a-note.txt", "audio\\a-note.txt"),
    ] {
        let mut lies = bytes.clone();
        while let Some(at) = lies.windows(16).position(|w| w == from.as_bytes()) {
            lies[at..at + 16].copy_from_slice(to.as_bytes());
        }
        assert!(open(&lies).is_err(), "{to}");
        assert!(open_streaming_lazy(&lies[..], 0).is_err(), "{to}");
    }
    // The last member reaches into the directory.
    let mut lies = bytes.clone();
    let named = lies
        .windows(14)
        .rposition(|w| w == b"audio/two.flac")
        .unwrap();
    for at in [named - 26, named - 22] {
        let size = u32::from_le_bytes(lies[at..at + 4].try_into().unwrap()) + 1;
        lies[at..at + 4].copy_from_slice(&size.to_le_bytes());
    }
    let code = Some(Code::ArchiveMalformed);
    assert_eq!(open(&lies).unwrap_err().code, code);
    assert_eq!(
        read_all(&mut open_streaming_lazy(&lies[..], 0).unwrap())
            .unwrap_err()
            .code,
        code
    );
}

#[test]
fn what_the_artist_allows_is_told_by_every_way_to_open() {
    let song = |pact: Value| {
        let mut b = Builder {
            members: BTreeMap::new(),
        };
        let sound = b.asset("a", flac(&noise(96_000, 1, 60), 4096), 96_000, true);
        let node = node("a", baked("stereo-master", &[sound]));
        pack_with(&pact, &["a"], &[node], &[], &b.members)
    };
    for (pact, told) in [
        (json!({}), [true, true, true, false]),
        (
            json!({"allowOverlayAudio": false}),
            [false, true, true, false],
        ),
        (
            json!({"allowMasterProcessing": false}),
            [true, false, true, false],
        ),
        (
            json!({"allowTraversalSteering": false}),
            [true, true, false, false],
        ),
        (json!({"lockedHarmony": true}), [true, true, true, true]),
    ] {
        let bytes = song(pact);
        let flags = |pact: &runepact_reader::ArtistPact| {
            [
                pact.allow_overlay_audio,
                pact.allow_master_processing,
                pact.allow_traversal_steering,
                pact.locked_harmony,
            ]
        };
        assert_eq!(flags(runepact_reader::open(&bytes).unwrap().pact()), told);
        assert_eq!(
            flags(open_streaming(&bytes[..], 1 << 20).unwrap().pact()),
            told
        );
        assert_eq!(
            flags(open_streaming_lazy(&bytes[..], 1 << 20).unwrap().pact()),
            told
        );
    }
}
