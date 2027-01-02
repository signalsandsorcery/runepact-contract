"""Large songs: .sasplay version 3 behind `large-archive-v1`.

Usage: python3 -EB large_archive.py FOLDER OUTPUT.sasplay --bpm N [--bridges DIR] [--order a,b,...]
                                     [--stay-taper FRAMES] [--song-gain-db G]
(A tool of its own, so package_folder.py and every song it writes stay exactly as they are.)

FOLDER holds A.wav, B.wav, ... up to O.wav: 1 to 15 scenes, contiguous from A (kit 3; 3 to 15 before). Every directed join between two
scenes, every entrance and every exit is the default 480-frame fade, unless --bridges gives an approved bridge for it
(A-to-B.wav, Silence-to-A.wav, A-to-Silence.wav, with their .provenance.json).

What the feature changes, and only for a song that lists it:
- 430 caps: no archive cap below 4 GiB (ZIP64 is still refused); 3 to 256 audio members, plus manifest.json and,
  when there is provenance, provenance.json; a central directory up to 32 KiB; a manifest up to 2 MiB; scenes up to
  5,760,000 frames (2 minutes); up to 32 occurrences in the arrangement. Prompts are counted in stored bytes: the
  prompt as the manifest's JSON writer stores it (\\u escapes, no quotes), at most 4,096; the model at most 64.
- 431 chunk hashes: every audio pin gains "chunks": [[sha256, firstSample, bytes], ...], runs of whole FLAC frames
  of at most 1,048,576 bytes each (the first chunk also holds fLaC and STREAMINFO). The member sha256 stays.
- 432 provenance in its own member: provenance.json, {"version": 1, "assets": {asset: record}}, stored last, at most
  2 MiB; the manifest says {"provenance": {"path", "sha256", "bytes"}} and the pins carry no provenance.
Everything else is today's v3: FLAC members, the trims, the Stay, the treatments, the route.

Memory: members are encoded one at a time and spooled to a staging folder beside OUTPUT, then streamed
into the archive; only each scene's edges (the frames its joins mix) stay in memory. The archive's bytes are the
same as writing each member whole.
"""

import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import sys
from types import SimpleNamespace
from zipfile import LargeZipFile, ZipFile, ZipInfo

from flac_codec import encode, frame_starts
from package_folder import (DEFAULT_JOIN_FRAMES, EDGE_FRAMES, FLAC_FEATURE, GENERATED_EDGES, OCCURRENCES, SONG,
                            bridge_member, bridge_name, carried, endpoint, json_bytes, join_name, mix_tail_head,
                            provenance_issue, song_gain)
from stream_reference import V2_FEATURES
from wav_folder import (MAX_WAV_FRAMES, PPQ, RATE, STAY, STRIDE, TAIL, Refusal, pcm16, rounded_ticks,
                        stay_seam_issue, wav_info)

LARGE = "large-archive-v1"
LETTERS = "abcdefghijklmno"
MIN_SCENES, MAX_SCENES = 1, 15     # kit 3: one scene (4 members) and two (9) are songs too; 3 to 15 before
# A song of N scenes with every join, entrance and exit has (N + 1) squared members, the manifest included.
MIN_LARGE_MEMBERS = (MIN_SCENES + 1) ** 2
MAX_AUDIO_MEMBERS = 256
MAX_LARGE_DIRECTORY = 32 * 1024
MAX_LARGE_MANIFEST = 2 * 1024 * 1024
MAX_PROVENANCE_BYTES = 2 * 1024 * 1024
LARGE_SCENE_FRAMES = 5_760_000
LARGE_JOIN_FRAMES = 960_000
MAX_LARGE_OCCURRENCES = 32
CHUNK_BYTES = 1_048_576
CHUNK_FRAMES = 128               # FLAC frames in a chunk at most, so 524,288 samples (silence codes tiny)
ARCHIVE_LIMIT = 2 ** 32 - 1       # no ZIP64
FLAC_BLOCK = 4096
PROVENANCE_PATH = "provenance.json"
STORED_LIMITS = {"prompt": 4096, "model": 64}
TAPER_LIMIT = SimpleNamespace(scene_frames=LARGE_SCENE_FRAMES)    # stay_taper's frame bound for a large scene


