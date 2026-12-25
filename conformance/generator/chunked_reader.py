"""The chunked progressive reference for large songs (large-archive-v1). A reference, not a player.

Usage: python3 -EB chunked_reader.py ARCHIVE|http://127.0.0.1:12NNN/NAME [--steps N] [--order a,b,...]

It reads a large-archive-v1 song the way a player on a network does, by ranged reads, and plays an endless route
from it chunk by chunk:
1. The 22-byte end record, then the central directory (at most 32 KiB), then manifest.json (at most 2 MiB). The
   format gate runs on the manifest before anything else is judged, so a reader without a feature says
   UNKNOWN_REQUIRED_FEATURE. Every chunk table is checked (CHUNK_TABLE_INVALID) before any audio is read.
2. The route's members, chunk by chunk, each chunk verified against its sha256 before a byte of it is decoded
   (CHUNK_HASH_MISMATCH otherwise). A trim or a Stay starts at the chunk whose firstSample holds it. A running
   sha256 of each member is judged against the member's pin at the end of its first pass: the chunks the route
   skips are read once for the hash alone. A mismatch is MEMBER_HASH_MISMATCH: the member, every chunk of it already
   verified, plays to its end, then playback stops.
   Play starts once the entrance and the first scene's first chunk are verified.
3. provenance.json, last, after play has started; its sha256 and records are checked then.

Memory: at most four verified chunks may be held (the guard refuses a fifth); this reader holds one at a time, plus the
first scene chunk fetched ahead at the start, the decoded PCM of the chunk in hand, and a 2 s ring of decoded audio. The receipt gives the
peak held bytes it measured and the bytes read before the first audio, with the time those bytes take at 5, 10 and
25 Mbit/s.

The step digests and the chain are endless_route.py's, so the two references agree on every song.

An http:// URL on loopback reads through http_source.py: ranged GETs, retried by progressive_reader.py's
transfer rule. The receipt's `reads` and `readsSha256` (the reader's ranges in order) are the same as from the file.
"""

import argparse
from collections import deque
from hashlib import sha256
from itertools import chain as joined
import json
from pathlib import Path
from struct import unpack_from
import sys
from zlib import crc32

from flac_codec import FlacError, decode_frames, streaminfo
from stream_reference import (FormatRefusal, LOCAL_HEADER_BYTES, SELF_SEAM_FRAMES, SONG_PEEK, UncodedRefusal, ZIP_EOCD_BYTES, binding_check,
                              entry_point, format_gate, trim_shape)
from wav_folder import MAX_WAV_FRAMES, RATE, STRIDE, Refusal

CENTRAL_HEADER_BYTES = 46
RING_FRAMES = 2 * RATE                   # 2 s of decoded audio for each of the two members around a join
HELD_CHUNKS = 4
LINKS_MBIT = (5, 10, 25)


class FileSource:
    """Ranged reads from a local file, counting the bytes a network would carry."""

    def __init__(self, path):
        self.handle = open(path, "rb")
        self.handle.seek(0, 2)
        self.length = self.handle.tell()
        self.read_bytes, self.retried, self.reads = 0, 0, []

    def size(self):
        return self.length

    def read(self, offset, length):
        self.reads.append((offset, length))
        self.handle.seek(offset)
        data = self.handle.read(length)
        if len(data) != length:
            raise Refusal(f"the file ends before byte {offset + length}")
        self.read_bytes += length
        return data

    def close(self):
        self.handle.close()


class Held:
    """Verified chunk bytes not yet released, and decoded ring frames; tracks the peak of their sum."""

    def __init__(self):
        self.chunks, self.ring, self.decoded, self.peak, self.peak_chunks = {}, 0, 0, 0, 0

    def note(self):
        self.peak = max(self.peak, sum(self.chunks.values()) + self.ring * STRIDE + self.decoded)
        self.peak_chunks = max(self.peak_chunks, len(self.chunks))
        if len(self.chunks) > HELD_CHUNKS:
            raise Refusal(f"the reader held {len(self.chunks)} chunks, more than {HELD_CHUNKS}")


