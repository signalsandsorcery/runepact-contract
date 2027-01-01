""".sasplay conformance kit 3, for every reader.

Usage:
  python3 -EB conformance_kit.py make NEW_DIR     (3 to 15 minutes, by machine)
  python3 -EB conformance_kit.py check KIT_DIR    (the Python references against the kit's expected.json)

`make` writes one folder of 52 songs. Eight play: version 2; version 3; version 3 with generated entrances and exits;
a large-archive-v1 song with 16 KiB chunks and provenance.json; a large song with a silent 2-minute scene at the real
1 MiB chunk cap; and large songs of one scene, one scene with a fading seam, and two scenes. Forty-four are refused,
covering every coded refusal, each derived from a playing song by one change: damaged bytes, frames out of order,
chunk boundaries, provenance, frame counts, unknown fixed values and versions, a missing base feature, a manifest that
is not JSON or UTF-8, a damaged directory name, a pin whose sha256 is wrong while its chunks match, and scene counts a
profile does not hold (a large song has 1 to 15 scenes, any other song exactly 3). Kit 3 keeps every song of kit 2 byte for byte and adds nine.
expected.json also lists `limits` (for a short and a large song and each player limit, the song plays at its own figure and is
refused one below it with SONG_OVER_PLAYER_LIMIT) and `answerCodes` (the scene-request and Stay answers, 0 to 18).
expected.json lists, for every file, its bytes and sha256 and either:
- "expect": "play", with the route a reader must reproduce: `route` (6 steps of the arrangement, chained as
  endless_route.py chains them), `stoppedRoute` (3 steps, then the exit) and `firstAudioAtByte`. For the version 2
  and 3 songs that byte is progressive_reader.py's (the first route member complete and verified); for the large
  song it is chunked_reader.py's (the entrance's first chunk and the first scene's first chunk verified); or
- "expect": a refusal code, with the reference's exact `message` (for logs; what to tell a listener is in
  the README beside the generator).

A reader conforms when every "play" song gives the same step digests, chains and first-audio byte, and every other
song is refused with exactly its code before any of its audio plays. Codes outside the file (NETWORK_STALLED,
ARCHIVE_TRUNCATED) come from the transfer, not the song; http_source.py scripts those. READER_FAULT is never
expected: it means a reader defect.

Every song here is generated (bridge_standins.py tones), deterministic on one libm; nothing is downloaded or sent.
"""

import argparse
from hashlib import sha256
import json
from pathlib import Path
import shutil
import sys
from unittest import mock
from zipfile import ZipFile, ZipInfo
import wave

import bridge_standins
import chunked_reader
from endless_route import listing
from flac_codec import FlacError
import large_archive
from package_folder import EXPERIMENTAL_LOCAL, STAY, package, stay_taper
from progressive_reader import FileSource, Reader
from stream_reference import FormatRefusal, Limits, TrimRefusal, inspect, within
from wav_folder import Refusal

KIT_VERSION = 3                        # 2: added eight version 3 refusals. 3: songs of one and two
# scenes, SCENE_COUNT_OUT_OF_RANGE, a player's limits, the answer codes
BPM = 120
SMALL_CHUNK = 16 * 1024
ROUTE_STEPS, STOP_STEPS = 6, 3
RECORD = {"model": "kit-model", "prompt": "a riser into B", "generatedAt": "2026-12-17T00:00:00Z",
          "sourceOptionSha256": "1" * 64, "approvedBridgeSha256": "2" * 64}


def rewrite(archive, target, change):
    """A copy of `archive`, members in the same order, after `change(manifest, members)` (a dict by name; a member
    the change deletes is left out). A change with `raw = True` writes manifest.json's bytes itself (a
    manifest that isn't JSON or UTF-8, its CRC redone by the ZIP writer); one with `after` rewrites the finished
    archive's bytes (a damaged directory name)."""
    with ZipFile(archive) as source:
        names = [info.filename for info in source.infolist()]
        members = {name: source.read(name) for name in names}
    manifest = json.loads(members["manifest.json"])
    change(manifest, members)
    if not getattr(change, "raw", False):
        members["manifest.json"] = json.dumps(manifest, sort_keys=True).encode()
    with open(target, "xb") as handle, ZipFile(handle, "w") as out:
        for name in (name for name in names if name in members):
            entry = ZipInfo(name)
            entry.create_system = 3
            entry.external_attr = 0o100644 << 16
            out.writestr(entry, members[name])
    if getattr(change, "after", None):
        target.write_bytes(change.after(target.read_bytes()))
    return target


