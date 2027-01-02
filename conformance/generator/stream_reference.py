"""Hash a generated stored archive and its routes with bounded direct PCM reads.

Usage: python3 -EB stream_reference.py ARCHIVE [--starts b,c]

By default it prints the hands-off and Stay routes (the 828 reader.json shape). --starts adds, per named scene, the
route a listener hears when playback starts at that scene: its silence entrance, that scene and every later scene of
the arrangement, the exit and the authored silence, with no Stay. With --starts, `startsWithStay` also
holds, for each named scene whose route still reaches the Stay's occurrence (the Stay lies at or after the start),
that route with the Stay taken once; a start past the Stay has no entry there. A scene
that is not in the arrangement, or that has no silence entrance in the archive, is refused. A manifest whose sampleRateHz is not the audio's 48 kHz is
refused.

Every treatment's trims must have one of the two shapes the packager writes; anything else is refused
with its own code, before any route is read, whether or not the join is on a route. The code starts the message,
so other readers can copy both:
- TRIM_NOT_AT_SCENE_EDGE: a trim must run to the end of the outgoing scene and from the start of the incoming one,
  and a Silence side has the empty trim [0, 0].
- TRIM_LONGER_THAN_JOIN: no trim is longer than its join.
- SILENCE_ENTRANCE_TRIM / SILENCE_EXIT_TRIM: at a Silence edge the scene's trim is exactly the join (an entrance or
  exit is never bridge-shaped).
- BRIDGE_TRIMS_MIXED / BRIDGE_TRIMS_UNEQUAL: between two scenes, both trims are the whole join (a crossfade) or both
  are the same length, shorter than the join (an inserted bridge).
"""

import argparse
from array import array
from contextvars import ContextVar
from hashlib import sha256
from io import BytesIO
import json
import os
from pathlib import Path
from struct import pack, unpack
import sys
from struct import error as error_struct
from zipfile import ZIP_STORED, BadZipFile, ZipFile
from zlib import crc32

from flac_codec import FlacError, decode, frame_starts, streaminfo
from package_folder import EXPERIMENTAL_LOCAL, MAX_MANIFEST_BYTES, provenance_issue
from wav_folder import MAX_WAV_FRAMES, RATE, STRIDE, Refusal, open_input

CHUNK_BYTES = 64 * 1024
LOCAL_HEADER_BYTES = 30
ZIP_EOCD_BYTES = 22
CENTRAL_HEADER_BYTES = 46
MAX_DIRECTORY_BYTES = 4096
WAV_HEADER_BYTES = 44
ZERO = bytes(CHUNK_BYTES)


MALFORMED = (BadZipFile, NotImplementedError, ValueError, KeyError, TypeError, AttributeError, IndexError,
             error_struct, UnicodeDecodeError, OverflowError, RecursionError)


class UncodedRefusal(Refusal):
    """A refusal that is not damage to the song (a caller's option it can't serve, a reader for another
    kind of song, a size limit). It stays uncoded in every version; ARCHIVE_MALFORMED never wraps it."""


SONG_VERSION = ContextVar("sasplay_song_version", default=None)    # set by format_gate while a song is read
ENTRY_DEPTH = ContextVar("sasplay_entry_depth", default=0)
SONG_PEEK = ContextVar("sasplay_song_peek", default=None)        # (read, size) of the song being read


def learn_version(read, size):
    """The song's proposalVersion from its
    manifest.json, wherever the manifest can be reached, or None. Only reads, judges nothing, never raises. Tried in
    order: the first member's local header (manifest.json is member 0 in every packager), then the central
    directory's entry for manifest.json (by its local header, else by the directory's own lengths). Every reader
    calls it before it codes a plain refusal, so damage elsewhere in a readable version 2 song keeps its words."""
    def manifest_at(offset, name_bytes=None, stored=None):
        header = read(offset, LOCAL_HEADER_BYTES)
        if len(header) == LOCAL_HEADER_BYTES and header[:4] == b"PK\x03\x04":
            flags, method, _, _, _, compressed, _, names, extra = unpack("<2H2H3I2H", header[6:30])
            if read(offset + LOCAL_HEADER_BYTES, names) == b"manifest.json" and method == 0 and not flags & 8:
                return read(offset + LOCAL_HEADER_BYTES + names + extra, min(compressed, 2 << 20))
        if stored is not None:                   # the local header is damaged: the directory's lengths
            return read(offset + LOCAL_HEADER_BYTES + name_bytes, min(stored, 2 << 20))
        return None

    def version_of(raw):
        try:
            manifest = json.loads(raw.decode("utf-8")) if raw else None
        except ValueError:
            return None
        version = manifest.get("proposalVersion") if type(manifest) is dict else None
        return version if type(version) is int and not isinstance(version, bool) else None

    try:
        found = version_of(manifest_at(0))
        if found is not None:
            return found
        tail = read(size - ZIP_EOCD_BYTES, ZIP_EOCD_BYTES)
        if len(tail) != ZIP_EOCD_BYTES or tail[:4] != b"PK\x05\x06":
            return None
        central_bytes, central_start = unpack("<2I", tail[12:20])
        directory = read(central_start, min(central_bytes, 4 << 20))
        at = 0
        while at + CENTRAL_HEADER_BYTES <= len(directory) and directory[at:at + 4] == b"PK\x01\x02":
            stored, names, extra, notes = unpack("<I", directory[at + 20:at + 24]) + unpack(
                "<3H", directory[at + 28:at + 34])
            offset, = unpack("<I", directory[at + 42:at + 46])
            if directory[at + CENTRAL_HEADER_BYTES:at + CENTRAL_HEADER_BYTES + names] == b"manifest.json":
                return version_of(manifest_at(offset, names, stored))
            at += CENTRAL_HEADER_BYTES + names + extra + notes
    except Exception:                    # noqa: BLE001: a damaged song may defeat any read; then it is unknown
        return None
    return None


def song_version():
    """The version the song is known to have: the manifest the reader has read, else one it can still reach."""
    version = SONG_VERSION.get()
    if version is None and SONG_PEEK.get() is not None:
        version = learn_version(*SONG_PEEK.get())
    return version


