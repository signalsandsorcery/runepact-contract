"""Package three generated WAV loops into the current Minstrel profile."""

import argparse
from dataclasses import dataclass
from fractions import Fraction
from hashlib import sha256
from io import BytesIO
from itertools import permutations
import json
import math
from pathlib import Path
from struct import pack, pack_into, unpack_from
from zipfile import ZipFile, ZipInfo

from bar_markers import marker, nearest_frame
from wav_folder import (
    MAX_ARCHIVE_BYTES, MAX_ROUTE_FRAMES, MAX_WAV_FRAMES, PPQ, RATE, SCENES, STAY,
    STRIDE, TAIL, Refusal, folder_inputs, inspect_inputs, pcm16, pcm_wav, stay_seam_issue, wav_info,
)

SONG = "generated-daw-loops"
OCCURRENCES = {"a": "first-loop", "b": "second-loop", "c": "third-loop"}
PAIRS = tuple(permutations(("silence", *SCENES), 2))
DEFAULT_JOIN_FRAMES = 480
MAX_OCCURRENCES = 8   # scenes in one arrangement, counting repeats (A, B, A, C)
MAX_MANIFEST_BYTES = 64 * 1024


@dataclass(frozen=True)
class Profile:
    scene_frames: int
    archive_bytes: int
    route_frames: int


SHORT = Profile(MAX_WAV_FRAMES, MAX_ARCHIVE_BYTES, MAX_ROUTE_FRAMES)
EXPERIMENTAL_LOCAL = Profile(1_536_000, 16 * 1024 * 1024, 5_000_000)


def profile_usage(profile, scene_frames, archive_bytes, route_frames, join_frames):
    limits = {"sceneFrames": profile.scene_frames, "archiveBytes": profile.archive_bytes,
              "routeFrames": profile.route_frames, "joinFrames": MAX_WAV_FRAMES}
    measured = dict(zip(limits, (scene_frames, archive_bytes, route_frames, join_frames)))
    remaining = {metric: cap - measured[metric] for metric, cap in limits.items()}
    advice = {
        "sceneFrames": "Choose a shorter authored bar window or re-export a shorter scene bounce.",
        "archiveBytes": "Choose shorter scene bounces or prepared treatments. The archive requires stored members.",
        "routeFrames": "Choose a shorter authored Stay or shorter scenes on the selected route.",
        "joinFrames": "Choose a shorter directed treatment and review both affected scene trims.",
    }
    overages = [{"metric": metric, "overBy": -reserve, "suggestion": advice[metric]}
                for metric, reserve in remaining.items() if reserve < 0]
    return {"limits": limits, "remaining": remaining, "overages": overages, "fits": not overages}