def stored_bytes(text):
    """The bytes a JSON string takes in the manifest's writer (ensure_ascii: \\u escapes), without its quotes."""
    return len(json.dumps(text)) - 2


def large_provenance_issue(record):
    """Today's provenance rules, with the prompt and model counted in stored bytes."""
    issue = provenance_issue(record)
    if issue:
        return issue
    for field, limit in STORED_LIMITS.items():
        if stored_bytes(record[field]) > limit:
            return (f"provenance {field} takes {stored_bytes(record[field])} stored bytes, more than {limit} "
                    "(a character outside ASCII is stored as a 6- or 12-byte \\u escape)")
    return None


def chunk_table(data):
    """[[sha256, firstSample, bytes], ...] for one FLAC member: whole frames, at most CHUNK_BYTES coded bytes
    and at most CHUNK_FRAMES frames (CHUNK_FRAMES x 4,096 samples) a chunk, whichever comes first ."""
    starts = frame_starts(data)
    cuts = [(0, 0)]
    for (at, sample), (after, _) in zip(starts, [*starts[1:], (len(data), None)]):
        if at > cuts[-1][0] and (after - cuts[-1][0] > CHUNK_BYTES
                                 or sample - cuts[-1][1] >= CHUNK_FRAMES * FLAC_BLOCK):
            cuts.append((at, sample))
    ends = [at for at, _ in cuts[1:]] + [len(data)]
    table = []
    for (at, sample), end in zip(cuts, ends):
        if end - at > CHUNK_BYTES:
            raise Refusal(f"a FLAC frame run of {end - at} bytes does not fit a {CHUNK_BYTES}-byte chunk")
        table.append([sha256(data[at:end]).hexdigest(), sample, end - at])
    return table


def chunk_issue(pin, size):
    """Why a pin's chunk table is malformed (CHUNK_TABLE_INVALID), or None. `size` is the member's stored bytes."""
    table = pin.get("chunks")
    if type(table) is not list or not table:
        return "every audio member of a large song lists its chunks"
    previous, total = -1, 0
    for entry in table:
        if (type(entry) is not list or len(entry) != 3 or type(entry[0]) is not str or len(entry[0]) != 64
                or not set(entry[0]) <= set("0123456789abcdef")
                or any(type(value) is not int or isinstance(value, bool) for value in entry[1:])):
            return "a chunk is [sha256, firstSample, bytes]: 64 lowercase hex characters and two whole numbers"
        digest, first, count = entry
        if not 1 <= count <= CHUNK_BYTES:
            return f"a chunk holds 1 to {CHUNK_BYTES} bytes, not {count}"
        if (first == 0) != (previous == -1) or first <= previous or first % FLAC_BLOCK or first >= pin["frames"]:
            return (f"chunk firstSample values start at 0, rise, are multiples of {FLAC_BLOCK} and stay below the "
                    f"member's {pin['frames']} frames; found {first} after {previous}")
        if previous >= 0 and first - previous > CHUNK_FRAMES * FLAC_BLOCK:
            return chunk_span_issue(previous, first - previous)
        previous, total = first, total + count
    if pin["frames"] - previous > CHUNK_FRAMES * FLAC_BLOCK:
        return chunk_span_issue(previous, pin["frames"] - previous)
    if total != size:
        return f"the chunks hold {total} bytes, but the member is {size}"
    return None


def chunk_span_issue(first, samples):
    return (f"the chunk from sample {first} spans {samples} samples; a chunk holds at most {CHUNK_FRAMES} FLAC frames "
            f"({CHUNK_FRAMES * FLAC_BLOCK} samples) as well as at most {CHUNK_BYTES} bytes")