def archive_malformed(error):
    """A plain refusal of structural damage (cuts, truncations, ZIP damage, a malformed or
    wrong-typed manifest) is ARCHIVE_MALFORMED, with its words after the code, unless the song is known to be version
    2: a version 2 song whose manifest was read keeps its uncoded words exactly. Damage that stops the manifest being
    read leaves the version unknown; that song is refused as before, now with the code before the same words, in every
    reader (so the readers agree on it)."""
    if type(error) is not Refusal or song_version() == 2:          # The version first, wherever it can be read
        return error
    return FormatRefusal("ARCHIVE_MALFORMED", str(error))


def entry_point(function, unexpected):
    """The guard every reader's entry point shares: a coded refusal passes through; a plain refusal
    goes through archive_malformed; FlacError becomes its coded refusal; anything else goes to `unexpected`. The song's
    version is tracked from the outermost entry, so nested entry points see it."""
    from functools import wraps

    @wraps(function)
    def guarded(*args, **kwargs):
        outermost = ENTRY_DEPTH.get() == 0
        depth = ENTRY_DEPTH.set(ENTRY_DEPTH.get() + 1)
        version = SONG_VERSION.set(None) if outermost else None
        peek = SONG_PEEK.set(None) if outermost else None
        try:
            return function(*args, **kwargs)
        except Refusal as error:
            refusal = archive_malformed(error)
            if refusal is error:
                raise
            raise refusal from None
        except FlacError as error:
            raise FormatRefusal(error.code, str(error).split(": ", 1)[-1]) from None
        except Exception as error:          # noqa: BLE001: each reader decides what an unexpected failure is
            raise archive_malformed(unexpected(error)) from None
        finally:
            ENTRY_DEPTH.reset(depth)
            if outermost:
                SONG_VERSION.reset(version)
                SONG_PEEK.reset(peek)
    return guarded


def refusing(function):
    """A reader's entry point never ends in a traceback on bad input. A coded refusal or a
    Refusal passes through; FlacError becomes its coded refusal; any other failure while reading a malformed archive
    (a damaged directory, a manifest that is not JSON, a field missing or of the wrong type) is a Refusal saying so,
    as progressive_reader.py's command line refuses them (exit 2). A version 3 song's (or an unreadable
    one's) plain refusals are ARCHIVE_MALFORMED."""
    def unexpected(error):
        if isinstance(error, MALFORMED):
            return Refusal(f"the archive is malformed: {type(error).__name__}: {error}")
        raise error
    return entry_point(function, unexpected)


def refuse_member_hash(asset, path):
    """A member whose bytes do not match its pin, in every reader."""
    raise FormatRefusal("MEMBER_HASH_MISMATCH", f"{asset} ({path}) arrived but does not match its sha256 and CRC-32; "
                                                 "it was not used")


def blocks(source, offset, size):
    source.seek(offset)
    while size:
        count = min(size, CHUNK_BYTES)
        body = source.read(count)
        if len(body) != count:
            raise Refusal("stored input was truncated during bounded reference read")
        yield body
        size -= count


V2_FEATURES = ("artist-stay-v1", "edited-transitions-v1", "one-sided-fades-v1")
GENERATED_EDGES = "generated-entrances-v1"     # Generated Silence-to-X and X-to-Silence bridges
LARGE = "large-archive-v1"                      # Large songs, chunk hashes, provenance.json
VERSIONS = {2: V2_FEATURES, 3: (*V2_FEATURES, "flac-members-v1", GENERATED_EDGES, LARGE)}
DEFINING = {3: ("flac-members-v1", *V2_FEATURES)}   # A v3 song lists these
# The fixed values a v3 song may use
EDITS_VERSIONS = (1,)
TREATMENT_KINDS = ("fade", "cut")
END_KINDS = ("scene", "silence")
AUTHORED_KINDS = ("entrance", "exit", "crossfade")


class FormatRefusal(Refusal):
    """A version this reader can't play. `code` is stable; the message starts with it."""

    def __init__(self, code, message):
        super().__init__(f"{code}: {message}")
        self.code = code


def format_gate(manifest, versions=None):
    """Refuse a format version or a required feature this reader doesn't have, before anything else is read."""
    versions = VERSIONS if versions is None else versions
    if type(manifest) is not dict:
        raise Refusal(f"the manifest is {type(manifest).__name__}, not a JSON object")
    version = manifest.get("proposalVersion")
    SONG_VERSION.set(version if type(version) is int else None)
    if type(version) is not int or version not in versions:
        newest = max(versions)
        raise FormatRefusal("UNSUPPORTED_FORMAT_VERSION",
                            f"this reader plays .sasplay version {newest}; this song is version {version}. "
                            "Update the player.")
    features = manifest.get("requiredFeatures")
    if type(features) is not list:
        raise FormatRefusal("UNKNOWN_REQUIRED_FEATURE", f"this song lists requiredFeatures as {features!r}, not a "
                                                        "list. Update the player.")
    for feature in features:
        if feature not in versions[version]:
            raise FormatRefusal("UNKNOWN_REQUIRED_FEATURE",
                                f"this song needs the feature {feature!r}, which this reader doesn't have. "
                                "Update the player.")
    for feature in DEFINING.get(version, ()):
        if feature not in features:
            raise FormatRefusal("MISSING_REQUIRED_FEATURE",
                                f"this song is version {version} but its requiredFeatures leave out {feature!r}, "
                                f"which every version {version} song lists. The file is malformed; export it again.")
    if version == 3:
        fixed_values(manifest)
        scene_count_gate(manifest)


def scene_count_gate(manifest):
    """Kit 3: a version 3 song with a number of scenes its profile does not hold is
    SCENE_COUNT_OUT_OF_RANGE, not a damaged archive. A song that lists large-archive-v1 holds 1 to 15 scenes; any
    other version 3 song holds exactly 3. Judged last in the format gate, so a reader that lacks one of the song's
    features says that first. A manifest whose song.scenes is not an object is left to the checks that call it
    malformed. Version 2 songs never come here."""
    from large_archive import MAX_SCENES, MIN_SCENES
    song = manifest.get("song")
    scenes = song.get("scenes") if type(song) is dict else None
    if type(scenes) is not dict:
        return
    count = len(scenes)
    if LARGE in manifest["requiredFeatures"]:
        if not MIN_SCENES <= count <= MAX_SCENES:
            raise FormatRefusal("SCENE_COUNT_OUT_OF_RANGE",
                                f"this song has {count} scene{'' if count == 1 else 's'}; a {LARGE} song has "
                                f"{MIN_SCENES} to {MAX_SCENES}.")
    elif count != 3:
        raise FormatRefusal("SCENE_COUNT_OUT_OF_RANGE",
                            f"this song has {count} scene{'' if count == 1 else 's'} and does not list {LARGE}; "
                            f"without that feature a song has exactly 3. Export it again as a {LARGE} song.")