def json_bytes(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


def endpoint(scene):
    if scene == "silence":
        return {"kind": "silence"}
    return {"kind": "scene", "songId": SONG, "sceneId": scene}


def join_name(pair):
    return f"{pair[0]}-to-{pair[1]}"


def bridge_name(pair):
    """A bridge file's stem: A-to-B, and for the generated edges Silence-to-A and A-to-Silence."""
    return "-to-".join("Silence" if side == "silence" else side.upper() for side in pair)


def carried(pair):
    """Scene frames an inserted bridge's member carries: EDGE_FRAMES from each scene side; a Silence side
     carries none."""
    return EDGE_FRAMES * sum(side != "silence" for side in pair)


def mix_tail_head(source, destination, length):
    result = bytearray(length * STRIDE)
    end = length - 1
    for index in range(length):
        outgoing = unpack_from("<hh", source, len(source) - length * STRIDE + index * STRIDE) if source else (0, 0)
        incoming = unpack_from("<hh", destination, index * STRIDE) if destination else (0, 0)
        for channel, (tail, head) in enumerate(zip(outgoing, incoming)):
            numerator = tail * (end - index) + head * index
            rounded = (abs(numerator) + end // 2) // end
            sample = -rounded if numerator < 0 else rounded
            pack_into("<h", result, index * STRIDE + channel * 2, sample)
    return bytes(result)


EDGE_FRAMES = 96   # 2 ms at 48 kHz: the sine fade on each side of an inserted bridge's edges


def edge_gains():
    """Quarter-sine fade-in gains over EDGE_FRAMES; a fade-out uses them in reverse."""
    return [math.sin(0.5 * math.pi * (index + 0.5) / EDGE_FRAMES) for index in range(EDGE_FRAMES)]


def faded(pcm, gains):
    """Stereo PCM16 bytes, frame by frame scaled by `gains` (one per frame). The gains are at most 1, so nothing
    saturates; float rounding is IEEE and the same on every platform."""
    out = bytearray(len(pcm))
    for index, gain in enumerate(gains):
        left, right = unpack_from("<hh", pcm, index * STRIDE)
        pack_into("<hh", out, index * STRIDE, int(round(left * gain)), int(round(right * gain)))
    return bytes(out)


def bridge_member(source, bridge, destination):
    """An inserted bridge's member: the source scene's last EDGE_FRAMES faded out, the bridge
    faded in and out over EDGE_FRAMES at each end, then the destination's first EDGE_FRAMES faded in. The scene
    sides are carried here because the scene members loop and cannot be faded; the trims skip those frames in the
    scenes, so each edge has a 2 ms sine fade on both sides with no format change. A Silence side (None, the
    generated entrances and exits) carries nothing: the bridge's own fade is the whole edge."""
    rise = edge_gains()
    fall = rise[::-1]
    edge = EDGE_FRAMES * STRIDE
    middle = bridge[edge:len(bridge) - edge]
    head = faded(source[len(source) - edge:], fall) if source is not None else b""
    tail = faded(destination[:edge], rise) if destination is not None else b""
    return head + faded(bridge[:edge], rise) + middle + faded(bridge[len(bridge) - edge:], fall) + tail


def instances(order):
    """Arrangement instance ids: a scene's first occurrence keeps its fixed id, a reprise adds -2, -3 and so on."""
    seen = {}
    out = []
    for scene in order:
        seen[scene] = seen.get(scene, 0) + 1
        out.append(OCCURRENCES[scene] if seen[scene] == 1 else f"{OCCURRENCES[scene]}-{seen[scene]}")
    return out


def stay_position(order, stay_scene, stay_occurrence):
    """Index in `order` of the Stay's occurrence (1-based among that scene's occurrences)."""
    positions = [index for index, scene in enumerate(order) if scene == stay_scene]
    if not 1 <= stay_occurrence <= len(positions):
        raise Refusal(f"Stay occurrence {stay_occurrence} of scene {stay_scene.upper()}: the arrangement plays it "
                      f"{len(positions)} time(s)")
    return positions[stay_occurrence - 1]


def trims(pair, length, inserted):
    """(frames trimmed from the source's end, frames trimmed from the destination's start) for one directed join.
    An inserted bridge plays whole between the scenes; its member carries each scene's EDGE_FRAMES faded
    edge frames, so the scenes are trimmed by exactly those frames."""
    if pair in inserted:           # a Silence side's trim is [0, 0] in the manifest whatever this says
        return EDGE_FRAMES, EDGE_FRAMES
    source, destination = pair
    return (length if source != "silence" else 0), (length if destination != "silence" else 0)


def check_budgets(report, lengths, joins, stay_scene, region, order, profile, inserted=frozenset(), stay_at=None,
                  encoded=False):
    """`encoded` (version 3, -A): the archive limit is checked on the FLAC members after encoding, not here."""
    issues = report["issues"]
    minimum_member_bytes = report["scenePcm16Bytes"] + 44 * len(SCENES) + sum(
        44 + frames * STRIDE for frames in joins.values()
    )
    report["wavMembersBytes"] = minimum_member_bytes
    if minimum_member_bytes > profile.archive_bytes and not encoded:
        issues.append(f"WAV members alone exceed the {profile.archive_bytes}-byte ZIP limit")

    for (source, destination), length in joins.items():
        if (source, destination) in inserted:
            if length > MAX_WAV_FRAMES:
                extra = carried((source, destination))
                issues.append(f"{join_name((source, destination))}.wav: {length - extra} frames, plus "
                              f"{extra} faded scene frames at its edges, is {length}, more than the "
                              f"{MAX_WAV_FRAMES}-frame limit for one transition")
        elif length > min(lengths.get(source, MAX_WAV_FRAMES), lengths.get(destination, MAX_WAV_FRAMES)):
            issues.append(f"{join_name((source, destination))}: transition exceeds its asset or scene bounds")
    route = ("silence", *order, "silence")
    stay_at = order.index(stay_scene) if stay_at is None else stay_at
    hands_off = TAIL
    for index, (previous, scene, after) in enumerate(zip(route, route[1:], route[2:])):
        head = trims((previous, scene), joins[previous, scene], inserted)[1]
        end = lengths[scene] - trims((scene, after), joins[scene, after], inserted)[0]
        hands_off += end - head + joins[previous, scene]
        if head > end:
            issues.append(f"{report['scenes'][scene]['file']}: trims overlap on the authored route")
        if index == stay_at and not head <= region[0] < region[1] <= end:
            issues.append(f"{report['scenes'][scene]['file']}: audible frames [{head}, {end}) do not contain the "
                          f"required Stay {region}")
    hands_off += joins[order[-1], "silence"]
    stay = hands_off + region[1] - region[0]
    report["routeFrames"] = {"handsOff": hands_off, "stay": stay}
    if max(hands_off, stay) > profile.route_frames:
        issues.append(f"prepared route exceeds the {profile.route_frames}-frame bound")


def asset_roster(lengths, joins):
    frames = {f"clip-{scene}": length for scene, length in lengths.items()}
    frames.update({join_name(pair): length for pair, length in joins.items()})
    return {asset: {"path": f"audio/{asset}.wav", "frames": length, "sha256": "0" * 64}
            for asset, length in frames.items()}


def make_manifest(report, lengths, joins, assets, stay_scene, region, order, inserted=frozenset(), stay_at=None):
    scenes = {
        name: {"asset": f"clip-{name}", "displayName": f"Loop {name.upper()}",
               "bpm": report["bpm"], "lengthTicks": report["scenes"][name]["lengthTicks"]}
        for name in SCENES
    }
    transitions, treatments = [], []
    for pair, length in joins.items():
        source, destination = pair
        asset = join_name(pair)
        endpoints = {"from": endpoint(source), "to": endpoint(destination)}
        kind = "entrance" if source == "silence" else "exit" if destination == "silence" else "crossfade"
        cut, lead = trims(pair, length, inserted)
        transitions.append({**endpoints, "asset": asset, "authoredKind": kind})
        treatments.append({
            **endpoints, "kind": "fade", "overlapAsset": asset,
            "sourceAsset": scenes[source]["asset"] if source in scenes else None,
            "destinationAsset": scenes[destination]["asset"] if destination in scenes else None,
            "sourceTrim": [lengths[source] - cut, lengths[source]] if source in lengths else [0, 0],
            "destinationTrim": [0, lead if destination in lengths else 0],
        })

    stay_asset = scenes[stay_scene]["asset"]
    names = instances(order)
    binding = {
        "songId": SONG, "occurrenceId": names[order.index(stay_scene) if stay_at is None else stay_at],
        "assetId": stay_asset,
        "assetSha256": assets[stay_asset]["sha256"], "localFrames": region,
    }
    manifest = {
        "proposalVersion": 2, "sampleRateHz": RATE, "ticksPerQuarter": PPQ,
        "requiredFeatures": ["artist-stay-v1", "edited-transitions-v1", "one-sided-fades-v1"],
        "song": {"id": SONG, "scenes": scenes,
                 "arrangement": [{"instance": name, "scene": scene} for name, scene in zip(names, order)]},
        "assets": assets, "directedTransitions": transitions,
        "edits": {
            "version": 1, "savedGeneration": 1, "treatments": treatments,
            "repeatRegions": [{**binding, "sceneId": stay_scene, "preparedSeams": region}],
            "artistStay": {**binding, "label": f"Stay on Loop {stay_scene.upper()}", "maxAdditionalPasses": 1},
            "finalSilenceFrames": TAIL,
        },
    }
    return manifest


def build_members(report, lengths, joins, bodies, overrides, stay_scene, region, order, inserted=frozenset(),
                  stay_at=None, song_gain_db=None):
    assets = asset_roster(lengths, joins)
    members = {}

    def add_asset(name, pcm):
        wav = pcm_wav(pcm)
        assets[name]["sha256"] = sha256(wav).hexdigest()
        members[assets[name]["path"]] = wav

    for scene, (pcm, _) in bodies.items():
        add_asset(f"clip-{scene}", pcm)
    override_counts = {}
    for pair, length in joins.items():
        source, destination = pair
        name = join_name(pair)
        if pair in inserted:
            bridge, override_counts[name] = pcm16(overrides[pair])
            payload = bridge_member(bodies[source][0] if source in bodies else None, song_gain(bridge, song_gain_db),
                                    bodies[destination][0] if destination in bodies else None)
        elif pair in overrides:
            payload, override_counts[name] = pcm16(overrides[pair])
            payload = song_gain(payload, song_gain_db)
        else:
            outgoing = bodies[source][0] if source in bodies else None
            incoming = bodies[destination][0] if destination in bodies else None
            payload = mix_tail_head(outgoing, incoming, length)
        add_asset(name, payload)
    report["sceneSaturatedSamples"] = {name: count for name, (_, count) in bodies.items()}
    report["overrideSaturatedSamples"] = override_counts
    return make_manifest(report, lengths, joins, assets, stay_scene, region, order, inserted, stay_at), members


def song_gain(pcm, gain_db):
    """The opt-in song-wide gain, the same round(sample x 10^(gain/20)) as approve's (bridge_level)."""
    if not gain_db:
        return pcm
    from bridge_level import apply_gain
    return apply_gain(pcm, gain_db)


def peak_report(manifest, members, bridges):
    """Every scene's true peak, and each inserted bridge's against the song's own ceiling, the
    louder of -1 dBTP and the hotter scene it joins. Reported, never refused, never changed. `suggestedSongGainDb`
    brings the hottest scene to -1 dBTP, for the opt-in --song-gain-db; null when every scene is at or under it."""
    from bridge_level import CEILING_DBTP, channels, true_peak_dbtp
    rounded = lambda value: round(value, 2) if value > -math.inf else None
    pcm = lambda asset: members[manifest["assets"][asset]["path"]][44:]
    scenes = {scene: true_peak_dbtp(channels(pcm(row["asset"])), extrema_only=True)
              for scene, row in manifest["song"]["scenes"].items()}
    report = {"scenes": {scene: rounded(value) for scene, value in sorted(scenes.items())}, "bridges": {}}
    for source, destination in sorted(bridges):
        name = join_name((source, destination))
        member = channels(pcm(name))
        head = EDGE_FRAMES if source != "silence" else 0
        tail = EDGE_FRAMES if destination != "silence" else 0
        inner = [channel[head:len(channel) - tail] for channel in member]   # without the carried scene frames
        peak = true_peak_dbtp(inner, extrema_only=True)
        ceiling = max(CEILING_DBTP, *(scenes[side] for side in (source, destination) if side in scenes))
        report["bridges"][bridge_name((source, destination))] = {
            "truePeakDbtp": rounded(peak), "ceilingDbtp": rounded(ceiling), "overCeiling": peak > ceiling}
    hottest = max(scenes.values())
    report["suggestedSongGainDb"] = suggested_song_gain(hottest)
    report["warnings"] = peak_warnings(report)
    return report


def suggested_song_gain(hottest):
    """The --song-gain-db that brings the hottest scene to -1 dBTP or under: rounded down to 0.1 dB, so it never
    leaves the scene a few hundredths over, and None when nothing is over or the result is 0 ."""
    from bridge_level import CEILING_DBTP
    if not hottest > CEILING_DBTP:
        return None
    gain = math.floor(round((CEILING_DBTP - hottest) * 10, 9)) / 10       # round(…, 9): no float-fuzz extra 0.1
    return gain if gain < 0 else None


def peak_warnings(report):
    """One musical sentence per scene above -1 dBTP, and per bridge above its song's ceiling. Warnings
    only: the audio is packaged exactly as given."""
    from bridge_level import CEILING_DBTP
    signed = lambda value: f"{value:+.1f}"
    lines = []
    for scene, peak in sorted(report["scenes"].items()):
        if peak is not None and peak > CEILING_DBTP:
            lines.append(f"Scene {scene.upper()} peaks at {signed(peak)} dBTP, hotter than the {CEILING_DBTP:.0f} dBTP "
                         "that keeps it clean on phones and in compressed streams. It's packaged exactly as you made "
                         f"it; for headroom, lower the whole song with --song-gain-db "
                         f"{report['suggestedSongGainDb']:.1f}, or bounce the scene quieter.")
    for name, row in sorted(report["bridges"].items()):
        if row["overCeiling"]:
            lines.append(f"The {name.replace('-to-', ' to ')} bridge peaks at {signed(row['truePeakDbtp'])} dBTP, "
                         f"above the loudest of its scenes (and {CEILING_DBTP:.0f} dBTP). It's kept as approved; "
                         "listen to it before you share the song.")
    return lines


def zip_budget(manifest):
    manifest_bytes = len(json_bytes(manifest))
    wav_bytes = sum(44 + pin["frames"] * STRIDE for pin in manifest["assets"].values())
    paths = ["manifest.json", *(pin["path"] for pin in manifest["assets"].values())]
    # The fixed ZipInfo writer has empty local/central extras, no descriptors, and no ZIP64.
    overhead = 22 + sum(30 + 46 + 2 * len(path.encode("ascii")) for path in paths)
    return {"wavMembersBytes": wav_bytes, "manifestBytes": manifest_bytes,
            "zipMetadataBytes": overhead, "archiveBytes": wav_bytes + manifest_bytes + overhead}


def play_order(manifest):
    """Member paths in the order a listener first needs them: the first scene's entrance, the first scene,
    its first outgoing join, then each later scene and its outgoing join along the hands-off route, then every other
    member by name. The manifest always comes first."""
    assets = manifest["assets"]
    key = lambda end: end.get("sceneId")
    joins = {(key(row["from"]), key(row["to"])): row["overlapAsset"] for row in manifest["edits"]["treatments"]}
    scenes = [manifest["song"]["scenes"][row["scene"]]["asset"] for row in manifest["song"]["arrangement"]]
    route = [None, *(row["scene"] for row in manifest["song"]["arrangement"]), None]
    heard = []
    for index, scene in enumerate(scenes):
        heard += [joins[route[index], route[index + 1]], scene]
    heard.append(joins[route[-2], None])
    ordered = []
    for asset in heard:
        if assets[asset]["path"] not in ordered:
            ordered.append(assets[asset]["path"])
    return ordered + sorted(pin["path"] for pin in assets.values() if pin["path"] not in ordered)


def stored_zip(manifest, members, limit, in_play_order=False):
    manifest_bytes = json_bytes(manifest)
    if len(manifest_bytes) > MAX_MANIFEST_BYTES:
        raise Refusal(f"manifest exceeds {MAX_MANIFEST_BYTES} bytes")
    names = play_order(manifest) if in_play_order else sorted(members)
    stream = BytesIO()
    with ZipFile(stream, "w", allowZip64=False) as archive:
        for name, payload in [("manifest.json", manifest_bytes), *((name, members[name]) for name in names)]:
            entry = ZipInfo(name)
            entry.create_system = 3
            entry.external_attr = 0o100644 << 16
            archive.writestr(entry, payload)
    body = stream.getvalue()
    if limit is not None and len(body) > limit:
        raise Refusal(f"stored ZIP including metadata is {len(body)} bytes, limit {limit}")
    return body


def read_overrides(directory):
    if directory is None:
        return {}
    paths = {f"{join_name(pair)}.wav": pair for pair in PAIRS}
    overrides = {}
    for path in sorted(directory.iterdir()):
        if path.name not in paths:
            raise Refusal(f"{path.name}: not a supported directed override filename")
        overrides[paths[path.name]] = wav_info(path)
    return overrides


def region_for_bars(bpm, bars, beats_per_bar):
    if not 1 <= bpm <= 999 or beats_per_bar < 1:
        raise Refusal("expected BPM 1–999 and a positive beats-per-bar value")
    start, count = bars
    if start < 1 or count < 1:
        raise Refusal("Stay needs a positive one-based start bar and bar count")
    scale = Fraction(60 * RATE * beats_per_bar, bpm)
    return nearest_frame((start - 1) * scale), nearest_frame((start - 1 + count) * scale)


METER_NOTES = (1, 2, 4, 8, 16)
NO_METER = ("say the song's meter for a Stay bar range: add --meter N/D (for example --meter 3/4 or --meter 7/8) or "
            "--beats-per-bar N (quarter notes per bar). The packager does not assume 4/4.")


def stay_beats(beats_per_bar=None, meter=None):
    """Quarter notes per bar for a Stay bar range, from --meter N/D or --beats-per-bar N. Never assumed:
    a 4/4 bar range in 3/4 or 7/8 lands off the bar line, and no reader can tell."""
    if meter is not None:
        try:
            numerator, denominator = (int(part) for part in meter.split("/"))
        except ValueError:
            raise Refusal(f"meter {meter!r} is not N/D (for example 6/8)") from None
        if not 1 <= numerator <= 32 or denominator not in METER_NOTES:
            raise Refusal(f"meter {meter!r}: N from 1 to 32 over 1, 2, 4, 8 or 16")
        beats = Fraction(4 * numerator, denominator)
        if beats_per_bar is not None and beats_per_bar != beats:
            raise Refusal(f"--meter {meter} is {beats} quarter notes per bar, but --beats-per-bar says {beats_per_bar}")
        return beats
    if beats_per_bar is None:
        raise Refusal(NO_METER)
    return beats_per_bar


def default_stay(bpm, beats, meter):
    """The default Stay in the given meter: bar 2 of scene A, one bar long, as STAY is in 4/4 at 120 BPM.
    At a tempo whose bar is not a whole number of frames (105 BPM in 4/4: 109,714.29), the bar lines are rounded to
    the nearest frame from the scene's frame 0, as --stay-bars rounds them, so the loop is the rounded bar
    span. `meter` names the meter in messages."""
    if not 1 <= bpm <= 999:
        raise Refusal("expected BPM 1–999")
    return region_for_bars(bpm, (2, 1), beats)


def stay_region(bpm, stay_bars, beats_per_bar=None, meter=None):
    """The Stay region for a packager command line: a bar range needs the meter; a meter without
    a bar range gives bar 2 in that meter; neither keeps the fixed default STAY."""
    if stay_bars:
        return region_for_bars(bpm, stay_bars, stay_beats(beats_per_bar, meter))
    if meter is not None or beats_per_bar is not None:
        return default_stay(bpm, stay_beats(beats_per_bar, meter), meter or f"{beats_per_bar} quarter notes per bar")
    return STAY


def json_beats(beats):
    """Quarter notes per bar for a JSON receipt: a whole number stays a number, 7/8's 3.5 is written "7/2"."""
    beats = Fraction(beats)
    return int(beats) if beats.denominator == 1 else str(beats)


def arrangement_order(value):
    order = tuple(value.split(","))
    if len(order) != len(SCENES) or set(order) != set(SCENES):
        raise argparse.ArgumentTypeError("order must list a,b,c once each, in the desired order")
    return order


def order_issue(order):
    """None when the arrangement plays a, b and c at least once each, never one scene twice in a row (there is no
    join from a scene to itself), and at most MAX_OCCURRENCES scenes in all ."""
    if (not len(SCENES) <= len(order) <= MAX_OCCURRENCES or set(order) != set(SCENES)
            or any(first == second for first, second in zip(order, order[1:]))):
        return (f"the order must play a, b and c at least once each, never the same scene twice in a row, and at most "
                f"{MAX_OCCURRENCES} scenes in all (for example a,b,a,c); got {','.join(order)}")
    return None


def arrangement_with_repeats(value):
    order = tuple(value.split(","))
    issue = order_issue(order)
    if issue:
        raise argparse.ArgumentTypeError(issue)
    return order


FLAC_FEATURE = "flac-members-v1"
GENERATED_EDGES = "generated-entrances-v1"
PROVENANCE_FIELDS = {"model": 64, "prompt": 4096, "generatedAt": None, "sourceOptionSha256": None,
                     "approvedBridgeSha256": None}
HEX64 = set("0123456789abcdef")


def provenance_issue(record):
    """Why `record` is not a valid provenance object, or None."""
    if type(record) is not dict or set(record) - {"approveGainDb"} != set(PROVENANCE_FIELDS):
        return f"provenance has the fields {sorted(PROVENANCE_FIELDS)}, exactly, and may have approveGainDb"
    if "approveGainDb" in record:       # The gain approve_option.py baked into the bridge
        gain = record["approveGainDb"]
        if type(gain) not in (int, float) or not -24 <= gain < 0 or round(gain, 2) != gain:     # Only lowers
            return "provenance approveGainDb must be a negative number of dB from -24 to just under 0, to 2 decimals"
    record = {field: record[field] for field in PROVENANCE_FIELDS}
    for field, limit in PROVENANCE_FIELDS.items():
        value = record[field]
        if type(value) is not str:
            return f"provenance {field} must be text"
        if limit and not 1 <= len(value) <= limit:
            return f"provenance {field} must be 1 to {limit} characters"
    stamp = record["generatedAt"]
    if not (len(stamp) == 20 and stamp[4] == stamp[7] == "-" and stamp[10] == "T" and stamp[13] == stamp[16] == ":"
            and stamp[19] == "Z" and (stamp[:4] + stamp[5:7] + stamp[8:10] + stamp[11:13] + stamp[14:16]
                                      + stamp[17:19]).isdigit()):
        return "provenance generatedAt must be an RFC 3339 UTC time like 2026-12-17T01:40:00Z"
    from datetime import datetime
    try:            # A real date and time; 2026-02-31 and a leap second :60 are refused
        datetime(int(stamp[:4]), int(stamp[5:7]), int(stamp[8:10]), int(stamp[11:13]), int(stamp[14:16]),
                 int(stamp[17:19]))
    except ValueError:
        return f"provenance generatedAt {stamp} is not a real date and time"
    for field in ("sourceOptionSha256", "approvedBridgeSha256"):
        if len(record[field]) != 64 or not set(record[field]) <= HEX64:
            return f"provenance {field} must be 64 lowercase hex characters"
    return None


def read_provenance(directory, bridges):
    """X-to-Y.provenance.json beside approved bridges (approve_option.py --provenance-model)."""
    records = {}
    if directory is None:
        return records
    for path in sorted(directory.glob("*.provenance.json")):
        names = {f"{join_name(pair)}.provenance.json": pair for pair in bridges}
        names.update({f"{bridge_name(pair)}.provenance.json": pair for pair in bridges})
        pair = names.get(path.name)
        if pair is None:
            raise Refusal(f"{path.name}: provenance for a bridge that is not in the folder")
        record = json.loads(path.read_text(encoding="utf-8"))
        issue = provenance_issue(record)
        if issue:
            raise Refusal(f"{path.name}: {issue}")
        records[join_name(pair)] = record
    return records


def as_version_3(manifest, members, provenance):
    """The same song as .sasplay version 3: every audio member FLAC-coded, decoding to the very same
    PCM, so every route hash is unchanged; provenance on the approved bridges."""
    from flac_codec import encode

    flac = {}
    for asset, pin in manifest["assets"].items():
        wav = members.pop(pin["path"])
        coded = encode(wav[44:], pin["frames"])
        path = f"audio/{asset}.flac"
        flac[path] = coded
        pin.update(path=path, sha256=sha256(coded).hexdigest(), codec="flac")
        if asset in provenance:
            pin["provenance"] = provenance[asset]
    members.update(flac)
    manifest["proposalVersion"] = 3
    manifest["requiredFeatures"] = [*manifest["requiredFeatures"], FLAC_FEATURE]
    edits = manifest["edits"]
    stay = edits["artistStay"]["assetId"]
    edits["artistStay"]["assetSha256"] = manifest["assets"][stay]["sha256"]
    for row in edits["repeatRegions"]:
        row["assetSha256"] = manifest["assets"][row["assetId"]]["sha256"]
    return manifest, members


def read_bridges(directory):
    """Inserted bridge WAVs: X-to-Y.wav for scene pairs, each played whole between X's end and Y's
    frame 0. Entrances and exits keep their default treatments."""
    if directory is None:
        return {}
    names = {f"{join_name(pair)}.wav": pair for pair in PAIRS if "silence" not in pair}
    names.update({f"{bridge_name(pair)}.wav": pair for pair in PAIRS})     # Silence-to-A, A-to-Silence
    bridges = {}
    for path in sorted(directory.iterdir()):
        if (path.name.startswith(".") or path.name in {f"{scene.upper()}.wav" for scene in SCENES}
                or path.name.endswith(".provenance.json")):
            continue      # the scenes and the approve step's provenance may sit beside their bridges
        if path.name not in names:
            raise Refusal(f"{path.name}: not a bridge name; bridges are named like A-to-B.wav, between two scenes, "
                          "or Silence-to-A.wav and A-to-Silence.wav for a generated entrance or exit")
        if names[path.name] in bridges:
            raise Refusal(f"{path.name}: two files name the same bridge")
        bridges[names[path.name]] = wav_info(path)
    return bridges


def package_inputs(inputs, bpm, join_frames=DEFAULT_JOIN_FRAMES, overrides=None,
                   *, stay_scene="a", region=STAY, order=SCENES, profile=SHORT, prepare_stay=None, bridges=None,
                   stay_occurrence=1, in_play_order=True, format_version=2, provenance=None, song_gain_db=None):
    if format_version not in (2, 3):
        raise Refusal(f"--format-version {format_version}: this packager writes .sasplay version 2 (the default) or 3 "
                      "(draft: FLAC members and provenance)")
    if song_gain_db is not None and not (type(song_gain_db) in (int, float) and -24 <= song_gain_db < 0):
        raise Refusal("--song-gain-db lowers the whole song: give a number of dB from -24 to just under 0")
    if provenance and format_version != 3:
        raise Refusal("the bridges folder has provenance (*.provenance.json); provenance needs --format-version 3")
    if not 2 <= join_frames <= MAX_WAV_FRAMES:
        raise Refusal(f"generated treatments need 2–{MAX_WAV_FRAMES} frames")
    if stay_scene not in SCENES or not 0 <= region[0] < region[1]:
        raise Refusal("Stay must name a scene and a positive half-open frame interval")
    if len(order) != len(SCENES) or set(order) != set(SCENES):
        if order_issue(order):
            raise Refusal(order_issue(order))
    stay_at = stay_position(order, stay_scene, stay_occurrence)
    bridges = bridges or {}
    both = sorted(join_name(pair) for pair in set(bridges) & set(overrides or {}))
    if both:
        raise Refusal(f"{', '.join(both)}: given both as a bridge and as an override; choose one")
    edges = sorted(bridge_name(pair) for pair in bridges if "silence" in pair)
    if edges and format_version != 3:
        raise Refusal(f"{edges[0]}.wav: a generated entrance or exit needs --format-version 3")
    overrides = {**(overrides or {}), **bridges}
    inserted = frozenset(bridges)
    clips, report = inspect_inputs(inputs, bpm, max_frames=profile.scene_frames)
    report["profile"] = "short" if profile == SHORT else "experimental-local"
    if profile != SHORT:
        report["compatibility"] = {"native": "pending", "web": "pending"}
    report["arrangement"] = list(order)
    report["stay"] = {"scene": stay_scene, "localFrames": list(region)}
    if stay_occurrence != 1:
        report["stay"]["occurrence"] = stay_occurrence
    lengths = {scene: clip.frames for scene, clip in clips.items()}
    short = sorted(join_name(pair) for pair, clip in bridges.items() if clip.frames < 2 * EDGE_FRAMES)
    if short:
        raise Refusal(f"{', '.join(short)}: a bridge needs at least {2 * EDGE_FRAMES} frames for its 2 ms edge fades")
    joins = {pair: overrides[pair].frames + (carried(pair) if pair in inserted else 0) if pair in overrides
             else join_frames for pair in PAIRS}
    report["overrides"] = {join_name(pair): clip.frames for pair, clip in overrides.items() if pair not in inserted}
    if inserted:
        report["bridges"] = {join_name(pair): clip.frames for pair, clip in sorted(bridges.items())}
        report["bridgeEdges"] = {"fadeFrames": EDGE_FRAMES, "shape": "quarter sine",
                                 "sceneFramesCarried": EDGE_FRAMES}
    check_budgets(report, lengths, joins, stay_scene, region, order, profile, inserted, stay_at,
                  encoded=format_version == 3)
    plan = make_manifest(report, lengths, joins, asset_roster(lengths, joins), stay_scene, region, order, inserted,
                         stay_at)
    budget = zip_budget(plan)
    report["zipPlan"] = budget
    report["budget"] = profile_usage(profile, max(lengths.values()), budget["archiveBytes"],
                                     max(report["routeFrames"].values()), max(joins.values()))
    if (format_version == 2 and budget["archiveBytes"] > profile.archive_bytes
            and budget["wavMembersBytes"] <= profile.archive_bytes):
        report["issues"].append(f"stored ZIP including metadata exceeds the {profile.archive_bytes}-byte ZIP limit")
    if report["issues"]:
        return None, report
    bodies = {scene: pcm16(clip, max_frames=profile.scene_frames) for scene, clip in clips.items()}
    bodies = {scene: (song_gain(pcm, song_gain_db), saturated) for scene, (pcm, saturated) in bodies.items()}
    if prepare_stay is not None:
        pcm, saturated = bodies[stay_scene]
        bodies[stay_scene] = prepare_stay(pcm), saturated
    issue = stay_seam_issue(bodies[stay_scene][0], stay_scene, region)
    if issue:
        report["issues"].append(issue)
        return None, report

    manifest, members = build_members(report, lengths, joins, bodies, overrides, stay_scene, region, order, inserted,
                                      stay_at, song_gain_db)
    report["truePeaks"] = peak_report(manifest, members, inserted)
    if song_gain_db is not None:
        report["songGainDb"] = song_gain_db
    if format_version == 3:
        manifest, members = as_version_3(manifest, members, provenance or {})
        if edges:           # Listed only by a song that has a generated entrance or exit
            manifest["requiredFeatures"].append(GENERATED_EDGES)
    # Members in play order are the default in version 3 only; version 2 keeps its pins.
    if format_version == 3:
        # Version 3 measures the limit on the encoded archive, the bytes a reader is given.
        body = stored_zip(manifest, members, None, True)
        report["budget"] = profile_usage(profile, max(lengths.values()), len(body),
                                         max(report["routeFrames"].values()), max(joins.values()))
        if len(body) > profile.archive_bytes:
            report["issues"].append(f"the version 3 archive with FLAC members is {len(body)} bytes, more than the "
                                    f"{profile.archive_bytes}-byte ZIP limit")
            return None, report
    else:
        body = stored_zip(manifest, members, profile.archive_bytes, in_play_order)
    if format_version == 2 and len(body) != budget["archiveBytes"]:
        raise Refusal("stored ZIP diverged from its exact preflight budget")
    if format_version == 3:
        report["formatVersion"] = 3          # a version 2 report stays byte for byte as before
    report["archiveBytes"] = len(body)
    report["archiveSha256"] = sha256(body).hexdigest()
    return body, report


def package(folder, bpm, join_frames=DEFAULT_JOIN_FRAMES, override_directory=None,
            *, stay_scene="a", region=STAY, order=SCENES, profile=SHORT, bridge_directory=None, stay_occurrence=1,
            prepare_stay=None, in_play_order=True, format_version=2, song_gain_db=None):
    bridges = read_bridges(bridge_directory)
    return package_inputs(folder_inputs(folder), bpm, join_frames, read_overrides(override_directory),
                          stay_scene=stay_scene, region=region, order=order, profile=profile,
                          bridges=bridges, stay_occurrence=stay_occurrence,
                          prepare_stay=prepare_stay, in_play_order=in_play_order, format_version=format_version,
                          provenance=read_provenance(bridge_directory, bridges), song_gain_db=song_gain_db)


def stay_taper(radius, region, profile):
    """A Stay seam taper of `radius` frames (preview_correction.taper), for a Stay whose bar lines are not silent."""
    from preview_correction import taper

    def prepare(pcm):
        return taper(pcm, 16, region, radius, max_frames=profile.scene_frames)[0]
    return prepare


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("output", type=Path, help="new .sasplay path")
    parser.add_argument("--bpm", type=int, required=True)
    parser.add_argument("--join-frames", type=int, default=DEFAULT_JOIN_FRAMES)
    parser.add_argument("--overrides", type=Path, help="directory of optional directed treatment WAVs")
    parser.add_argument("--stay-scene", choices=SCENES, default="a")
    parser.add_argument("--stay-bars", type=marker, metavar="START:COUNT")
    parser.add_argument("--beats-per-bar", type=int, help="quarter notes per bar; needed with --stay-bars")
    parser.add_argument("--meter", metavar="N/D", help="the song's meter; needed with --stay-bars (or --beats-per-bar)")
    parser.add_argument("--order", type=arrangement_with_repeats, default=SCENES, metavar="A,B,C",
                        help="scene order; a scene may come back, for example a,b,a,c")
    parser.add_argument("--bridges", type=Path, help="directory of inserted bridge WAVs named like A-to-B.wav")
    parser.add_argument("--stay-occurrence", type=int, default=1, metavar="N",
                        help="which time the Stay scene plays holds the Stay, for example 2 for the A reprise")
    parser.add_argument("--stay-taper", type=int, metavar="FRAMES",
                        help="taper the Stay's two seams to silence over this many frames (for audio that is not "
                             "silent on its bar lines)")
    parser.add_argument("--experimental-local", action="store_true", help="long profile; native and Web pending")
    order_group = parser.add_mutually_exclusive_group()
    order_group.add_argument("--play-order", dest="play_order", action="store_true", default=True,
                             help="the default since members in the order a listener first "
                                  "needs them, which publish requires; kept so older commands still run")
    order_group.add_argument("--sorted", dest="play_order", action="store_false",
                             help="members by name, as before (tests and comparisons only: publish refuses it with "
                                  "ARCHIVE_NOT_IN_PLAY_ORDER; same members, same bytes inside each)")
    parser.add_argument("--format-version", type=int, default=2, choices=(2, 3),
                        help="3 is the draft with FLAC members and provenance; 2, the default, is "
                             "unchanged")
    parser.add_argument("--song-gain-db", type=float, metavar="DB",
                        help="opt-in: lower every scene, join and bridge by the same gain (the report's "
                             "truePeaks.suggestedSongGainDb brings the hottest scene to -1 dBTP)")
    args = parser.parse_args()
    try:
        if args.stay_scene != "a" and args.stay_bars is None:
            raise Refusal("select the bar range when moving Stay to another scene")
        region = stay_region(args.bpm, args.stay_bars, args.beats_per_bar, args.meter)   # Never 4/4 in 3/4
        profile = EXPERIMENTAL_LOCAL if args.experimental_local else SHORT
        body, report = package(args.folder, args.bpm, args.join_frames, args.overrides,
                               stay_scene=args.stay_scene, region=region, order=args.order, profile=profile,
                               bridge_directory=args.bridges, stay_occurrence=args.stay_occurrence,
                               prepare_stay=stay_taper(args.stay_taper, region, profile)
                               if args.stay_taper is not None else None, in_play_order=args.play_order,
                               format_version=args.format_version, song_gain_db=args.song_gain_db)
        if body is not None:
            with args.output.open("xb") as output:
                output.write(body)
    except (OSError, Refusal) as error:
        report = {"issues": [str(error)]}
    print(json.dumps(report, indent=2))
    return 2 if report["issues"] else 0


if __name__ == "__main__":
    from lf_output import lf_stdout
    lf_stdout()
    raise SystemExit(main())