def scene_letters(folder):
    present = [letter for letter in LETTERS if (folder / f"{letter.upper()}.wav").is_file()]
    if not MIN_SCENES <= len(present) or present != list(LETTERS[:len(present)]):
        raise Refusal(f"a large song's folder holds A.wav, then optionally B.wav up to O.wav with no gaps; found "
                      f"{', '.join(letter.upper() for letter in present) or 'none'}")
    extra = sorted(path.name for path in folder.glob("*.wav") if path.stem.lower() not in present
                   or len(path.stem) != 1)
    if extra:
        raise Refusal(f"{extra[0]}: a large song's folder holds only the scenes A.wav to O.wav")
    return present


def directed_pairs(scenes):
    """Every directed join of a song: scene to scene, each entrance and each exit (never Silence to Silence)."""
    sides = ("silence", *scenes)
    return [(a, b) for a in sides for b in sides if a != b]


def read_bridges(directory, scenes):
    """Approved bridges for these scenes, by pair, and their provenance records."""
    if directory is None:
        return {}, {}
    names = {f"{bridge_name(pair)}.wav": pair for pair in directed_pairs(scenes)}
    bridges, records = {}, {}
    for path in sorted(directory.iterdir()):
        if path.name.startswith(".") or path.name.endswith(".provenance.json"):
            continue
        if path.name not in names:
            raise Refusal(f"{path.name}: not a bridge of this song; bridges are named like A-to-B.wav, "
                          "Silence-to-A.wav or A-to-Silence.wav")
        bridges[names[path.name]] = wav_info(path)
    for path in sorted(directory.glob("*.provenance.json")):
        pair = names.get(path.name[:-len(".provenance.json")] + ".wav")
        if pair not in bridges:
            raise Refusal(f"{path.name}: provenance for a bridge that is not in the folder")
        record = json.loads(path.read_text(encoding="utf-8"))
        issue = large_provenance_issue(record)
        if issue:
            raise Refusal(f"{path.name}: {issue}")
        records[join_name(pair)] = record
    return bridges, records


def file_sha256(path):
    digest = sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def play_order(manifest):
    """Members in the order a listener first needs them: the route's entrance, scenes and joins, then the rest by
    name; provenance.json last."""
    assets = manifest["assets"]
    key = lambda end: end.get("sceneId")
    joins = {(key(row["from"]), key(row["to"])): row["overlapAsset"] for row in manifest["edits"]["treatments"]}
    route = [None, *(row["scene"] for row in manifest["song"]["arrangement"]), None]
    heard = []
    for before, scene in zip(route, route[1:]):
        heard.append(joins[before, scene])
        if scene is not None:
            heard.append(manifest["song"]["scenes"][scene]["asset"])
    ordered = []
    for asset in heard:
        if assets[asset]["path"] not in ordered:
            ordered.append(assets[asset]["path"])
    return ordered + sorted(pin["path"] for pin in assets.values() if pin["path"] not in ordered)