def member_count_gate(signature, disk, central_disk, count_here, count, central_bytes, central_start, comment, size):
    """Kit 3: an end record that is whole and lists more members than any song has, or fewer, is
    SCENE_COUNT_OUT_OF_RANGE: a song of N scenes has (N + 1) squared members with its manifest (and one more with
    provenance.json), so 4 to 258 for 1 to 15 scenes. Every reader calls this where it would otherwise call the
    directory unbounded, with the end record's fields; nothing more of the file is read. An end record that is
    not whole stays a damaged archive."""
    from large_archive import MAX_AUDIO_MEMBERS, MAX_SCENES, MIN_LARGE_MEMBERS, MIN_SCENES
    most = MAX_AUDIO_MEMBERS + 2
    if ((signature, disk, central_disk, comment) == (b"PK\x05\x06", 0, 0, 0) and count_here == count
            and central_bytes > 0 and central_start + central_bytes == size - ZIP_EOCD_BYTES
            and not MIN_LARGE_MEMBERS <= count <= most):
        raise FormatRefusal("SCENE_COUNT_OUT_OF_RANGE",
                            f"the archive lists {count} member{'' if count == 1 else 's'}; a song has "
                            f"{MIN_LARGE_MEMBERS} to {most} ({MIN_SCENES} to {MAX_SCENES} scenes).")


class Limits:
    """Kit 3: the largest song a player opens. None is no limit.
    - stored_bytes: bytes of the whole file.
    - member_bytes: bytes of one audio member as stored.
    - decoded_frames: stereo frames of all the audio together (4 bytes each as PCM16 while the song is open).
    - scenes: scenes the player can hold (its screen, its memory); the format's own range is not a player limit."""

    def __init__(self, stored_bytes=None, member_bytes=None, decoded_frames=None, scenes=None):
        self.stored_bytes, self.member_bytes = stored_bytes, member_bytes
        self.decoded_frames, self.scenes = decoded_frames, scenes

    def __repr__(self):
        return (f"Limits(stored_bytes={self.stored_bytes}, member_bytes={self.member_bytes}, "
                f"decoded_frames={self.decoded_frames}, scenes={self.scenes})")


PLAYER_LIMITS = ContextVar("sasplay_player_limits", default=None)    # None: this reader opens any song of the format


class within:
    """`with within(Limits(...)):` every reader in this folder refuses a song over a limit with
    SONG_OVER_PLAYER_LIMIT. The message starts with the limit's name (storedBytes, memberBytes, decodedFrames or
    scenes), then says what the song has and what the player opens. Without it nothing here changes."""

    def __init__(self, limits):
        self.limits = limits

    def __enter__(self):
        self.token = PLAYER_LIMITS.set(self.limits)
        return self.limits

    def __exit__(self, *_):
        PLAYER_LIMITS.reset(self.token)
        return False


def over_limit(name, message):
    return FormatRefusal("SONG_OVER_PLAYER_LIMIT", f"{name}: {message}")


def stored_gate(size):
    """The whole file's bytes against the player's limit, before anything of the song is read."""
    limits = PLAYER_LIMITS.get()
    if limits is not None and limits.stored_bytes is not None and size > limits.stored_bytes:
        raise over_limit("storedBytes", f"the song is {size} bytes; this player opens up to {limits.stored_bytes}")


def limits_gate(manifest, sizes):
    """The song against the player's other limits: after the format gate (a reader that cannot read the song's
    features cannot judge its size), before any audio is read or decoded. `sizes` gives each member's stored bytes
    by path. Scenes first, then each audio member in the manifest's order, then all the frames together. What a
    malformed manifest leaves unreadable is left to the checks that call it malformed."""
    limits = PLAYER_LIMITS.get()
    if limits is None:
        return
    song = manifest.get("song")
    scenes = song.get("scenes") if type(song) is dict else None
    if limits.scenes is not None and type(scenes) is dict and len(scenes) > limits.scenes:
        raise over_limit("scenes", f"the song has {len(scenes)} scenes; this player holds up to {limits.scenes}")
    assets = manifest.get("assets")
    pins = [(asset, pin) for asset, pin in assets.items() if type(pin) is dict] if type(assets) is dict else []
    if limits.member_bytes is not None:
        for asset, pin in pins:
            stored = sizes.get(pin["path"]) if type(pin.get("path")) is str else None
            if stored is not None and stored > limits.member_bytes:
                raise over_limit("memberBytes", f"{asset} is {stored} bytes; this player opens members of up to "
                                                f"{limits.member_bytes}")
    frames = sum(pin["frames"] for _, pin in pins if type(pin.get("frames")) is int and pin["frames"] > 0)
    if limits.decoded_frames is not None and frames > limits.decoded_frames:
        raise over_limit("decodedFrames", f"the song's audio is {frames} frames; this player opens up to "
                                          f"{limits.decoded_frames}")


def fixed_values(manifest):
    """Refuse an edits version this reader doesn't know and any `kind`
    outside its fixed set, wherever it appears, before anything else is read. Version 2 songs never come here."""
    edits = manifest.get("edits")
    version = edits.get("version") if type(edits) is dict else None
    if type(version) is not int or version not in EDITS_VERSIONS:
        raise FormatRefusal("UNKNOWN_EDITS_VERSION",
                            f"this song's edits are version {version!r}; this reader knows edits version "
                            f"{', '.join(map(str, EDITS_VERSIONS))}. Update the player.")
    rows = [(f"edits.treatments[{index}]", row, "kind", TREATMENT_KINDS)
            for index, row in enumerate(edits.get("treatments") if type(edits.get("treatments")) is list else ())]
    transitions = manifest.get("directedTransitions")
    rows += [(f"directedTransitions[{index}]", row, "authoredKind", AUTHORED_KINDS)
             for index, row in enumerate(transitions if type(transitions) is list else ())]
    for where, row, own, known in rows:
        if type(row) is not dict:
            continue                                     # a row's shape is the shape checks' to refuse
        values = [(f"{where}.{own}", row.get(own), known)]
        values += [(f"{where}.{end}.kind", row[end].get("kind") if type(row.get(end)) is dict else None, END_KINDS)
                   for end in ("from", "to")]
        for field, value, allowed in values:
            if type(value) is not str or value not in allowed:
                raise FormatRefusal("UNKNOWN_KIND",
                                    f"{field} is {value!r}; a version 3 song uses {', '.join(allowed)}. The file is "
                                    "malformed; export it again.")