def faulting(function):
    """The chunked reader's entry points never end in a traceback. A refusal passes through, a
    FlacError becomes its coded refusal, and any other exception is READER_FAULT: a defect in this reader (a check
    missing for some damage), never a verdict on the song. Tests and sweeps count every READER_FAULT as a failure."""
    def unexpected(error):
        return FormatRefusal("READER_FAULT", f"chunked_reader.py failed on this archive ({type(error).__name__}: "
                                             f"{error}); the song was not played")
    return entry_point(function, unexpected)    # A plain refusal of damage is ARCHIVE_MALFORMED


def shape_issue(manifest):
    """Why the fields this reader dereferences don't have the shape a large song gives them, or None. The
    reference refuses the same manifests as malformed; this keeps every one a plain refusal here, never a fault."""
    song, edits, assets = manifest.get("song"), manifest.get("edits"), manifest["assets"]
    is_list = lambda value: type(value) is list
    is_dict = lambda value: type(value) is dict
    whole = lambda value: type(value) is int
    pinned = lambda value: type(value) is str and value in assets
    if not is_dict(song) or not is_dict(song.get("scenes")) or not is_list(song.get("arrangement")) \
            or not song["arrangement"]:
        return "song is an object with scenes (an object) and an arrangement (a list of at least one row)"
    for scene, row in song["scenes"].items():
        if not is_dict(row) or not pinned(row.get("asset")):
            return f"song.scenes.{scene} names one of the assets"
    for row in song["arrangement"]:
        if not is_dict(row) or type(row.get("scene")) is not str or row["scene"] not in song["scenes"]:
            return "each arrangement row names one of the song's scenes"
    if not is_dict(edits) or not is_list(edits.get("treatments")) or not is_dict(edits.get("artistStay")) \
            or not is_list(edits.get("repeatRegions")):
        return "edits is an object with treatments and repeatRegions (lists) and artistStay (an object)"
    for row in edits["treatments"]:
        ends = (row.get("from"), row.get("to")) if is_dict(row) else (None, None)
        if (not all(is_dict(end) and (end.get("kind") == "silence" or (end.get("kind") == "scene" and type(
                end.get("sceneId")) is str and end["sceneId"] in song["scenes"])) for end in ends)
                or not pinned(row.get("overlapAsset"))
                or not all(is_list(row.get(key)) and len(row[key]) == 2 and all(whole(value) for value in row[key])
                           for key in ("sourceTrim", "destinationTrim"))):
            return "each treatment joins two ends (a scene of the song, or silence) with its overlapAsset and two " \
                   "whole-number trims"
    silence = edits.get("finalSilenceFrames")
    if not whole(silence) or not 0 <= silence <= MAX_WAV_FRAMES:   # the reference's rule; this reader plays no tail
        return f"edits.finalSilenceFrames is a whole number of frames from 0 to {MAX_WAV_FRAMES}"
    for row in (edits["artistStay"], *edits["repeatRegions"]):
        if not is_dict(row):
            return "artistStay and each repeat region are objects"
    return None