def package_large(folder, bpm, output, *, bridge_directory=None, order=None, stay_scene="a", region=STAY,
                  prepare_stay=None, join_frames=DEFAULT_JOIN_FRAMES, song_gain_db=None):
    """Write one large-archive-v1 song to `output` (a new file). Returns the report; refusals raise Refusal."""
    folder, output = Path(folder), Path(output)
    if os.path.lexists(output):
        raise Refusal(f"{output.name}: choose a new output file")
    if not 1 <= bpm <= 999:
        raise Refusal("BPM must be an integer from 1 to 999")
    if song_gain_db is not None and not (type(song_gain_db) in (int, float) and -24 <= song_gain_db < 0):
        raise Refusal("--song-gain-db lowers the whole song: give a number of dB from -24 to just under 0")
    scenes = scene_letters(folder)
    order = tuple(order or scenes)
    if (not len(scenes) <= len(order) <= MAX_LARGE_OCCURRENCES or set(order) != set(scenes)
            or any(first == second for first, second in zip(order, order[1:]))):
        raise Refusal(f"the order plays every scene at least once, never one twice in a row, and at most "
                      f"{MAX_LARGE_OCCURRENCES} scenes in all; got {','.join(order)}")
    if stay_scene not in scenes or not 0 <= region[0] < region[1]:
        raise Refusal("Stay must name a scene and a positive half-open frame interval")
    clips = {scene: wav_info(folder / f"{scene.upper()}.wav") for scene in scenes}
    report = {"formatVersion": 3, "feature": LARGE, "bpm": bpm, "scenes": {}, "issues": []}
    for scene, clip in clips.items():
        ticks = rounded_ticks(clip.frames, bpm)
        if not 1 <= clip.frames <= LARGE_SCENE_FRAMES or ticks is None:
            raise Refusal(f"{clip.path.name}: {clip.frames} frames; a large song's scene is 1 to "
                          f"{LARGE_SCENE_FRAMES} frames and a whole number of ticks at {bpm} BPM")
        report["scenes"][scene] = {"file": clip.path.name, "frames": clip.frames, "lengthTicks": ticks}
    bridges, records = read_bridges(bridge_directory, scenes)
    pairs = directed_pairs(scenes)
    if len(scenes) + len(pairs) > MAX_AUDIO_MEMBERS:
        raise Refusal(f"{len(scenes) + len(pairs)} audio members; a large song holds at most {MAX_AUDIO_MEMBERS}")
    lengths = {scene: clip.frames for scene, clip in clips.items()}
    joins = {pair: bridges[pair].frames + carried(pair) if pair in bridges else join_frames for pair in pairs}
    for pair, length in joins.items():
        if pair in bridges:
            if bridges[pair].frames < 2 * EDGE_FRAMES or length > LARGE_JOIN_FRAMES:
                raise Refusal(f"{bridge_name(pair)}.wav: {bridges[pair].frames} frames; a bridge is "
                              f"{2 * EDGE_FRAMES} to {LARGE_JOIN_FRAMES - carried(pair)} frames")
        elif length > min(lengths.get(side, LARGE_JOIN_FRAMES) for side in pair):
            raise Refusal(f"{join_name(pair)}: the {length}-frame fade is longer than a scene it joins")

    def trims(pair):
        source, destination = pair
        if pair in bridges:
            return (EDGE_FRAMES if source != "silence" else 0), (EDGE_FRAMES if destination != "silence" else 0)
        return (joins[pair] if source != "silence" else 0), (joins[pair] if destination != "silence" else 0)

    stay_at = order.index(stay_scene)
    route = ("silence", *order, "silence")
    for index, (before, scene, after) in enumerate(zip(route, route[1:], route[2:])):
        head, end = trims((before, scene))[1], lengths[scene] - trims((scene, after))[0]
        if head > end:
            raise Refusal(f"{scene.upper()}.wav: its joins' trims overlap on the route")
        if index == stay_at and not head <= region[0] < region[1] <= end:
            raise Refusal(f"{scene.upper()}.wav: audible frames [{head}, {end}) do not contain the Stay {region}")

    staged = output.with_name(f".{output.name}.partial")
    spool = output.with_name(f".{output.name}.members")
    spool.mkdir()                              # exclusive: a second packager on the same output stops here
    try:
        return write_large(bpm, clips, bridges, records, pairs, joins, lengths, order, scenes, stay_scene, stay_at,
                           region, prepare_stay, song_gain_db, report, trims, output, staged, spool)
    finally:
        shutil.rmtree(spool, ignore_errors=True)
        if staged.exists():
            staged.unlink()