def raw_manifest(damage):
    """manifest.json's bytes damaged, its CRC redone, so only its content is wrong."""
    def change(manifest, members):
        members["manifest.json"] = damage(json.dumps(manifest, sort_keys=True).encode())
    change.raw = True
    return change


def directory_name_byte(index, value=0xFF, offset=0):
    """One byte of the `index`-th central-directory file name set to `value` (a bad download)."""
    def after(data):
        at = data.rindex(b"PK\x05\x06")
        start = int.from_bytes(data[at + 16:at + 20], "little")
        for _ in range(index):
            names, extra, notes = (int.from_bytes(data[start + k:start + k + 2], "little") for k in (28, 30, 32))
            start += 46 + names + extra + notes
        data = bytearray(data)
        data[start + 46 + offset] = value
        return bytes(data)
    change = lambda manifest, members: None
    change.after = after
    return change


def treatment(manifest, source, destination):
    for row in manifest["edits"]["treatments"]:
        if (row["from"].get("sceneId"), row["to"].get("sceneId")) == (source, destination):
            return row
    raise KeyError((source, destination))


def frames_of(manifest, asset):
    return manifest["assets"][asset]["frames"]


def member(asset, change):
    """Change an audio member and re-pin its sha256, so the member's own rules are what refuses it."""
    def edit(manifest, members):
        pin = manifest["assets"][asset]
        members[pin["path"]] = change(members[pin["path"]])
        pin["sha256"] = sha256(members[pin["path"]]).hexdigest()
        for binding in (manifest["edits"]["artistStay"], *manifest["edits"]["repeatRegions"]):
            if binding["assetId"] == asset:
                binding["assetSha256"] = pin["sha256"]
    return edit


def flip(at):
    return lambda data: data[:at] + bytes([data[at] ^ 0x40]) + data[at + 1:]


def set_trim(pair, **trims):
    def edit(manifest, members):
        treatment(manifest, *pair).update(**{key: value(manifest) for key, value in trims.items()})
    return edit


def bridge_frames(manifest, pair):
    return frames_of(manifest, treatment(manifest, *pair)["overlapAsset"])


def scene_frames(manifest, scene):
    return frames_of(manifest, f"clip-{scene}")


def features(change):
    def edit(manifest, members):
        manifest["requiredFeatures"] = change(manifest["requiredFeatures"])
    return edit


def set_field(*path, value):
    """One manifest field set to `value` (cases)."""
    def edit(manifest, members):
        node = manifest
        for key in path[:-1]:
            node = node[key]
        node[path[-1]] = value
    return edit


def stale_stay(manifest, members):
    manifest["edits"]["artistStay"]["assetSha256"] = "0" * 64


def chunk_shift(manifest, members):
    manifest["assets"]["clip-b"]["chunks"][1][1] += 4096


def chunk_damage(manifest, members):
    """One byte of a chunked member changed in transit; the pin is left as it was (the chunk names it)."""
    path = manifest["assets"]["clip-a"]["path"]
    members[path] = members[path][:-40] + bytes([members[path][-40] ^ 1]) + members[path][-39:]


def provenance_date(manifest, members):
    manifest["assets"]["a-to-b"]["provenance"]["generatedAt"] = "2026-02-31T02:00:00Z"