class ChunkedReader:
    def __init__(self, source):
        self.source, self.held = source, Held()
        self.first_audio, self.prefetched = None, {}
        self.seams = {}                          # kit 3: scene -> (decision, seam audio), once a route needs it
        self.running, self.whole, self.heard = {}, set(), 0     # heard: frames the output has taken # each member's running sha256, and the members it passed
        self.open()

    @faulting
    def open(self):
        from large_archive import (LARGE, MAX_AUDIO_MEMBERS, MAX_LARGE_DIRECTORY, MAX_LARGE_MANIFEST,
                                   MIN_LARGE_MEMBERS, chunk_issue)
        from stream_reference import limits_gate, member_count_gate, stored_gate
        size = self.source.size()
        SONG_PEEK.set((self.source.read, size))           # The version, whenever it can be reached
        stored_gate(size)                                 # kit 3: over the player's stored-bytes limit, first
        if size < ZIP_EOCD_BYTES:
            raise Refusal("truncated stored ZIP directory")
        tail = self.source.read(size - ZIP_EOCD_BYTES, ZIP_EOCD_BYTES)
        signature, disk, central_disk, here, count, central_bytes, central_start, comment = unpack_from(
            "<4s4H2IH", tail)
        if ((signature, disk, central_disk, comment) != (b"PK\x05\x06", 0, 0, 0) or here != count
                or not MIN_LARGE_MEMBERS <= count <= MAX_AUDIO_MEMBERS + 2 or not 0 < central_bytes <= MAX_LARGE_DIRECTORY
                or central_start + central_bytes != size - ZIP_EOCD_BYTES):
            member_count_gate(signature, disk, central_disk, here, count, central_bytes, central_start, comment, size)
            raise Refusal("expected a bounded stored ZIP directory")
        directory = self.source.read(central_start, central_bytes)
        entries, at = {}, 0
        while at < len(directory):
            if directory[at:at + 4] != b"PK\x01\x02":
                raise Refusal("expected a stored ZIP central directory")
            (_, _, _, flags, method, _, _, crc, compressed, plain, names, extra, notes, _, _, _,
             offset) = unpack_from("<4s6H3I5H2I", directory, at)
            try:                                 # A damaged name byte is damage, not a fault
                name = directory[at + CENTRAL_HEADER_BYTES:at + CENTRAL_HEADER_BYTES + names].decode("ascii")
            except UnicodeDecodeError:
                raise Refusal("a stored ZIP member name is not ASCII") from None
            if flags or method or compressed != plain or extra or notes or name in entries:
                raise Refusal("expected stored, unflagged, uniquely named ZIP members")
            entries[name] = {"crc": crc, "size": plain, "offset": offset, "name": name}
            at += CENTRAL_HEADER_BYTES + names
        if len(entries) != count or "manifest.json" not in entries:
            raise Refusal("expected a stored ZIP directory holding manifest.json")
        self.entries = entries
        pin = entries["manifest.json"]
        if pin["size"] > MAX_LARGE_MANIFEST:
            raise Refusal(f"manifest exceeds {MAX_LARGE_MANIFEST} bytes")
        raw = self.member_bytes("manifest.json", 0, pin["size"])
        if crc32(raw) != pin["crc"]:
            raise Refusal("stored manifest CRC differs")
        try:                                     # Not UTF-8 or not JSON is damage, not a fault
            manifest = json.loads(raw.decode("utf-8"))
        except ValueError as error:              # UnicodeDecodeError and JSONDecodeError are both ValueErrors
            raise Refusal(f"manifest.json is not JSON in UTF-8 ({type(error).__name__}: {error})") from None
        format_gate(manifest)                     # the gate first: a reader without a feature says so
        limits_gate(manifest, {name: row["size"] for name, row in entries.items()})        # kit 3
        if LARGE not in manifest["requiredFeatures"]:
            assets = manifest.get("assets")
            if type(assets) is dict and any(type(pin) is dict and "chunks" in pin for pin in assets.values()):
                # Chunk tables without the feature are a damaged large song, as the reference says
                raise Refusal("the manifest has chunk tables but does not require large-archive-v1")
            raise UncodedRefusal("chunked reading is for large-archive-v1 songs; read this one with progressive_reader.py")
        if manifest.get("sampleRateHz") != RATE:
            raise Refusal(f"the manifest says sampleRateHz {manifest.get('sampleRateHz')!r}, not {RATE}")
        self.manifest_ready = self.source.read_bytes
        from stream_reference import member_rules, provenance_reference
        referenced = {"manifest.json"} | ({provenance_reference(manifest)["path"]} if "provenance" in manifest
                                          else set())        # Shaped as the reference shapes it
        if type(manifest.get("assets")) is not dict or not manifest["assets"]:      # Shaped before use
            raise Refusal("the manifest's assets are an object of pins")
        for asset, pin in manifest["assets"].items():
            if (type(pin) is not dict or type(pin.get("path")) is not str or type(pin.get("sha256")) is not str
                    or type(pin.get("frames")) is not int or pin["frames"] < 1):
                raise Refusal(f"{asset}: a pin gives its path and sha256 as text and its frames as a whole number")
            member_rules(asset, pin, manifest["proposalVersion"], True)   # Codec, provenance on a pin
            member = entries.get(pin["path"])
            if member is None or pin.get("codec") != "flac":
                raise Refusal(f"{asset}: its member is missing or not FLAC")
            issue = chunk_issue(pin, member["size"])
            if issue:
                raise FormatRefusal("CHUNK_TABLE_INVALID", f"{asset}: {issue}")
            referenced.add(pin["path"])
        if "provenance" in manifest and provenance_reference(manifest)["path"] not in entries:
            raise FormatRefusal("PROVENANCE_INVALID", "the manifest's provenance names provenance.json, its sha256 "
                                                      "and its bytes")
        if referenced != set(entries):
            raise Refusal("unreferenced stored members")
        issue = shape_issue(manifest)
        if issue:
            raise Refusal(f"the manifest is malformed: {issue}")
        self.manifest = manifest
        try:
            trim_shape(manifest, {asset: (0, pin["frames"]) for asset, pin in manifest["assets"].items()})
        except Refusal:
            self.profile_first_chunks()          # A wrong frame count is the reference's code first
            raise
        binding_check(manifest)
        self.manifest = manifest
        self.scenes = {scene: row["asset"] for scene, row in manifest["song"]["scenes"].items()}
        name = lambda end: "silence" if end["kind"] == "silence" else end["sceneId"]
        self.joins = {(name(row["from"]), name(row["to"])): row for row in manifest["edits"]["treatments"]}
        self.offsets = {}

    def profile_first_chunks(self):
        """On a trim refusal only, each member's verified chunk 0 against the reference's profile, so a pin
        whose `frames` disagrees with its STREAMINFO is FLAC_MEMBER_INVALID here too (the reference checks members
        before trims). Nothing here plays; each chunk is released at once."""
        for asset, pin in self.manifest["assets"].items():
            data = self.chunk(asset, 0)
            del self.held.chunks[(asset, 0)]
            try:
                info, _, blocks = streaminfo(data)
            except FlacError as error:
                raise FormatRefusal(error.code, f"{asset}: {str(error).split(': ', 1)[-1]}") from None
            if blocks != 1 or info["frames"] != pin["frames"] or (info["rate"], info["channels"], info["bits"]) != (
                    RATE, 2, 16):
                raise FormatRefusal("FLAC_MEMBER_INVALID", f"{asset}: STREAMINFO says {info['frames']} frames of "
                                                           f"{info['rate']} Hz, {info['channels']} channels, "
                                                           f"{info['bits']} bits with {blocks} metadata blocks; "
                                                           f"the profile is {pin['frames']} frames of 48 kHz "
                                                           "stereo 16-bit with STREAMINFO only")

    def member_bytes(self, path, first, count):
        """`count` bytes from `first` inside a member's data; its local header is checked the first time."""
        entry = self.entries[path]
        if "data" not in entry:
            header = self.source.read(entry["offset"], LOCAL_HEADER_BYTES + len(path))
            signature, _, flags, method, _, _, crc, compressed, plain, names, extra = unpack_from(
                "<4s5H3I2H", header)
            if ((signature, flags, method, crc, compressed, plain, names, extra) != (
                    b"PK\x03\x04", 0, 0, entry["crc"], entry["size"], entry["size"], len(path), 0)
                    or header[LOCAL_HEADER_BYTES:] != path.encode("ascii")):
                raise Refusal("stored ZIP range or local/central header mismatch")
            entry["data"] = entry["offset"] + LOCAL_HEADER_BYTES + len(path)
        if first + count > entry["size"]:
            raise Refusal(f"{path}: a read runs past the member")
        return self.source.read(entry["data"] + first, count)

    def chunk(self, asset, index):
        """Chunk `index` of `asset`, verified before it is used, and held until released."""
        if (asset, index) in self.prefetched:           # fetched ahead, already verified and held
            return self.prefetched.pop((asset, index))
        pin = self.manifest["assets"][asset]
        table = pin["chunks"]
        first = sum(entry[2] for entry in table[:index])
        data = self.member_bytes(pin["path"], first, table[index][2])
        if sha256(data).hexdigest() != table[index][0]:
            raise FormatRefusal("CHUNK_HASH_MISMATCH", f"{asset} chunk {index} arrived but does not match its "
                                                       "sha256; it was not used")
        self.held.chunks[(asset, index)] = len(data)
        self.held.note()
        return data

    def running_hash(self, asset, index, data):
        """The member's whole sha256, kept as it streams. Chunks reach it in order:
        hash_through reads any the route skips first, and a member is passed once (a slip could only refuse)."""
        if asset not in self.whole:
            running = self.running.setdefault(asset, [sha256(), 0])
            running[0].update(data)
            running[1] = index + 1

    def hash_through(self, asset, end):
        """Chunks [next, end) of `asset` that the route doesn't play (before a trim's start, after its end), read for
        the running hash only: each is verified against its own sha256, fed in order, and dropped. Once, per member."""
        if asset in self.whole:
            return
        for index in range(self.running.setdefault(asset, [sha256(), 0])[1], end):
            self.running_hash(asset, index, self.chunk(asset, index))
            del self.held.chunks[(asset, index)]

    def whole_member(self, asset):
        """At the member's end: every chunk matched its own sha256; the whole member must match its pin as well."""
        if asset in self.whole:
            return
        pin = self.manifest["assets"][asset]
        self.hash_through(asset, len(pin["chunks"]))
        if self.running.pop(asset)[0].hexdigest() != pin["sha256"]:
            raise FormatRefusal("MEMBER_HASH_MISMATCH", f"{asset} ({pin['path']}): every chunk matches its sha256, "
                                                        "but the whole member does not match its pinned sha256; it "
                                                        "played to its end, and playback stops there")
        self.whole.add(asset)

    def frames(self, asset, first, end):
        """Decoded PCM16 of frames [first, end) of `asset`, in pieces, chunk by chunk. At the end of the frames the
        whole member is judged against its pin, the chunks it skipped read for the hash only."""
        table = self.manifest["assets"][asset]["chunks"]
        index = max(i for i, entry in enumerate(table) if entry[1] <= first) if first < end else len(table)
        self.hash_through(asset, index)
        while index < len(table) and table[index][1] < end:
            data = self.chunk(asset, index)
            self.running_hash(asset, index, data)
            pin = self.manifest["assets"][asset]
            base = table[index][1]
            try:
                start = 0
                if index == 0:                          # the reference's profile (stream_reference.flac_pcm)
                    info, start, blocks = streaminfo(data)
                    if blocks != 1 or info["frames"] != pin["frames"] or (
                            info["rate"], info["channels"], info["bits"]) != (RATE, 2, 16):
                        raise FlacError("FLAC_MEMBER_INVALID", f"STREAMINFO says {info['frames']} frames of "
                                                               f"{info['rate']} Hz, {info['channels']} channels, "
                                                               f"{info['bits']} bits with {blocks} metadata blocks; "
                                                               f"the profile is {pin['frames']} frames of 48 kHz "
                                                               "stereo 16-bit with STREAMINFO only")
                span = (table[index + 1][1] if index + 1 < len(table) else pin["frames"]) - base
                pcm, count, _ = decode_frames(data, start, base, span)    # Each frame's own number
                if index + 1 == len(table) and base + count != pin["frames"]:
                    raise FlacError("FLAC_DECODE_MISMATCH", f"the last chunk ends at frame {base + count}, but the "
                                                            f"member has {pin['frames']} frames")
            except FlacError as error:
                if error.code == "CHUNK_TABLE_INVALID" and str(error).endswith("no frame starts here"):
                    raise FormatRefusal("CHUNK_TABLE_INVALID", f"{asset} chunk {index} does not start on the frame "
                                                               f"holding sample {base}") from None
                if "ends early" in str(error) and index + 1 < len(table):   # The next chunk starts mid-frame
                    raise FormatRefusal("CHUNK_TABLE_INVALID", f"{asset} chunk {index + 1} does not start on the "
                                                               f"frame holding sample {table[index + 1][1]}") from None
                raise FormatRefusal(error.code, f"{asset} chunk {index}: {str(error).split(': ', 1)[1]}") from None
            self.held.decoded = len(pcm)               # the chunk's decoded PCM, until its slice is in the ring
            self.held.note()
            low, high = max(first, base), min(end, base + count)
            if (index + 1 < len(table) and table[index + 1][1] != base + count) or base + count > \
                    self.manifest["assets"][asset]["frames"]:
                raise FormatRefusal("CHUNK_TABLE_INVALID", f"{asset} chunk {index} decodes to {count} frames, "
                                                           "which its neighbour's firstSample does not follow")
            del self.held.chunks[(asset, index)]
            piece = bytes(pcm[(low - base) * STRIDE:(high - base) * STRIDE]) if low < high else None
            self.held.decoded = 0
            del pcm
            if piece is not None:
                yield piece
            index += 1
        self.whole_member(asset)

    def play(self, pieces, digest):
        """Through the 2 s ring into `digest`: the ring fills to 2 s, then the output takes 10 ms blocks."""
        ring = deque()
        try:
            for piece in pieces:
                ring.append(piece)
                self.held.ring += len(piece) // STRIDE
                self.held.note()
                while self.held.ring >= RING_FRAMES:
                    out = ring.popleft()
                    self.held.ring -= len(out) // STRIDE
                    self.heard += len(out) // STRIDE
                    digest.update(out)
        except FormatRefusal as refusal:    # A member whose whole hash fails at its end plays to that end
            if refusal.code == "MEMBER_HASH_MISMATCH":
                while ring:
                    out = ring.popleft()
                    self.heard += len(out) // STRIDE
                    digest.update(out)
                self.held.ring = 0
            raise
        while ring:
            out = ring.popleft()
            self.held.ring -= len(out) // STRIDE
            self.heard += len(out) // STRIDE
            digest.update(out)

    def seam(self, scene):
        """Kit 3: how a scene meets itself where the order comes back to it (stream_reference.self_seam).
        The rule compares the jump at the seam with the scene's largest inner step, so the whole scene is decoded
        once for it. A one-scene song's endless route is nothing but this seam."""
        if scene not in self.seams:
            from stream_reference import self_seam
            asset = self.scenes[scene]
            self.seams[scene] = self_seam(b"".join(self.frames(asset, 0, self.manifest["assets"][asset]["frames"])))
        return self.seams[scene]

    def join(self, source, target):
        """The trims of the join from `source` to `target`, and a call that gives its audio in pieces."""
        if source == target:
            report, audio = self.seam(source)
            return report, lambda: iter([audio] if audio else [])
        row = self.joins.get((source, target))
        if row is None:                                  # A route may need a join the song lacks
            raise Refusal(f"the song has no treatment from {source} to {target}")
        name = row["overlapAsset"]
        return row, lambda: self.frames(name, 0, self.manifest["assets"][name]["frames"])

    @faulting
    def route(self, steps, order=None, stop=False):
        """endless_route.py's route: step 1 starts with the entrance, played once; the order then loops
        scene to scene; with `stop`, the last step ends at its exit, and the exit's audio is one more row."""
        order = list(order or (row["scene"] for row in self.manifest["song"]["arrangement"]))
        if not 1 <= steps <= 100_000:
            raise UncodedRefusal("give 1 to 100000 steps")
        names = (order[index % len(order)] for index in range(steps + 1))
        before, scene, chain, rows = "silence", next(names), "", []
        for number in range(1, steps + 1):
            after = "silence" if stop and number == steps else next(names)
            into, join_audio = self.join(before, scene)
            start = into["destinationTrim"][1]
            digest = sha256()
            pieces = join_audio()
            if number == 1:
                # play starts once the entrance's first chunk and the scene's first chunk are both verified
                head = next(pieces)
                asset = self.scenes[scene]
                table = self.manifest["assets"][asset]["chunks"]
                index = max(i for i, entry in enumerate(table) if entry[1] <= start)
                self.prefetched[(asset, index)] = self.chunk(asset, index)
                self.first_audio = self.source.read_bytes
                pieces = joined([head], pieces)
            self.play(pieces, digest)
            if scene == after and scene not in self.seams:
                # The scene meets itself next. Whether its last frames are trimmed for a fade is known only from
                # the whole scene, so everything before them plays first: the first audio does not wait for it.
                total = self.manifest["assets"][self.scenes[scene]]["frames"]
                safe = max(start, total - SELF_SEAM_FRAMES)
                self.play(self.frames(self.scenes[scene], start, safe), digest)
                start = safe
            end = self.join(scene, after)[0]["sourceTrim"][0]
            self.play(self.frames(self.scenes[scene], start, end), digest)
            chain = sha256((chain + digest.hexdigest()).encode()).hexdigest()
            rows.append({"step": number, "scene": scene, "joinFrom": before, "pcmSha256": digest.hexdigest(),
                         "chain": chain})
            before, scene = scene, after
        if stop:
            digest = sha256()
            self.play(self.join(before, "silence")[1](), digest)
            chain = sha256((chain + digest.hexdigest()).encode()).hexdigest()
            rows.append({"step": "exit", "scene": "silence", "joinFrom": before, "pcmSha256": digest.hexdigest(),
                         "chain": chain})
        return rows

    @faulting
    def provenance(self):
        """After play: provenance.json, its sha256 and its records."""
        reference = self.manifest.get("provenance")
        if reference is None:
            return None
        from large_archive import MAX_PROVENANCE_BYTES
        from stream_reference import provenance_records, provenance_reference
        reference = provenance_reference(self.manifest)          # Shaped before it is used
        entry = self.entries[reference["path"]]
        if entry["size"] != reference["bytes"] or entry["size"] > MAX_PROVENANCE_BYTES:
            raise FormatRefusal("PROVENANCE_INVALID", "provenance.json is not the size the manifest says")
        data = self.member_bytes(reference["path"], 0, entry["size"])
        if sha256(data).hexdigest() != reference["sha256"]:
            raise FormatRefusal("PROVENANCE_INVALID", "provenance.json does not match its sha256")
        return provenance_records(data, self.manifest)          # The reference's own checks