def member_rules(asset, pin, version, large=False):
    """The pin's codec and provenance against the format version, before its bytes are read."""
    codec = pin.get("codec", "pcm16-wav")
    wanted = {2: ("pcm16-wav", ".wav"), 3: ("flac", ".flac")}[version]
    if (codec, Path(pin["path"]).suffix) != wanted or (version == 2 and "codec" in pin):
        raise FormatRefusal("MEMBER_CODEC_MISMATCH",
                            f"{asset}: a version {version} song stores its audio as {wanted[1]} members, but this one "
                            f"is {pin['path']} ({codec})")
    if "provenance" in pin:
        issue = "provenance needs version 3" if version != 3 else \
            "a large song keeps provenance in provenance.json" if large else provenance_issue(pin["provenance"])
        if issue:
            raise FormatRefusal("PROVENANCE_INVALID", f"{asset}: {issue}")


def flac_pcm(asset, pin, data):
    """The PCM16 of a version 3 member whose bytes already matched their sha256: profile, then a checked decode."""
    try:
        info, _, count = streaminfo(data)
        if count != 1 or info["frames"] != pin["frames"] or (info["rate"], info["channels"], info["bits"]) != (
                RATE, 2, 16):
            raise FlacError("FLAC_MEMBER_INVALID", f"STREAMINFO says {info['frames']} frames of {info['rate']} Hz, "
                                                   f"{info['channels']} channels, {info['bits']} bits with {count} "
                                                   f"metadata blocks; the profile is {pin['frames']} frames of 48 kHz "
                                                   "stereo 16-bit with STREAMINFO only")
        return decode(data)
    except FlacError as error:
        raise FormatRefusal(error.code, f"{asset}: {str(error).split(': ', 1)[1]}") from None


class TrimRefusal(Refusal):
    """A malformed directed trim. `code` is stable; the message starts with it."""

    def __init__(self, code, message):
        super().__init__(f"{code}: {message}")
        self.code = code


def takes(row):
    """Every audio of a treatment: its overlapAsset, then its alternateOverlapAssets, of which a player plays one each
    time. This reference plays the first."""
    return [row["overlapAsset"], *row.get("alternateOverlapAssets", ())]


def takes_check(manifest, row, name):
    """alternateOverlapAssets, where a treatment has it: a list of other assets for the same way between two scenes of a
    large song, with the same trims."""
    if "alternateOverlapAssets" not in row:
        return
    others = row["alternateOverlapAssets"]
    if type(others) is not list or not others or any(type(asset) is not str or asset not in manifest["assets"]
                                                     for asset in others) or len(set(takes(row))) != len(takes(row)):
        raise Refusal(f"{name}: alternateOverlapAssets is a list of the song's assets, at least one, each named once")
    if LARGE not in manifest.get("requiredFeatures", ()):
        raise Refusal(f"{name}: alternateOverlapAssets needs the {LARGE} feature")
    if row["from"]["kind"] != "scene" or row["to"]["kind"] != "scene":
        raise Refusal(f"{name}: only a way between two scenes has alternateOverlapAssets")


def trim_shape(manifest, locations):
    """Refuse any treatment whose trims are not a crossfade's, an inserted bridge's or a Silence edge's ."""
    scenes = manifest["song"]["scenes"]
    generated = GENERATED_EDGES in manifest.get("requiredFeatures", ())   # Entrances may be bridges

    def side(endpoint):
        return endpoint["sceneId"] if endpoint["kind"] == "scene" else None

    for row in manifest["edits"]["treatments"]:
        source, destination = side(row["from"]), side(row["to"])
        name = f"{source or 'silence'}-to-{destination or 'silence'}"
        takes_check(manifest, row, name)
        source_end = locations[scenes[source]["asset"]][1] if source else 0
        out_trim, in_trim = row["sourceTrim"], row["destinationTrim"]
        if (any(type(value) is not int for value in (*out_trim, *in_trim)) or len(out_trim) != 2 or len(in_trim) != 2
                or out_trim[1] != source_end or in_trim[0] != 0 or not 0 <= out_trim[0] <= out_trim[1] or in_trim[1] < 0):
            raise TrimRefusal("TRIM_NOT_AT_SCENE_EDGE",
                              f"{name}: a trim must run to the end of the outgoing scene and from the start of the "
                              f"incoming one (a Silence side is [0, 0]); found sourceTrim {out_trim} and "
                              f"destinationTrim {in_trim}")
        cut, lead = out_trim[1] - out_trim[0], in_trim[1]
        for asset in takes(row):
            join = locations[asset][1]
            if max(cut, lead) > join:
                raise TrimRefusal("TRIM_LONGER_THAN_JOIN",
                                  f"{name}: a trim of {max(cut, lead)} frames is longer than the {join}-frame join")
            if source is None and lead != join and not generated:      # a Silence source's cut is 0 by the edge rule
                raise TrimRefusal("SILENCE_ENTRANCE_TRIM",
                                  f"{name}: an entrance trims exactly its {join}-frame join from the scene it starts, "
                                  f"but this one trims {lead}; a bridge can't start from Silence")
            if destination is None and (lead != 0 or (cut != join and not generated)):
                raise TrimRefusal("SILENCE_EXIT_TRIM",
                                  f"{name}: an exit trims exactly its {join}-frame join from the scene it ends, but this "
                                  f"one trims {cut}; a bridge can't end in Silence")
            if source and destination and (cut == join) != (lead == join):
                raise TrimRefusal("BRIDGE_TRIMS_MIXED",
                                  f"{name}: one scene is trimmed by the whole {join}-frame join and the other by "
                                  f"{min(cut, lead)} frames; a crossfade trims both by the join, and an inserted bridge "
                                  "trims both by the same few frames")
            if source and destination and cut != lead:
                raise TrimRefusal("BRIDGE_TRIMS_UNEQUAL",
                                  f"{name}: the bridge trims {cut} frames from the end of {source.upper()} but {lead} "
                                  f"from the start of {destination.upper()}; a bridge trims both scenes by the same "
                                  "number of frames")