def damaged_audio(manifest, members):
    """One audio byte changed in transit: the pin is left as it was."""
    path = manifest["assets"]["clip-b"]["path"]
    data = members[path]
    members[path] = data[:len(data) // 2] + bytes([data[len(data) // 2] ^ 0x10]) + data[len(data) // 2 + 1:]


def frames_swapped(manifest, members):
    """Two FLAC frames of clip-b swapped by a faulty writer, with the member sha256 and every chunk hash made to
    agree with the changed bytes: only the frames' own numbers show it."""
    from flac_codec import frame_starts, streaminfo
    pin = manifest["assets"]["clip-b"]
    data = members[pin["path"]]
    head = streaminfo(data)[1]
    cuts = [at for at, _ in frame_starts(data)] + [len(data)]
    frames = [data[a:b] for a, b in zip(cuts, cuts[1:])]
    frames[20], frames[21] = frames[21], frames[20]
    changed = data[:head] + b"".join(frames)
    with mock.patch.object(large_archive, "CHUNK_BYTES", SMALL_CHUNK):
        pin["chunks"] = large_archive.chunk_table(changed)
    members[pin["path"]] = changed
    pin["sha256"] = sha256(changed).hexdigest()


def chunks_merged(manifest, members):
    """Two chunks of the silent 2-minute scene merged into one: 256 frames, about 4 KiB coded."""
    pin = manifest["assets"][manifest["song"]["scenes"]["d"]["asset"]]
    table, data = pin["chunks"], members[pin["path"]]
    at = sum(entry[2] for entry in table[:3])
    count = table[3][2] + table[4][2]
    table[3:5] = [[sha256(data[at:at + count]).hexdigest(), table[3][1], count]]


def boundary_inside_frame(manifest, members, shift=7):
    """The boundary between clip-b's chunks 1 and 2 moved `shift` bytes into a frame; both chunk hashes redone.
    With 2 (B 906), chunk 1 ends inside the next frame's header."""
    pin = manifest["assets"]["clip-b"]
    table, data = pin["chunks"], members[pin["path"]]
    table[1][2] += shift
    table[2][2] -= shift
    for index in (1, 2):
        first = sum(entry[2] for entry in table[:index])
        table[index][0] = sha256(data[first:first + table[index][2]]).hexdigest()


def boundary_in_a_header(manifest, members):
    boundary_inside_frame(manifest, members, 2)


def reference_without_bytes(manifest, members):
    """The manifest's provenance reference without its `bytes`."""
    del manifest["provenance"]["bytes"]


def provenance_on_a_pin(manifest, members):
    """A provenance record on an audio pin of a large song."""
    manifest["assets"]["a-to-b"]["provenance"] = json.loads(members["provenance.json"])["assets"]["a-to-b"]


def provenance_missing(manifest, members):
    """provenance.json left out; the manifest still names it."""
    del members["provenance.json"]


def frames_plus_one(manifest, members):
    """clip-a's pin says one frame more than its audio (and its bindings follow, so only the count is wrong)."""
    manifest["assets"]["clip-a"]["frames"] += 1


def large_provenance(manifest, members):
    members["provenance.json"] = members["provenance.json"].replace(b"kit-model", b"kit-modeL")


# (file, base song, change, expected code). One file per coded refusal; PROVENANCE_INVALID twice (in a pin, and in a
# large song's provenance.json) and FLAC_DECODE_MISMATCH twice (a damaged frame CRC, and frames a writer put out of
# order with every hash agreeing).
def more_scenes(count):
    """Kit 3: `count` more scenes in song.scenes, each naming scene a's asset. Only the count is wrong."""
    def edit(manifest, members):
        scenes = manifest["song"]["scenes"]
        spare = [letter for letter in "defghijklmnopqrstuvwxyz" if letter not in scenes]
        for letter in spare[:count]:
            scenes[letter] = dict(scenes["a"])
    return edit


def without_the_exit(manifest, members):
    """Kit 3: the one-scene song (manifest, scene, entrance, exit) without its exit member: three members."""
    row = next(row for row in manifest["edits"]["treatments"] if row["to"]["kind"] == "silence")
    del members[manifest["assets"][row["overlapAsset"]]["path"]]


def listed_members(count):
    """Kit 3: the end record's two member counts set to `count`; nothing else changes."""
    def after(data):
        at = data.rindex(b"PK\x05\x06")
        return data[:at + 8] + count.to_bytes(2, "little") * 2 + data[at + 12:]
    change = lambda manifest, members: None
    change.after = after
    return change


REFUSALS = (
    ("refuse-unsupported-format-version.sasplay", "v3", lambda m, _: m.update(proposalVersion=4),
     "UNSUPPORTED_FORMAT_VERSION"),
    ("refuse-unknown-required-feature.sasplay", "v3", features(lambda f: [*f, "future-feature-v1"]),
     "UNKNOWN_REQUIRED_FEATURE"),
    ("refuse-missing-required-feature.sasplay", "v3", features(lambda f: [x for x in f if x != "flac-members-v1"]),
     "MISSING_REQUIRED_FEATURE"),
    ("refuse-member-codec-mismatch.sasplay", "v3", lambda m, _: m["assets"]["clip-a"].update(codec="FLAC"),
     "MEMBER_CODEC_MISMATCH"),
    ("refuse-provenance-invalid.sasplay", "v3", provenance_date, "PROVENANCE_INVALID"),
    ("refuse-flac-member-invalid.sasplay", "v3",
     member("clip-a", lambda d: d[:4] + bytes([0x00]) + d[5:42] + bytes([0x81, 0, 0, 4]) + bytes(4) + d[42:]),
     "FLAC_MEMBER_INVALID"),
    ("refuse-flac-decode-mismatch.sasplay", "v3", member("clip-c", flip(200)), "FLAC_DECODE_MISMATCH"),
    ("refuse-asset-sha-mismatch.sasplay", "v3", stale_stay, "ASSET_SHA_MISMATCH"),
    ("refuse-bridge-trims-mixed.sasplay", "v3",
     set_trim(("a", "b"), destinationTrim=lambda m: [0, bridge_frames(m, ("a", "b"))]), "BRIDGE_TRIMS_MIXED"),
    ("refuse-bridge-trims-unequal.sasplay", "v3", set_trim(("a", "b"), destinationTrim=lambda m: [0, 48]),
     "BRIDGE_TRIMS_UNEQUAL"),
    ("refuse-trim-longer-than-join.sasplay", "v3",
     set_trim(("b", "c"), sourceTrim=lambda m: [scene_frames(m, "b") - bridge_frames(m, ("b", "c")) - 1,
                                                scene_frames(m, "b")],
              destinationTrim=lambda m: [0, bridge_frames(m, ("b", "c")) + 1]), "TRIM_LONGER_THAN_JOIN"),
    ("refuse-trim-not-at-scene-edge.sasplay", "v3",
     set_trim(("a", "b"), sourceTrim=lambda m: [scene_frames(m, "a") - 97, scene_frames(m, "a") - 1]),
     "TRIM_NOT_AT_SCENE_EDGE"),
    ("refuse-silence-entrance-trim.sasplay", "v3", set_trim((None, "a"), destinationTrim=lambda m: [0, 0]),
     "SILENCE_ENTRANCE_TRIM"),
    ("refuse-silence-exit-trim.sasplay", "v3",
     set_trim(("a", None), sourceTrim=lambda m: [scene_frames(m, "a") - 96, scene_frames(m, "a")]),
     "SILENCE_EXIT_TRIM"),
    ("refuse-chunk-table-invalid.sasplay", "large", chunk_shift, "CHUNK_TABLE_INVALID"),
    ("refuse-chunk-hash-mismatch.sasplay", "large", chunk_damage, "CHUNK_HASH_MISMATCH"),
    ("refuse-large-provenance-invalid.sasplay", "large", large_provenance, "PROVENANCE_INVALID"),
    ("refuse-member-hash-mismatch.sasplay", "v3", damaged_audio, "MEMBER_HASH_MISMATCH"),
    # A pin sha256 that is wrong while every chunk matches; refused at open, or by a
    # streaming reader at the member's end (it plays to that end, then stops)
    ("refuse-large-pin-wrong-chunks-good.sasplay", "large",
     lambda manifest, members: manifest["assets"]["a-to-b"].update(sha256="0" * 64), "MEMBER_HASH_MISMATCH"),
    ("refuse-large-frames-out-of-order.sasplay", "large", frames_swapped, "FLAC_DECODE_MISMATCH"),
    ("refuse-chunk-over-128-frames.sasplay", "silent", chunks_merged, "CHUNK_TABLE_INVALID"),
    ("refuse-chunk-boundary-inside-a-frame.sasplay", "large", boundary_inside_frame, "CHUNK_TABLE_INVALID"),
    ("refuse-provenance-missing.sasplay", "large", provenance_missing, "PROVENANCE_INVALID"),
    ("refuse-frame-count-wrong.sasplay", "large", frames_plus_one, "FLAC_MEMBER_INVALID"),
    ("refuse-chunk-ends-in-a-frame-header.sasplay", "large", boundary_in_a_header, "CHUNK_TABLE_INVALID"),
    ("refuse-provenance-reference-without-bytes.sasplay", "large", reference_without_bytes, "PROVENANCE_INVALID"),
    ("refuse-provenance-on-a-pin.sasplay", "large", provenance_on_a_pin, "PROVENANCE_INVALID"),
    # Structural damage is ARCHIVE_MALFORMED in a version 3 song, never READER_FAULT
    ("refuse-manifest-not-json.sasplay", "large", raw_manifest(lambda data: data[:-1]), "ARCHIVE_MALFORMED"),
    ("refuse-manifest-not-utf8.sasplay", "large", raw_manifest(lambda data: data[:1] + b"\xff" + data[1:]),
     "ARCHIVE_MALFORMED"),
    ("refuse-directory-name-damaged.sasplay", "large", directory_name_byte(1), "ARCHIVE_MALFORMED"),
    # Fixed values, wherever they appear
    ("refuse-unknown-kind-treatment-from.sasplay", "large",
     set_field("edits", "treatments", 0, "from", "kind", value="silense"), "UNKNOWN_KIND"),
    ("refuse-unknown-kind-treatment-to.sasplay", "large",
     set_field("edits", "treatments", 1, "to", "kind", value="scne"), "UNKNOWN_KIND"),
    ("refuse-unknown-kind-treatment.sasplay", "large",
     set_field("edits", "treatments", -1, "kind", value="fadee"), "UNKNOWN_KIND"),
    ("refuse-unknown-kind-transition-from.sasplay", "large",
     set_field("directedTransitions", 0, "from", "kind", value="silense"), "UNKNOWN_KIND"),
    ("refuse-unknown-kind-transition-to.sasplay", "large",
     set_field("directedTransitions", 1, "to", "kind", value="Scene"), "UNKNOWN_KIND"),
    ("refuse-unknown-authored-kind.sasplay", "large",
     set_field("directedTransitions", -1, "authoredKind", value="entrence"), "UNKNOWN_KIND"),
    ("refuse-unknown-edits-version.sasplay", "v3", set_field("edits", "version", value=2), "UNKNOWN_EDITS_VERSION"),
    ("refuse-missing-base-feature.sasplay", "v3", features(lambda f: [x for x in f if x != "one-sided-fades-v1"]),
     "MISSING_REQUIRED_FEATURE"),
    # kit 3: a number of scenes the format does not hold is its own code, not a damaged archive
    ("refuse-two-scenes-without-large.sasplay", "two", features(lambda f: [x for x in f if x != "large-archive-v1"]),
     "SCENE_COUNT_OUT_OF_RANGE"),
    ("refuse-four-scenes-without-large.sasplay", "v3", more_scenes(1), "SCENE_COUNT_OUT_OF_RANGE"),
    ("refuse-sixteen-scenes.sasplay", "large", more_scenes(13), "SCENE_COUNT_OUT_OF_RANGE"),
    ("refuse-no-scenes.sasplay", "large", lambda m, _: m["song"]["scenes"].clear(), "SCENE_COUNT_OUT_OF_RANGE"),
    ("refuse-three-members.sasplay", "one", without_the_exit, "SCENE_COUNT_OUT_OF_RANGE"),
    ("refuse-end-record-lists-259-members.sasplay", "large", listed_members(259), "SCENE_COUNT_OUT_OF_RANGE"),
)

PLAYS = ("play-v2.sasplay", "play-v3.sasplay", "play-v3-generated-edges.sasplay", "play-large.sasplay",
         "play-large-silent-scene.sasplay",
         # kit 3: a large song has 1 to 15 scenes. One scene meets itself at its loop seam: clean in the first
         # (the seam is literal), with a jump in the second (the seam gets the 480-frame default fade).
         "play-large-one-scene.sasplay", "play-large-one-scene-fade-seam.sasplay", "play-large-two-scenes.sasplay")
BASES = {"v2": "play-v2.sasplay", "v3": "play-v3.sasplay", "edges": "play-v3-generated-edges.sasplay",
         "large": "play-large.sasplay", "silent": "play-large-silent-scene.sasplay",
         "one": "play-large-one-scene.sasplay", "two": "play-large-two-scenes.sasplay"}
RAMP_FRAMES = 4 * 96_000                    # kit 3: four bars at 120 BPM whose last frame is far from its first

# Kit 3: a player's limits. For each song and each limit, the song plays with the limit at exactly what the song
# has, and is refused with SONG_OVER_PLAYER_LIMIT with the limit one lower. The message names the limit first.
LIMIT_CODE = "SONG_OVER_PLAYER_LIMIT"
LIMIT_SONGS = ("play-v3.sasplay", "play-large.sasplay")
LIMIT_NAMES = {"storedBytes": "stored_bytes", "memberBytes": "member_bytes", "decodedFrames": "decoded_frames",
               "scenes": "scenes"}

# Kit 3: what a player answers to a Stay and to a scene request, by number (the Stay kit's table). A number never
# changes its meaning; a new answer takes the next number.
ANSWER_CODES = ("NONE", "STAY_HELD", "STAY_HELD_CHANGE_CANCELLED", "STAY_CHANGE_CANCELLED", "STAY_WITHDRAWN",
                "STAY_IN_TRANSITION", "STAY_TOO_LATE", "STAY_SPENT", "STAY_ALREADY_HELD", "STAY_NOT_HELD",
                "STAY_COMMITTED", "UNSUPPORTED", "SCENE_QUEUED", "SCENE_CHANGE_CANCELLED", "SCENE_ALREADY_PLAYING",
                "SCENE_UNKNOWN", "SCENE_NO_JOIN", "SCENE_TOO_LATE", "SCENE_IN_TRANSITION")
SILENT_FRAMES = 2 * 60 * 48_000             # One coded MiB of silence would span all of it


def bridges(root, names, provenance=True):
    folder = root / f"bridges-{len(list(root.glob('bridges-*')))}"
    folder.mkdir()
    bridge = (root / "scenes" / "A-to-B.wav").read_bytes()
    for name in names:
        (folder / f"{name}.wav").write_bytes(bridge)
    if provenance:
        (folder / "A-to-B.provenance.json").write_text(json.dumps(RECORD), encoding="utf-8")
    return folder


def build_songs(kit, work):
    bridge_standins.make(work / "scenes", bpm=BPM, bars=(4, 4, 2), bridge_bars=1, bits=16)
    song = work / "song"
    song.mkdir()
    for name in "ABC":
        (song / f"{name}.wav").write_bytes((work / "scenes" / f"{name}.wav").read_bytes())
    taper = stay_taper(32, STAY, EXPERIMENTAL_LOCAL)
    common = dict(profile=EXPERIMENTAL_LOCAL, prepare_stay=taper, in_play_order=True)
    for name, version, folder in (("play-v2.sasplay", 2, bridges(work, ["A-to-B"], provenance=False)),
                                  ("play-v3.sasplay", 3, bridges(work, ["A-to-B"])),
                                  ("play-v3-generated-edges.sasplay", 3,
                                   bridges(work, ["A-to-B", "Silence-to-A", "C-to-Silence"]))):
        body, report = package(song, BPM, bridge_directory=folder, format_version=version, **common)
        if body is None:
            raise Refusal(f"{name}: {report['issues']}")
        (kit / name).write_bytes(body)
    with mock.patch.object(large_archive, "CHUNK_BYTES", SMALL_CHUNK):
        large_archive.package_large(song, BPM, kit / "play-large.sasplay", bridge_directory=bridges(work, ["A-to-B"]),
                                    prepare_stay=stay_taper(32, STAY, large_archive.TAPER_LIMIT))
    silent = work / "silent"                # A, B, C and a silent 2-minute D, at the real 1 MiB chunk cap
    shutil.copytree(song, silent)
    with wave.open(str(silent / "D.wav"), "wb") as out:
        out.setnchannels(2)
        out.setsampwidth(2)
        out.setframerate(48_000)
        out.writeframes(bytes(4 * SILENT_FRAMES))
    large_archive.package_large(silent, BPM, kit / "play-large-silent-scene.sasplay", order=("a", "b", "c", "d"),
                                prepare_stay=stay_taper(32, STAY, large_archive.TAPER_LIMIT))
    # kit 3: one scene, one scene whose seam jumps, and two scenes
    taper = stay_taper(32, STAY, large_archive.TAPER_LIMIT)
    for name, scenes in (("play-large-one-scene.sasplay", "A"), ("play-large-two-scenes.sasplay", "AB")):
        folder = work / name.split(".")[0]
        folder.mkdir()
        for scene in scenes:
            (folder / f"{scene}.wav").write_bytes((song / f"{scene}.wav").read_bytes())
        with mock.patch.object(large_archive, "CHUNK_BYTES", SMALL_CHUNK):
            large_archive.package_large(folder, BPM, kit / name, prepare_stay=taper)
    ramp = work / "ramp"
    ramp.mkdir()
    with wave.open(str(ramp / "A.wav"), "wb") as out:
        out.setnchannels(2)
        out.setsampwidth(2)
        out.setframerate(48_000)
        level = lambda frame: -8_000 + 16_000 * frame // (RAMP_FRAMES - 1)
        out.writeframes(b"".join(level(frame).to_bytes(2, "little", signed=True) * 2 for frame in range(RAMP_FRAMES)))
    with mock.patch.object(large_archive, "CHUNK_BYTES", SMALL_CHUNK):
        large_archive.package_large(ramp, BPM, kit / "play-large-one-scene-fade-seam.sasplay", prepare_stay=taper)
    for name, base, change, _ in REFUSALS:
        rewrite(kit / BASES[base], kit / name, change)


def large(path):
    try:
        with ZipFile(path) as archive:
            return "large-archive-v1" in json.loads(archive.read("manifest.json"))["requiredFeatures"]
    except Exception:                    # noqa: BLE001: the damaged manifests and names; the bytes still say
        return b"large-archive-v1" in Path(path).read_bytes()


def observe(path):
    """What the Python references do with one file: the route and first-audio byte, or the refusal."""
    try:
        whole = listing(path, ROUTE_STEPS)
        stopped = listing(path, STOP_STEPS, stop=True)
        if large(path):
            chunked = chunked_reader.measure(path, ROUTE_STEPS)
            if [row["pcmSha256"] for row in chunked["route"]] != [row["pcmSha256"] for row in whole["route"]]:
                raise AssertionError(f"{path.name}: chunked_reader.py and endless_route.py disagree")
            if chunked_reader.measure(path, STOP_STEPS, stop=True)["chain"] != stopped["chain"]:
                raise AssertionError(f"{path.name}: the stopped routes disagree")
            first, reader = chunked["firstAudioAtByte"], "chunked_reader.py"
        else:
            first = Reader(FileSource(path)).read([])["progressive"]["firstAudioAtByte"]
            reader = "progressive_reader.py"
    except (FormatRefusal, TrimRefusal, FlacError) as error:
        codes = {error.code}
        for read in ((lambda: chunked_reader.measure(path, ROUTE_STEPS)) if large(path)
                     else (lambda: Reader(FileSource(path)).read([])),):
            try:
                read()
                codes.add("played")
            except (Refusal, FlacError) as other:
                codes.add(getattr(other, "code", None) or f"uncoded: {other}")
        if len(codes) != 1:
            raise AssertionError(f"{path.name}: the references disagree: {sorted(codes)}")
        return {"expect": error.code, "message": str(error)}
    route = lambda report: {"steps": report["steps"], "order": report["order"], "stopped": report["stopped"],
                            "rows": [{key: row[key] for key in ("step", "scene", "joinFrom", "pcmSha256", "chain")}
                                      for row in report["route"]], "chain": report["chain"]}
    return {"expect": "play", "formatVersion": whole["formatVersion"], "route": route(whole),
            "stoppedRoute": route(stopped), "firstAudioAtByte": first, "firstAudioReader": reader}


def verdict_within(path, limits):
    """What every Python reference says of one song under a player's limits: ("play", None) or (code, message)."""
    readers = (lambda: inspect(path),
               (lambda: chunked_reader.measure(path, 1)) if large(path) else (lambda: Reader(FileSource(path)).read([])))
    said = []
    for read in readers:
        with within(limits):
            try:
                read()
                said.append(("play", None))
            except FormatRefusal as error:
                said.append((error.code, str(error)))
    if len(set(said)) != 1:
        raise AssertionError(f"{path.name}: the references disagree under {limits}: {said}")
    return said[0]


def limit_rows(kit, songs=LIMIT_SONGS):
    """Kit 3: each limit at exactly what the song has (it plays) and one below (it is refused)."""
    rows = []
    for name in songs:
        path = Path(kit) / name
        with ZipFile(path) as archive:
            manifest = json.loads(archive.read("manifest.json"))
            sizes = {info.filename: info.file_size for info in archive.infolist()}
        has = {"storedBytes": path.stat().st_size,
               "memberBytes": max(sizes[pin["path"]] for pin in manifest["assets"].values()),
               "decodedFrames": sum(pin["frames"] for pin in manifest["assets"].values()),
               "scenes": len(manifest["song"]["scenes"])}
        for limit, value in has.items():
            at = verdict_within(path, Limits(**{LIMIT_NAMES[limit]: value}))
            below = verdict_within(path, Limits(**{LIMIT_NAMES[limit]: value - 1}))
            rows.append({"file": name, "limit": limit, "songHas": value, "atLimit": at[0],
                         "oneBelow": {"limit": value - 1, "expect": below[0], "message": below[1]}})
    return rows


def make(kit):
    kit = Path(kit)
    if kit.exists():
        raise Refusal(f"{kit}: choose a new folder")
    kit.mkdir()
    work = kit / ".work"
    work.mkdir()
    try:
        build_songs(kit, work)
    finally:
        shutil.rmtree(work)
    songs = []
    for name in (*PLAYS, *(row[0] for row in REFUSALS)):
        data = (kit / name).read_bytes()
        songs.append({"file": name, "bytes": len(data), "sha256": sha256(data).hexdigest(), **observe(kit / name)})
    wanted = {row[0]: row[3] for row in REFUSALS}
    for row in songs:
        if row["file"] in wanted and row["expect"] != wanted[row["file"]]:
            raise AssertionError(f"{row['file']}: expected {wanted[row['file']]}, the references say {row['expect']}")
    limits = limit_rows(kit)
    for row in limits:
        if (row["atLimit"], row["oneBelow"]["expect"]) != ("play", LIMIT_CODE) or not row["oneBelow"]["message"].startswith(
                f"{LIMIT_CODE}: {row['limit']}: "):
            raise AssertionError(f"{row['file']}, {row['limit']}: {row['atLimit']} at the limit, {row['oneBelow']}")
    expected = {"kit": KIT_VERSION, "routeSteps": ROUTE_STEPS, "stopSteps": STOP_STEPS, "songs": songs,
                "limits": limits, "answerCodes": {str(number): code for number, code in enumerate(ANSWER_CODES)}}
    (kit / "expected.json").write_text(json.dumps(expected, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    return expected


def check(kit):
    """The Python references against a kit: [] when every file behaves as expected.json says."""
    kit = Path(kit)
    expected = json.loads((kit / "expected.json").read_text(encoding="utf-8"))
    problems, changed_songs = [], set()
    for row in expected["songs"]:
        path = kit / row["file"]
        data = path.read_bytes()
        if sha256(data).hexdigest() != row["sha256"]:
            problems.append(f"{row['file']}: not the kit's bytes")
            changed_songs.add(row["file"])
            continue
        try:
            seen = {"file": row["file"], "bytes": len(data), "sha256": row["sha256"], **observe(path)}
        except AssertionError as error:
            problems.append(str(error))
            continue
        if seen != row:
            changed = sorted(key for key in set(seen) | set(row) if seen.get(key) != row.get(key))
            problems.append(f"{row['file']}: {', '.join(changed)} differ (expected {row['expect']}, "
                            f"got {seen['expect']})")
    if "limits" in expected:                 # kit 3
        try:
            # a song already reported as changed may not even open, so its limits are not asked
            wanted = [row for row in expected["limits"] if row["file"] not in changed_songs]
            for row, seen in zip(wanted, limit_rows(kit, [name for name in LIMIT_SONGS if name not in changed_songs])):
                if row != seen:
                    problems.append(f"{row['file']}: under the limit {row['limit']} the references say {seen}")
        except AssertionError as error:
            problems.append(str(error))
    return problems


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    help_make = "write the 52 songs and expected.json into a new folder (3 to 15 minutes)"
    help_check = "read every song with the Python reference readers and compare with the kit's expected.json"
    commands.add_parser("make", help=help_make, description=help_make).add_argument(
        "kit", type=Path, metavar="NEW_DIR", help="a folder that does not exist yet")
    commands.add_parser("check", help=help_check, description=help_check).add_argument(
        "kit", type=Path, metavar="KIT_DIR", help="a folder that make has written")
    args = parser.parse_args(argv)
    if args.command == "check" and not (args.kit / "expected.json").is_file():
        parser.error(f"{args.kit} holds no expected.json: first run make with a new folder, then check that folder")
    try:
        if args.command == "make":
            expected = make(args.kit)
            print(json.dumps({"kit": str(args.kit), "songs": len(expected["songs"]),
                              "play": sum(row["expect"] == "play" for row in expected["songs"]),
                              "refusals": sorted({row["expect"] for row in expected["songs"]} - {"play"})}, indent=2))
            return 0
        problems = check(args.kit)
    except (OSError, Refusal) as error:
        print(json.dumps({"issues": [str(error)]}, indent=2))
        return 2
    print(json.dumps({"conforms": not problems, "problems": problems}, indent=2))
    return 0 if not problems else 1


if __name__ == "__main__":
    from lf_output import lf_stdout
    lf_stdout()
    sys.exit(main())