def open_source(where, timeout=None, sleep=None):
    """A local path, or an http:// URL on loopback ."""
    if str(where).startswith("http://") or "://" in str(where):
        from http_source import TIMEOUT, HttpSource, Retrying
        return Retrying(HttpSource(str(where), timeout or TIMEOUT), **({"sleep": sleep} if sleep else {}))
    return FileSource(where)


@faulting
def measure(path, steps, order=None, *, stop=False, timeout=None, sleep=None):
    from http_source import reads_digest
    source = open_source(path, timeout, sleep)
    try:
        reader = ChunkedReader(source)
        rows = reader.route(steps, order, stop)
        before = source.read_bytes
        records = reader.provenance()
        first = reader.first_audio
        return {"archiveBytes": source.size(), "manifestReadyAtByte": reader.manifest_ready,
                "firstAudioAtByte": first,
                "firstAudioSeconds": {f"{rate}Mbit": round(first * 8 / (rate * 1e6), 2) for rate in LINKS_MBIT},
                "peakHeldBytes": reader.held.peak, "peakHeldChunks": reader.held.peak_chunks,
                "provenanceRecords": records, "provenanceReadAfterByte": before if records is not None else None,
                "steps": steps, "stopped": stop, "chain": rows[-1]["chain"], "reads": len(source.reads),
                "readsSha256": reads_digest(source.reads), "retried": source.retried, "route": rows}
    finally:
        source.close()


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("archive", help="a .sasplay file that lists large-archive-v1")
    parser.add_argument("--steps", type=int, default=3, help="how many scenes to go through (default %(default)s)")
    parser.add_argument("--order", help="an order to loop instead of the arrangement, such as a,b,a")
    parser.add_argument("--stop", action="store_true", help="the listener stops during the last step: its exit plays")
    args = parser.parse_args(argv)
    try:
        report = measure(args.archive, args.steps, args.order.split(",") if args.order else None, stop=args.stop)
    except (OSError, ValueError, KeyError, Refusal) as error:
        print(json.dumps({"status": "refused", "problem": f"{type(error).__name__}: {error}"}, indent=2))
        return 2
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    from lf_output import lf_stdout
    lf_stdout()
    raise SystemExit(main())