def binding_check(manifest):
    """Every asset hash a binding names (the Stay and each repeat region) must be the asset's
    own pin, so an edit that changed the audio can't leave a binding pointing at the old bytes."""
    edits, assets = manifest["edits"], manifest["assets"]
    if type(edits["repeatRegions"]) is not list:            # An empty object would pass unnoticed
        raise Refusal("edits.repeatRegions is a list")
    rows = [("artistStay", edits["artistStay"])]
    rows += [(f"repeatRegions[{index}]", row) for index, row in enumerate(edits["repeatRegions"])]
    for where, row in rows:
        asset = row.get("assetId")
        pin = assets.get(asset) if type(asset) is str else None
        if pin is None or row.get("assetSha256") != pin["sha256"]:
            raise FormatRefusal("ASSET_SHA_MISMATCH",
                                f"edits.{where} names {asset!r} with sha256 {row.get('assetSha256')!r}, but the "
                                f"song's {asset} is {pin['sha256'] if pin else 'not in its assets'}; the song was "
                                "changed without its bindings. Export it again.")


def member_offsets(source, entries, end):
    members = {}
    previous_end = 0
    for entry in sorted(entries, key=lambda item: item.header_offset):
        source.seek(entry.header_offset)
        header = source.read(LOCAL_HEADER_BYTES)
        if len(header) != LOCAL_HEADER_BYTES:
            raise Refusal("truncated stored ZIP header")
        signature, _, flags, method, _, _, crc, compressed, size, names, extra = unpack("<4s5H3I2H", header)
        name = source.read(names)
        offset = entry.header_offset + LOCAL_HEADER_BYTES + names + extra
        if (signature, flags, method, crc, compressed, size, extra) != (
            b"PK\x03\x04", 0, ZIP_STORED, entry.CRC, entry.compress_size, entry.file_size, 0,
        ) or name != entry.filename.encode("ascii") or entry.header_offset < previous_end or offset + size > end:
            raise Refusal("stored ZIP range or local/central header mismatch")
        members[entry.filename] = (offset, size, crc)
        previous_end = offset + size
    return members


def verified_member(source, offset, size, crc, pinned=None, asset=None, path=None):
    """The member's sha256. With `pinned`, the hash is judged first (MEMBER_HASH_MISMATCH); the stored
    CRC-32 is judged after it, so a CRC that alone differs is the directory's damage, not the audio's."""
    digest = sha256()
    checksum = 0
    for body in blocks(source, offset, size):
        digest.update(body)
        checksum = crc32(body, checksum)
    if pinned is not None and digest.hexdigest() != pinned:
        refuse_member_hash(asset, path)
    if checksum != crc:
        raise Refusal("stored ZIP member CRC differs")
    return digest.hexdigest()


def peek_manifest(source, size):
    """The manifest of a stored archive within the large-archive-v1 bounds, or None when there is none
    to read. It only reads: nothing is judged here."""
    from large_archive import MAX_AUDIO_MEMBERS, MAX_LARGE_DIRECTORY, MAX_LARGE_MANIFEST, MIN_LARGE_MEMBERS
    try:
        source.seek(size - ZIP_EOCD_BYTES)
        tail = unpack("<4s4H2IH", source.read(ZIP_EOCD_BYTES))
        if (tail[0] != b"PK\x05\x06" or not MIN_LARGE_MEMBERS <= tail[4] <= MAX_AUDIO_MEMBERS + 2
                or tail[5] > MAX_LARGE_DIRECTORY):
            return None
        with ZipFile(source) as archive:
            entry = archive.getinfo("manifest.json")
            if entry.compress_type != ZIP_STORED or entry.file_size > MAX_LARGE_MANIFEST:
                return None
            manifest = json.loads(archive.read(entry))
        return manifest if type(manifest) is dict else None
    except (OSError, ValueError, KeyError, BadZipFile, error_struct):
        return None


def today_tail(source, size):
    """Whether the end record has today's 16-member shape (the original read_plan's first rule)."""
    source.seek(size - ZIP_EOCD_BYTES)
    signature, disk, central_disk, count_here, count, central_bytes, central_start, comment = unpack(
        "<4s4H2IH", source.read(ZIP_EOCD_BYTES))
    return ((signature, disk, central_disk, count_here, count, comment) == (b"PK\x05\x06", 0, 0, 16, 16, 0)
            and 0 < central_bytes <= MAX_DIRECTORY_BYTES and central_start + central_bytes == size - ZIP_EOCD_BYTES)


def lists_large(source, size):
    manifest = peek_manifest(source, size) if size >= ZIP_EOCD_BYTES else None
    features = manifest.get("requiredFeatures") if manifest is not None else None
    return type(features) is list and LARGE in features


def read_plan(source, size):
    """The checked plan of a stored archive. A song that lists large-archive-v1 is read within its
    own bounds; every other archive takes today's path, rule for rule. When the end record is not today's shape but
    a manifest can be read, the format gate runs first, so a song needing a feature this reader lacks says
    UNKNOWN_REQUIRED_FEATURE instead of a damaged-archive refusal."""
    stored_gate(size)
    if lists_large(source, size):
        return read_large(source, size)
    if size >= ZIP_EOCD_BYTES and not today_tail(source, size):
        manifest = peek_manifest(source, size)
        if manifest is not None:
            format_gate(manifest)
    if size < ZIP_EOCD_BYTES:
        raise Refusal("truncated stored ZIP directory")
    source.seek(size - ZIP_EOCD_BYTES)
    signature, disk, central_disk, count_here, count, central_bytes, central_start, comment = unpack(
        "<4s4H2IH", source.read(ZIP_EOCD_BYTES)
    )
    if ((signature, disk, central_disk, count_here, count, comment) != (b"PK\x05\x06", 0, 0, 16, 16, 0)
            or not 0 < central_bytes <= MAX_DIRECTORY_BYTES
            or central_start + central_bytes != size - ZIP_EOCD_BYTES):
        member_count_gate(signature, disk, central_disk, count_here, count, central_bytes, central_start, comment, size)
        raise Refusal("expected a bounded stored ZIP directory")
    with ZipFile(source) as archive:
        entries = archive.infolist()
        if (len(entries) != 16 or len({entry.filename for entry in entries}) != 16
                or any(entry.compress_type != ZIP_STORED or entry.flag_bits != 0 for entry in entries)
                or sum(entry.file_size for entry in entries) > EXPERIMENTAL_LOCAL.archive_bytes):
            raise Refusal("expected the private 16-member stored ZIP profile")
        members = member_offsets(source, entries, central_start)
        manifest_offset, manifest_size, manifest_crc = members.pop("manifest.json")
        if manifest_size > MAX_MANIFEST_BYTES:
            raise Refusal("manifest exceeds 64 KiB")
        raw_manifest = b"".join(blocks(source, manifest_offset, manifest_size))
        if crc32(raw_manifest) != manifest_crc:
            raise Refusal("stored manifest CRC differs")
        manifest = json.loads(raw_manifest)
    format_gate(manifest)
    if LARGE in manifest["requiredFeatures"]:     # listed, yet not readable within its bounds above
        raise Refusal("expected a bounded stored ZIP directory")
    limits_gate(manifest, {name: row[1] for name, row in members.items()})
    return checked_plan(source, manifest, members, False)