def write_large(bpm, clips, bridges, records, pairs, joins, lengths, order, scenes, stay_scene, stay_at, region,
                prepare_stay, song_gain_db, report, trims, output, staged, spool):
    """package_large's second half: encode one member at a time into the spool, then stream the archive."""
    coded, memo, frames = {}, {}, {}

    def spooled(asset, body):                  # identical PCM codes to identical bytes: encode it once
        key = sha256(body).digest()
        if key not in memo:
            data = encode(body, len(body) // STRIDE)
            path = spool / f"{len(memo)}.flac"
            path.write_bytes(data)
            memo[key] = (path, sha256(data).hexdigest(), chunk_table(data))
        coded[asset] = memo[key]
        frames[asset] = len(body) // STRIDE

    keep = max([EDGE_FRAMES, *joins.values()]) * STRIDE        # the most any join takes from a scene's edge
    heads, tails = {}, {}
    for scene, clip in clips.items():
        body = song_gain(pcm16(clip, max_frames=LARGE_SCENE_FRAMES)[0], song_gain_db)
        if scene == stay_scene:
            if prepare_stay is not None:
                body = prepare_stay(body)
            issue = stay_seam_issue(body, stay_scene, region)
            if issue:
                raise Refusal(issue)
        spooled(f"clip-{scene}", body)
        heads[scene], tails[scene] = body[:keep], body[max(0, len(body) - keep):]
        del body
    for pair in pairs:
        source, destination = pair
        if pair in bridges:
            bridge = song_gain(pcm16(bridges[pair], max_frames=LARGE_JOIN_FRAMES)[0], song_gain_db)
            spooled(join_name(pair), bridge_member(tails.get(source), bridge, heads.get(destination)))
        else:
            spooled(join_name(pair), mix_tail_head(tails.get(source), heads.get(destination), joins[pair]))
    order_assets = [f"clip-{scene}" for scene in clips] + [join_name(pair) for pair in pairs]
    coded = {asset: coded[asset] for asset in order_assets}
    assets = {asset: {"path": f"audio/{asset}.flac", "frames": frames[asset], "sha256": digest,
                      "codec": "flac", "chunks": table} for asset, (_, digest, table) in coded.items()}

    scene_rows = {scene: {"asset": f"clip-{scene}", "displayName": f"Loop {scene.upper()}", "bpm": bpm,
                          "lengthTicks": report["scenes"][scene]["lengthTicks"]} for scene in scenes}
    transitions, treatments = [], []
    for pair in pairs:
        source, destination = pair
        cut, lead = trims(pair)
        ends = {"from": endpoint(source), "to": endpoint(destination)}
        kind = "entrance" if source == "silence" else "exit" if destination == "silence" else "crossfade"
        transitions.append({**ends, "asset": join_name(pair), "authoredKind": kind})
        treatments.append({**ends, "kind": "fade", "overlapAsset": join_name(pair),
                           "sourceAsset": f"clip-{source}" if source != "silence" else None,
                           "destinationAsset": f"clip-{destination}" if destination != "silence" else None,
                           "sourceTrim": [lengths[source] - cut, lengths[source]] if source != "silence" else [0, 0],
                           "destinationTrim": [0, lead if destination != "silence" else 0]})
    names, seen = [], {}
    for scene in order:
        seen[scene] = seen.get(scene, 0) + 1
        base = OCCURRENCES.get(scene, f"loop-{scene}")
        names.append(base if seen[scene] == 1 else f"{base}-{seen[scene]}")
    stay_asset = f"clip-{stay_scene}"
    binding = {"songId": SONG, "occurrenceId": names[stay_at], "assetId": stay_asset,
               "assetSha256": assets[stay_asset]["sha256"], "localFrames": list(region)}
    features = [*V2_FEATURES, FLAC_FEATURE]
    if any("silence" in pair for pair in bridges):
        features.append(GENERATED_EDGES)
    features.append(LARGE)
    manifest = {
        "proposalVersion": 3, "sampleRateHz": RATE, "ticksPerQuarter": PPQ, "requiredFeatures": features,
        "song": {"id": SONG, "scenes": scene_rows,
                 "arrangement": [{"instance": name, "scene": scene} for name, scene in zip(names, order)]},
        "assets": assets, "directedTransitions": transitions,
        "edits": {"version": 1, "savedGeneration": 1, "treatments": treatments,
                  "repeatRegions": [{**binding, "sceneId": stay_scene, "preparedSeams": list(region)}],
                  "artistStay": {**binding, "label": f"Stay on Loop {stay_scene.upper()}", "maxAdditionalPasses": 1},
                  "finalSilenceFrames": TAIL},
    }
    provenance = None
    if records:
        provenance = json_bytes({"version": 1, "assets": records})
        if len(provenance) > MAX_PROVENANCE_BYTES:
            raise Refusal(f"provenance.json would be {len(provenance)} bytes, more than {MAX_PROVENANCE_BYTES}")
        manifest["provenance"] = {"path": PROVENANCE_PATH, "sha256": sha256(provenance).hexdigest(),
                                  "bytes": len(provenance)}
    raw = json_bytes(manifest)
    if len(raw) > MAX_LARGE_MANIFEST:
        raise Refusal(f"the manifest would be {len(raw)} bytes, more than a large song's {MAX_LARGE_MANIFEST}")

    members = [("manifest.json", raw)]
    by_path = {pin["path"]: coded[asset][0] for asset, pin in assets.items()}
    members += [(path, by_path[path]) for path in play_order(manifest)]
    if provenance is not None:
        members.append((PROVENANCE_PATH, provenance))
    try:
        with open(staged, "xb") as handle, ZipFile(handle, "w", allowZip64=False) as archive:
            for name, payload in members:
                entry = ZipInfo(name)
                entry.create_system = 3
                entry.external_attr = 0o100644 << 16
                if isinstance(payload, Path):  # a spooled member, streamed: writestr's own bytes, never held whole
                    entry.file_size = payload.stat().st_size
                    with open(payload, "rb") as source, archive.open(entry, "w") as target:
                        shutil.copyfileobj(source, target, 1 << 20)
                else:
                    archive.writestr(entry, payload)
        size = staged.stat().st_size
        if size > ARCHIVE_LIMIT:
            raise Refusal(f"the archive is {size} bytes; without ZIP64 it must stay under 4 GiB")
        os.link(staged, output)
    except LargeZipFile:
        raise Refusal("the archive needs ZIP64, which .sasplay refuses; it must stay under 4 GiB") from None
    directory = 22 + sum(46 + len(name) for name, _ in members)
    if directory > MAX_LARGE_DIRECTORY:           # cannot happen at 256 members and 64-byte paths; kept as a check
        raise Refusal(f"the central directory is {directory} bytes, more than {MAX_LARGE_DIRECTORY}")
    report.update({"archiveBytes": size, "archiveSha256": file_sha256(output),
                   "audioMembers": len(assets), "manifestBytes": len(raw),
                   "provenanceBytes": len(provenance) if provenance is not None else 0,
                   "chunks": sum(len(pin["chunks"]) for pin in assets.values()),
                   "requiredFeatures": features, "arrangement": list(order)})
    return report


def main(argv=None):
    from package_folder import stay_taper
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("folder", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--bpm", type=int, required=True)
    parser.add_argument("--bridges", type=Path)
    parser.add_argument("--order")
    parser.add_argument("--stay-taper", type=int, metavar="FRAMES")
    parser.add_argument("--song-gain-db", type=float)
    args = parser.parse_args(argv)
    try:
        prepare = stay_taper(args.stay_taper, STAY, TAPER_LIMIT) if args.stay_taper is not None else None
        report = package_large(args.folder, args.bpm, args.output, bridge_directory=args.bridges,
                               order=args.order.split(",") if args.order else None, prepare_stay=prepare,
                               song_gain_db=args.song_gain_db)
    except (OSError, ValueError, Refusal) as error:
        print(json.dumps({"issues": [str(error)]}, indent=2))
        return 2
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    from lf_output import lf_stdout
    lf_stdout()
    raise SystemExit(main())