def read_large(source, size):
    from large_archive import MAX_AUDIO_MEMBERS, MAX_LARGE_DIRECTORY, MAX_LARGE_MANIFEST, MIN_LARGE_MEMBERS
    source.seek(size - ZIP_EOCD_BYTES)
    signature, disk, central_disk, count_here, count, central_bytes, central_start, comment = unpack(
        "<4s4H2IH", source.read(ZIP_EOCD_BYTES))
    if ((signature, disk, central_disk, comment) != (b"PK\x05\x06", 0, 0, 0) or count_here != count
            or not MIN_LARGE_MEMBERS <= count <= MAX_AUDIO_MEMBERS + 2 or not 0 < central_bytes <= MAX_LARGE_DIRECTORY
            or central_start + central_bytes != size - ZIP_EOCD_BYTES):
        raise Refusal("expected a bounded stored ZIP directory")
    with ZipFile(source) as archive:
        entries = archive.infolist()
        if (len(entries) != count or len({entry.filename for entry in entries}) != count
                or any(entry.compress_type != ZIP_STORED or entry.flag_bits != 0 for entry in entries)):
            raise Refusal("expected a stored ZIP of uniquely named, unflagged members")
        members = member_offsets(source, entries, central_start)
        if "manifest.json" not in members:
            raise Refusal("expected a stored ZIP holding manifest.json")
        manifest_offset, manifest_size, manifest_crc = members.pop("manifest.json")
        if manifest_size > MAX_LARGE_MANIFEST:
            raise Refusal(f"manifest exceeds {MAX_LARGE_MANIFEST} bytes")
        raw_manifest = b"".join(blocks(source, manifest_offset, manifest_size))
        if crc32(raw_manifest) != manifest_crc:
            raise Refusal("stored manifest CRC differs")
        manifest = json.loads(raw_manifest)
    format_gate(manifest)
    limits_gate(manifest, {name: row[1] for name, row in members.items()})
    return checked_plan(source, manifest, members, True)


def checked_plan(source, manifest, members, large):
    if not large and "provenance" in manifest:
        raise FormatRefusal("PROVENANCE_INVALID", "provenance.json needs the large-archive-v1 feature")
    declared = manifest.get("sampleRateHz")
    if type(declared) is not int or declared != RATE:
        # Every WAV is checked as 48 kHz below; a manifest that says otherwise would play at the wrong speed.
        raise Refusal(f"the manifest says sampleRateHz {declared!r}, but this archive's audio is {RATE} Hz")

    locations = {}
    version = manifest["proposalVersion"]
    decoded = BytesIO() if version == 3 else None
    scene_assets = {row["asset"] for row in manifest["song"]["scenes"].values()}
    if large:
        from large_archive import LARGE_JOIN_FRAMES, LARGE_SCENE_FRAMES, chunk_issue
    for asset, pin in manifest["assets"].items():
        member_rules(asset, pin, version, large)
        if pin["path"] not in members:
            raise Refusal(f"{asset}: its member is missing")
        offset, length, checksum = members.pop(pin["path"])
        frames = pin["frames"]
        maximum = (LARGE_SCENE_FRAMES if large else EXPERIMENTAL_LOCAL.scene_frames) if asset in scene_assets \
            else (LARGE_JOIN_FRAMES if large else MAX_WAV_FRAMES)
        payload = frames * STRIDE
        if decoded is not None:
            if not 1 <= frames <= maximum:
                raise Refusal(f"{asset}: invalid frame count")
            if large:                   # A chunked member's damage is named by its chunk, as it plays
                data = b"".join(blocks(source, offset, length))
                issue = chunk_issue(pin, length)
                if issue:
                    raise FormatRefusal("CHUNK_TABLE_INVALID", f"{asset}: {issue}")
                at = 0
                for index, (digest, _, count) in enumerate(pin["chunks"]):
                    if sha256(data[at:at + count]).hexdigest() != digest:
                        raise FormatRefusal("CHUNK_HASH_MISMATCH", f"{asset} chunk {index} does not match its sha256")
                    at += count
            verified_member(source, offset, length, checksum, pin["sha256"], asset, pin["path"])
            if not large:
                data = b"".join(blocks(source, offset, length))
            else:
                try:
                    starts = dict(frame_starts(data))    # every chunk starts on a frame, at the sample it says
                except FlacError as error:
                    raise FormatRefusal(error.code, f"{asset}: {str(error).split(': ', 1)[-1]}") from None
                at = 0
                for index, (_, first, count) in enumerate(pin["chunks"]):
                    if starts.get(at + (streaminfo(data)[1] if index == 0 else 0)) != first:
                        raise FormatRefusal("CHUNK_TABLE_INVALID", f"{asset} chunk {index} does not start on the "
                                                                   f"frame holding sample {first}")
                    at += count
            pcm = flac_pcm(asset, pin, data)
            locations[asset] = (decoded.tell(), frames, decoded)
            decoded.write(pcm)
            continue
        if not 1 <= frames <= maximum or length != WAV_HEADER_BYTES + payload:
            raise Refusal(f"{asset}: invalid WAV or frame count")
        verified_member(source, offset, length, checksum, pin["sha256"], asset, pin["path"])   # Hash first
        header = next(blocks(source, offset, WAV_HEADER_BYTES))
        expected = pack("<4sI8sIHHIIHH4sI", b"RIFF", payload + 36, b"WAVEfmt ",
                        16, 1, 2, RATE, RATE * STRIDE, STRIDE, 16, b"data", payload)
        if header != expected:
            raise Refusal(f"{asset}: changed or incompatible WAV")
        locations[asset] = (offset + WAV_HEADER_BYTES, frames)
    if large and "provenance" in manifest:
        provenance_member(manifest, members, source)
    if members:
        raise Refusal("unreferenced stored members")
    binding_check(manifest)
    return manifest, locations


def provenance_member(manifest, members, source):
    """A large song's provenance.json, checked against the manifest's reference and the join assets."""
    from large_archive import MAX_PROVENANCE_BYTES
    reference = provenance_reference(manifest)
    if reference["path"] not in members:
        raise FormatRefusal("PROVENANCE_INVALID", "the manifest's provenance names provenance.json, its sha256 and "
                                                  "its bytes")
    offset, length, checksum = members.pop(reference["path"])
    if length != reference["bytes"] or length > MAX_PROVENANCE_BYTES:
        raise FormatRefusal("PROVENANCE_INVALID", f"provenance.json is {length} bytes, not the "
                                                  f"{reference['bytes']} the manifest says (at most "
                                                  f"{MAX_PROVENANCE_BYTES})")
    data = b"".join(blocks(source, offset, length))
    if sha256(data).hexdigest() != reference["sha256"]:          # The hash first, as the chunked reader
        raise FormatRefusal("PROVENANCE_INVALID", "provenance.json does not match its sha256")
    if crc32(data) != checksum:
        raise Refusal("stored ZIP member CRC differs")
    return provenance_records(data, manifest)


def provenance_reference(manifest):
    """The manifest's provenance reference, shaped, or PROVENANCE_INVALID. Shared by the readers."""
    from large_archive import PROVENANCE_PATH
    reference = manifest["provenance"]
    if (type(reference) is not dict or set(reference) != {"path", "sha256", "bytes"}
            or reference["path"] != PROVENANCE_PATH or type(reference["bytes"]) is not int
            or type(reference["sha256"]) is not str):
        raise FormatRefusal("PROVENANCE_INVALID", "the manifest's provenance names provenance.json, its sha256 and "
                                                  "its bytes")
    return reference


def provenance_records(data, manifest):
    """provenance.json's records, every one checked; the number of records. Shared by the readers, so
    a wrong-typed field is PROVENANCE_INVALID in each, never a crash."""
    from large_archive import large_provenance_issue
    try:
        records = json.loads(data)
    except (ValueError, UnicodeDecodeError):
        records = None
    joins = {asset for row in manifest["edits"]["treatments"] for asset in takes(row)}
    if type(records) is not dict or set(records) != {"version", "assets"} or records["version"] != 1 \
            or type(records["version"]) is not int or type(records["assets"]) is not dict:
        raise FormatRefusal("PROVENANCE_INVALID", 'provenance.json is {"version": 1, "assets": {...}}')
    for asset, record in records["assets"].items():
        issue = None if asset in joins else "names a member that is not a join"
        issue = issue or large_provenance_issue(record)
        if issue:
            raise FormatRefusal("PROVENANCE_INVALID", f"provenance.json {asset}: {issue}")
    return len(records["assets"])


def route(source, manifest, locations, include_stay, start=None):
    song, edits = manifest["song"], manifest["edits"]
    arrangement = song["arrangement"]
    large = LARGE in manifest["requiredFeatures"]      # No route cap; the reference still renders it

    def key(endpoint):
        return endpoint["sceneId"] if endpoint["kind"] == "scene" else None

    treatments = {(key(row["from"]), key(row["to"])): row for row in edits["treatments"]}
    if start is not None:
        scenes = [row["scene"] for row in arrangement]
        if start not in scenes:
            raise UncodedRefusal(f"scene {start!r} is not in the arrangement ({', '.join(scenes)})")
        if (None, start) not in treatments:
            raise UncodedRefusal(f"scene {start!r} has no silence entrance in this archive")
        arrangement = arrangement[scenes.index(start):]
    scene_order = [None, *(row["scene"] for row in arrangement), None]
    path = list(zip(scene_order, scene_order[1:]))
    events, total, digest = [], 0, sha256()

    def append(kind, asset, first, end, **identity):
        nonlocal total
        count = end - first
        if not 0 <= first <= end or (total + count > EXPERIMENTAL_LOCAL.route_frames and not large):
            raise Refusal("reference range exceeds the experimental local route limit")
        if count == 0:
            return
        if asset is None:
            data = (ZERO[:min(remaining, CHUNK_BYTES)] for remaining in range(count * STRIDE, 0, -CHUNK_BYTES))
        else:
            base, frames, *own = locations[asset]       # a version 3 asset carries its decoded PCM
            if end > frames:
                raise Refusal(f"{asset}: route reads outside its PCM")
            data = blocks(own[0] if own else source, base + first * STRIDE, count * STRIDE)
        span_digest = sha256()
        for block in data:
            digest.update(block)
            span_digest.update(block)
        stop = total + count
        events.append({"kind": kind, "asset": asset, "inputFrames": [first, end],
                       "outputFrames": [total, stop], "pcmSha256": span_digest.hexdigest(), **identity})
        total = stop

    def append_join(pair):
        name = treatments[pair]["overlapAsset"]
        append("join", name, 0, locations[name][1], source=pair[0], destination=pair[1])

    repeat = edits["artistStay"]
    for row, incoming, outgoing in zip(arrangement, path, path[1:]):
        append_join(incoming)
        first = treatments[incoming]["destinationTrim"][1]
        end = treatments[outgoing]["sourceTrim"][0]
        asset = song["scenes"][row["scene"]]["asset"]
        occurrence = row["instance"]
        if include_stay and occurrence == repeat["occurrenceId"]:
            repeat_first, repeat_end = repeat["localFrames"]
            if not first <= repeat_first < repeat_end <= end:
                raise Refusal("prepared repeat sits outside the audible span")
            append("scene", asset, first, repeat_end, occurrence=occurrence)
            append("artistStay", asset, repeat_first, repeat_end, occurrence=occurrence)
            first = repeat_end
        append("scene", asset, first, end, occurrence=occurrence)
    append_join(path[-1])
    silence = edits["finalSilenceFrames"]
    if type(silence) is not int or not 0 <= silence <= MAX_WAV_FRAMES:      # A large route has no
        raise Refusal(f"finalSilenceFrames is a whole number of frames from 0 to {MAX_WAV_FRAMES}, "  # total cap
                      f"not {silence!r}")
    append("authoredSilence", None, 0, silence)
    return {"frames": total, "pcmSha256": digest.hexdigest(), "events": events}


def stay_ahead(manifest, start):
    """Whether a route that starts at this scene still plays the Stay's occurrence ."""
    rows = manifest["song"]["arrangement"]
    scenes = [row["scene"] for row in rows]
    occurrence = manifest["edits"]["artistStay"]["occurrenceId"]
    return start in scenes and occurrence in [row["instance"] for row in rows[scenes.index(start):]]


@refusing
def inspect(path, starts=()):
    with open_input(path) as source:
        size = os.fstat(source.fileno()).st_size

        def read(offset, length):
            source.seek(offset)
            return source.read(length)
        SONG_VERSION.set(learn_version(read, size))     # The version first, before any layout rule
        if size > EXPERIMENTAL_LOCAL.archive_bytes and not lists_large(source, size):     # No cap there
            raise UncodedRefusal("archive exceeds the experimental local bound")
        digest = sha256()
        for block in blocks(source, 0, size):
            digest.update(block)
        manifest, locations = read_plan(source, size)
        trim_shape(manifest, locations)
        routes = {"handsOff": route(source, manifest, locations, False),
                  "stay": route(source, manifest, locations, True)}
        begins = {scene: route(source, manifest, locations, False, start=scene) for scene in starts}
        stays = {scene: route(source, manifest, locations, True, start=scene) for scene in starts
                 if stay_ahead(manifest, scene)}
    receipt = {"archiveSha256": digest.hexdigest(), "generation": manifest["edits"]["savedGeneration"],
               "sampleRateHz": RATE, "channels": 2, "routes": routes}
    if starts:
        receipt["starts"] = begins
        receipt["startsWithStay"] = stays
    return receipt


SELF_SEAM_FRAMES = 480    # The packager's default join length, mix_tail_head's plain fade


def self_seam(pcm):
    """How a scene meets itself where an
    endless order wraps onto the scene it starts with (A, B, A, then A again). Readers derive it from the scene's own
    PCM16, so no format field stores it.
    - The jump is the largest step, over both channels, from the scene's last frame to its first. The largest inner
      step is the largest step between neighbouring frames inside the scene.
    - When the jump exceeds the largest inner step, the seam gets the packager's default 480-frame fade, exactly as
      an ordinary default join from the scene to itself: the scene's last 480 frames and its first 480 frames are
      trimmed and replaced by package_folder.mix_tail_head(scene, scene, 480).
    - Otherwise the loop is clean and stays literal, byte for byte: the last frame, then the first, nothing trimmed.
    The flag is reported either way. Returns the decision, the trims as a treatment would give them and the seam's
    join PCM (empty when literal)."""
    from package_folder import mix_tail_head
    frames = len(pcm) // STRIDE
    if len(pcm) % STRIDE or frames < 2 * SELF_SEAM_FRAMES:
        raise Refusal(f"a self-seam needs a stereo PCM16 scene of at least {2 * SELF_SEAM_FRAMES} frames")
    samples = array("h", pcm)
    if sys.byteorder != "little":
        samples.byteswap()
    inner = 0
    for channel in (0, 1):
        lane = samples[channel::2]
        inner = max(inner, max(abs(b - a) for a, b in zip(lane, lane[1:])))
    jump = max(abs(samples[channel] - samples[len(samples) - 2 + channel]) for channel in (0, 1))
    fade = jump > inner
    report = {"jump": jump, "largestInnerStep": inner, "flag": fade,
              "seam": "default-fade" if fade else "literal"}
    if fade:
        report.update(sourceTrim=[frames - SELF_SEAM_FRAMES, frames], destinationTrim=[0, SELF_SEAM_FRAMES])
        return report, mix_tail_head(pcm, pcm, SELF_SEAM_FRAMES)
    report.update(sourceTrim=[frames, frames], destinationTrim=[0, 0])
    return report, b""


def scene_pcm(path, scene):
    """A scene's PCM16 from a checked archive (version 2 WAV or version 3 FLAC), for --self-seam."""
    inspect(path)                       # every check first
    with ZipFile(path) as archive:
        manifest = json.loads(archive.read("manifest.json"))
        scenes = manifest["song"]["scenes"]
        if scene not in scenes:
            raise Refusal(f"scene {scene!r} is not in this song ({', '.join(sorted(scenes))})")
        pin = manifest["assets"][scenes[scene]["asset"]]
        data = archive.read(pin["path"])
    if pin.get("codec") == "flac":
        return decode(data)
    return data[44:]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path, help="a .sasplay file")
    parser.add_argument("--starts", default="", help="comma-separated scene ids to start at, such as b,c")
    parser.add_argument("--self-seam", metavar="SCENE",
                        help="how SCENE meets itself in an endless loop (literal or the default fade)")
    args = parser.parse_args()
    if args.self_seam:
        try:
            report, seam = self_seam(scene_pcm(args.archive, args.self_seam))
        except (OSError, Refusal) as error:
            print(json.dumps({"issues": [str(error)]}, indent=2))
            return 2
        print(json.dumps(dict(report, scene=args.self_seam, seamFrames=len(seam) // STRIDE,
                              seamSha256=sha256(seam).hexdigest()), indent=2))
        return 0
    starts = [scene for scene in args.starts.split(",") if scene]
    if len(set(starts)) != len(starts):
        parser.error("name each start scene once")
    try:
        receipt = inspect(args.archive, starts)
    except (OSError, Refusal) as error:
        print(json.dumps({"issues": [str(error)]}, indent=2))
        return 2
    print(json.dumps(receipt, indent=2))
    return 0


if __name__ == "__main__":
    from lf_output import lf_stdout
    lf_stdout()
    raise SystemExit(main())
