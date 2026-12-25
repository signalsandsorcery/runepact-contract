"""The progressive reference reader: the only way players read a .sasplay, for every song.

Usage: python3 -EB progressive_reader.py ARCHIVE [--starts b,c] [--chunk BYTES] [--simulate PLAN]

It reads the archive the way a player on a slow or flaky network does: by ranged reads, never needing the whole file
before audio.
1. The tail first: the 22-byte end record, then the central directory it points to (one or two small ranged reads).
   Every structural rule of the 16-member stored ZIP profile is checked there, before any audio arrives.
2. Then the file front to back, from byte 0, in chunks. Each local header is checked against the central directory
   as it arrives, the manifest is read and checked as soon as it is complete (sample rate, every asset pinned to a
   member, trim shapes), and each audio member is verified on its own the moment its last byte arrives:
   its WAV header, its CRC-32 and the manifest's sha256. A verified member is ready to play; the receipt
   says at which byte of the file each one became ready, and when the first audio (the hands-off route's entrance)
   could start.
3. At the end, the whole-file sha256 and every route, exactly as stream_reference.py computes them: a test checks the
   two readers agree on every archive.

Networks: a read may return fewer bytes than asked (it continues from there), stall (a TimeoutError or
ConnectionError: retried from the same byte, up to --retries times with a doubling wait), or end early (no bytes where
the file should go on: retried the same way, then refused as truncated). A member is never used before all of its
bytes have arrived and matched its hash, so a stall or cut mid-member never plays a partial member. Refusals that come
from the transfer carry a code: NETWORK_STALLED, ARCHIVE_TRUNCATED, MEMBER_HASH_MISMATCH; the receipt of a refusal
still lists the members that were verified before it, which a player may already have played.

Authenticity is anchored by the delivery channel later; this reader checks integrity, member by member.

--simulate (for checking a player's behaviour without a network) wraps the local file in a scripted flaky source,
for example "partial=65536,stall@1000000x3,truncate@5000000": every read returns at most 65,536 bytes, the read at
byte 1,000,000 stalls three times before it answers, and the file ends at byte 5,000,000.
"""

import argparse
from hashlib import sha256
from io import BytesIO
import json
import os
from pathlib import Path
from struct import error as struct_error, pack, unpack_from
import sys
import time
from zlib import crc32

from package_folder import EXPERIMENTAL_LOCAL, MAX_MANIFEST_BYTES
from stream_reference import (LOCAL_HEADER_BYTES, SONG_PEEK, UncodedRefusal, refusing, MAX_DIRECTORY_BYTES, WAV_HEADER_BYTES, ZIP_EOCD_BYTES,
                              binding_check, flac_pcm, format_gate, limits_gate, member_count_gate, member_rules, route,
                              stay_ahead, stored_gate, trim_shape)
from wav_folder import MAX_WAV_FRAMES, RATE, STRIDE, Refusal

CENTRAL_HEADER_BYTES = 46
CHUNK = 256 * 1024
RETRIES = 5


class TransferRefusal(Refusal):
    """A refusal caused by the transfer. `code` is stable; the message starts with it."""

    def __init__(self, code, message):
        super().__init__(f"{code}: {message}")
        self.code = code


class FileSource:
    """Ranged reads from a local file: the network-free source."""

    def __init__(self, path):
        self.path = Path(path)

    def size(self):
        return os.stat(self.path).st_size

    def read(self, offset, length):
        with open(self.path, "rb") as handle:
            handle.seek(offset)
            return handle.read(length)


class FlakySource:
    """A scripted flaky network over bytes: short reads, stalls at given offsets, and a transfer that stops early.
    `truncate` stops the front-to-back transfer at that byte; the tail (central directory and end record), read
    first by its own ranged read, still arrives unless `truncate` falls inside it."""

    def __init__(self, body, partial=None, stalls=None, truncate=None, flips=()):
        self.body, self.partial, self.stalls = bytes(body), partial, dict(stalls or {})
        self.truncate = len(self.body) if truncate is None else truncate
        central_start = int.from_bytes(self.body[-6:-2], "little") if len(self.body) >= 22 else 0
        self.tail_from = max(central_start, self.truncate)
        for offset in flips:            # a corrupted byte on the wire
            self.body = self.body[:offset] + bytes([self.body[offset] ^ 0xFF]) + self.body[offset + 1:]
        self.reads = 0

    def size(self):
        return len(self.body)           # the server announces the whole size, even if it ends early

    def read(self, offset, length):
        self.reads += 1
        if self.stalls.get(offset, 0) > 0:
            self.stalls[offset] -= 1
            raise TimeoutError(f"stalled at byte {offset}")
        if self.partial:
            length = min(length, self.partial)
        if self.truncate <= offset < self.tail_from:
            return b""
        stop = offset + length if offset >= self.tail_from else min(offset + length, self.truncate)
        return self.body[offset:stop]


def simulated(path, plan):
    options = {"partial": None, "stalls": {}, "truncate": None}
    for item in filter(None, plan.split(",")):
        if item.startswith("partial="):
            options["partial"] = int(item.split("=")[1])
        elif item.startswith("stall@"):
            offset, _, times = item[6:].partition("x")
            options["stalls"][int(offset)] = int(times or 1)
        elif item.startswith("truncate@"):
            options["truncate"] = int(item[9:])
        else:
            raise UncodedRefusal(f"--simulate: unknown step {item!r}; use partial=N, stall@OFFSETxTIMES or "
                                 "truncate@OFFSET")
    return FlakySource(Path(path).read_bytes(), **options)


class Reader:
    def __init__(self, source, chunk=CHUNK, retries=RETRIES, sleep=time.sleep):
        self.source, self.chunk, self.retries, self.sleep = source, chunk, retries, sleep
        self.retried, self.ready, self.where = 0, [], "the end record"

    def fetch(self, offset, length):
        """Exactly `length` bytes from `offset`, through short reads, stalls and early ends (retried)."""
        data, attempts = bytearray(), 0
        while len(data) < length:
            at = offset + len(data)
            try:
                piece = self.source.read(at, length - len(data))
            except (TimeoutError, ConnectionError) as error:
                piece, failure = None, error
            if piece:
                data += piece[:length - len(data)]
                attempts = 0
                continue
            attempts += 1
            self.retried += 1
            if attempts > self.retries:
                if piece is None:
                    raise TransferRefusal("NETWORK_STALLED", f"no answer at byte {at} ({self.where}) after "
                                                             f"{self.retries} retries: {failure}")
                raise TransferRefusal("ARCHIVE_TRUNCATED", f"the file ends at byte {at} of {self.size}, inside "
                                                           f"{self.where}; nothing after it was used")
            self.sleep(min(0.25 * 2 ** (attempts - 1), 8.0))
        return bytes(data)

    def plan(self):
        """Step 1: the end record and the central directory."""
        self.size = size = self.source.size()
        stored_gate(size)                           # kit 3: a song over the player's stored-bytes limit, first
        if size < ZIP_EOCD_BYTES:
            raise Refusal("truncated stored ZIP directory")
        tail = self.fetch(size - ZIP_EOCD_BYTES, ZIP_EOCD_BYTES)
        signature, disk, central_disk, count_here, count, central_bytes, central_start, comment = unpack_from(
            "<4s4H2IH", tail)
        if ((signature, disk, central_disk, count_here, count, comment) != (b"PK\x05\x06", 0, 0, 16, 16, 0)
                or not 0 < central_bytes <= MAX_DIRECTORY_BYTES
                or central_start + central_bytes != size - ZIP_EOCD_BYTES):
            # Not today's shape. When a manifest can be read within the large-archive bounds, the
            # format gate speaks first, and a large song is sent to the chunked reader; otherwise today's words.
            manifest = self.peek_manifest(signature, count_here, count, central_bytes, central_start)
            if manifest is not None:
                format_gate(manifest)
                self.refuse_large(manifest)
            member_count_gate(signature, disk, central_disk, count_here, count, central_bytes, central_start,
                              comment, size)        # kit 3: a count no song has is SCENE_COUNT_OUT_OF_RANGE
            raise Refusal("expected a bounded stored ZIP directory")
        self.where = "the central directory"
        directory = self.fetch(central_start, central_bytes)
        entries, at = [], 0
        while at < len(directory):
            if directory[at:at + 4] != b"PK\x01\x02" or at + CENTRAL_HEADER_BYTES > len(directory):
                raise Refusal("expected the private 16-member stored ZIP profile")
            (_, _, _, flags, method, _, _, crc, compressed, plain, names, extra, comment_bytes, _, _, _,
             offset) = unpack_from("<4s6H3I5H2I", directory, at)
            name = directory[at + CENTRAL_HEADER_BYTES:at + CENTRAL_HEADER_BYTES + names]
            entries.append({"name": name.decode("ascii", "replace"), "raw": name, "flags": flags, "method": method,
                            "crc": crc, "size": plain, "compressed": compressed, "offset": offset})
            at += CENTRAL_HEADER_BYTES + names + extra + comment_bytes
            if extra or comment_bytes:
                raise Refusal("expected the private 16-member stored ZIP profile")
        names = {entry["name"] for entry in entries}
        if (len(entries) != 16 or len(names) != 16 or "manifest.json" not in names
                or any((entry["flags"], entry["method"]) != (0, 0) or entry["compressed"] != entry["size"]
                       for entry in entries)
                or sum(entry["size"] for entry in entries) > EXPERIMENTAL_LOCAL.archive_bytes):
            raise Refusal("expected the private 16-member stored ZIP profile")
        entries.sort(key=lambda entry: entry["offset"])
        end = 0
        for entry in entries:
            entry["data"] = entry["offset"] + LOCAL_HEADER_BYTES + len(entry["raw"])
            if entry["offset"] < end or entry["data"] + entry["size"] > central_start:
                raise Refusal("stored ZIP range or local/central header mismatch")
            end = entry["data"] + entry["size"]
        self.entries, self.central_start, self.tail = entries, central_start, (tail, directory)

    def peek_manifest(self, signature, count_here, count, central_bytes, central_start):
        """The manifest by ranged reads within the large-archive-v1 bounds, or None. It only reads."""
        from large_archive import MAX_AUDIO_MEMBERS, MAX_LARGE_DIRECTORY, MAX_LARGE_MANIFEST, MIN_LARGE_MEMBERS
        if (signature != b"PK\x05\x06" or count_here != count
                or not MIN_LARGE_MEMBERS <= count <= MAX_AUDIO_MEMBERS + 2
                or not 0 < central_bytes <= MAX_LARGE_DIRECTORY
                or central_start + central_bytes != self.size - ZIP_EOCD_BYTES):
            return None
        self.where = "the central directory"
        directory = self.fetch(central_start, central_bytes)
        at = 0
        try:
            while at + CENTRAL_HEADER_BYTES <= len(directory) and directory[at:at + 4] == b"PK\x01\x02":
                (_, _, _, flags, method, _, _, crc, compressed, plain, names, extra, notes, _, _, _,
                 offset) = unpack_from("<4s6H3I5H2I", directory, at)
                name = directory[at + CENTRAL_HEADER_BYTES:at + CENTRAL_HEADER_BYTES + names]
                if name == b"manifest.json":
                    if flags or method or compressed != plain or plain > MAX_LARGE_MANIFEST:
                        return None
                    self.where = "manifest.json"
                    header = self.fetch(offset, LOCAL_HEADER_BYTES)
                    names, extra = unpack_from("<2H", header, 26)
                    raw = self.fetch(offset + LOCAL_HEADER_BYTES + names + extra, plain)
                    manifest = json.loads(raw) if crc32(raw) == crc else None
                    return manifest if type(manifest) is dict else None
                at += CENTRAL_HEADER_BYTES + names + extra + notes
        except (ValueError, UnicodeDecodeError, struct_error):
            return None
        return None

    @staticmethod
    def refuse_large(manifest):
        features = manifest.get("requiredFeatures")
        if type(features) is list and "large-archive-v1" in features:     # Its own reader, chunk by chunk
            raise UncodedRefusal("this song is large-archive-v1; read it with chunked_reader.py")

    def check_manifest(self, raw, entry):
        if entry["size"] > MAX_MANIFEST_BYTES:
            raise Refusal("manifest exceeds 64 KiB")
        if crc32(raw) != entry["crc"]:
            raise Refusal("stored manifest CRC differs")
        manifest = json.loads(raw)
        format_gate(manifest)
        self.refuse_large(manifest)
        limits_gate(manifest, {row["name"]: row["size"] for row in self.entries})     # kit 3
        declared = manifest.get("sampleRateHz")
        if type(declared) is not int or declared != RATE:
            raise Refusal(f"the manifest says sampleRateHz {declared!r}, but this archive's audio is {RATE} Hz")
        by_path = {entry["name"]: entry for entry in self.entries}
        scene_assets = {row["asset"] for row in manifest["song"]["scenes"].values()}
        pins, locations = {}, {}
        self.version = manifest["proposalVersion"]
        self.decoded = BytesIO() if self.version == 3 else None
        for asset, pin in manifest["assets"].items():
            member_rules(asset, pin, self.version)
            member = by_path.get(pin["path"])
            frames = pin["frames"]
            maximum = EXPERIMENTAL_LOCAL.scene_frames if asset in scene_assets else MAX_WAV_FRAMES
            if member is None or member["name"] in pins:
                raise Refusal("unreferenced stored members" if member is None else f"{asset}: shares a member")
            wav_size = WAV_HEADER_BYTES + frames * STRIDE
            if not 1 <= frames <= maximum or (self.version == 2 and member["size"] != wav_size):
                raise Refusal(f"{asset}: invalid WAV or frame count")
            pins[member["name"]] = (asset, pin)
            locations[asset] = (member["data"] + WAV_HEADER_BYTES, frames)
        if len(pins) != len(self.entries) - 1:
            raise Refusal("unreferenced stored members")
        trim_shape(manifest, locations)
        return manifest, pins, locations

    def verify(self, data, entry, asset, pin, locations):
        if self.version == 3:            # the member's hash first, then its decode
            self.check_hash(data, entry, asset)
            pcm = flac_pcm(asset, pin, data)
            locations[asset] = (self.decoded.tell(), pin["frames"], self.decoded)
            self.decoded.write(pcm)
            return
        self.check_hash(data, entry, asset)      # The hash first, so a damaged byte is MEMBER_HASH_MISMATCH
        payload = pin["frames"] * STRIDE
        expected = pack("<4sI8sIHHIIHH4sI", b"RIFF", payload + 36, b"WAVEfmt ",
                        16, 1, 2, RATE, RATE * STRIDE, STRIDE, 16, b"data", payload)
        if data[:WAV_HEADER_BYTES] != expected:
            raise Refusal(f"{asset}: changed or incompatible WAV")

    def check_hash(self, data, entry, asset):
        pin = self.pins[entry["name"]][1]
        if crc32(data) != entry["crc"] or sha256(data).hexdigest() != pin["sha256"]:
            raise TransferRefusal("MEMBER_HASH_MISMATCH", f"{asset} ({entry['name']}) arrived but does not match "
                                                          "its sha256 and CRC-32; it was not used")

    @refusing
    def read(self, starts=()):
        SONG_PEEK.set((self.source.read, self.source.size()))        # The version, whenever reachable
        self.plan()
        buffer = bytearray(self.size)
        tail, directory = self.tail
        buffer[self.central_start:self.central_start + len(directory)] = directory
        buffer[self.size - ZIP_EOCD_BYTES:] = tail
        digest, manifest, pins = sha256(), None, None
        position = 0
        for entry in self.entries:
            self.where = f"the header of {entry['name']}"
            header = self.fetch(entry["offset"], LOCAL_HEADER_BYTES + len(entry["raw"]))
            signature, _, flags, method, _, _, crc, compressed, plain, names, extra = unpack_from("<4s5H3I2H", header)
            if ((signature, flags, method, crc, compressed, plain, extra) != (
                    b"PK\x03\x04", 0, 0, entry["crc"], entry["size"], entry["size"], 0)
                    or header[LOCAL_HEADER_BYTES:] != entry["raw"] or entry["offset"] != position):
                raise Refusal("stored ZIP range or local/central header mismatch")
            data = bytearray()
            self.where = entry["name"]
            while len(data) < entry["size"]:
                data += self.fetch(entry["data"] + len(data), min(self.chunk, entry["size"] - len(data)))
            data = bytes(data)
            if entry["name"] == "manifest.json":
                manifest, pins, locations = self.check_manifest(data, entry)
                self.pins = pins
                manifest_end = entry["data"] + entry["size"]
            elif pins is None:
                raise Refusal("the manifest must come before every audio member")
            else:
                asset, pin = pins[entry["name"]]
                self.verify(data, entry, asset, pin, locations)
                self.ready.append({"asset": asset, "readyAtByte": entry["data"] + entry["size"]})
            buffer[entry["offset"]:entry["data"] + entry["size"]] = header + data
            digest.update(header)
            digest.update(data)
            position = entry["data"] + entry["size"]
        if position != self.central_start:
            raise Refusal("stored ZIP range or local/central header mismatch")
        digest.update(directory)
        digest.update(tail)
        binding_check(manifest)                  # After the members, in the reference's order
        source = BytesIO(bytes(buffer))
        routes = {"handsOff": route(source, manifest, locations, False),
                  "stay": route(source, manifest, locations, True)}
        receipt = {"archiveSha256": digest.hexdigest(), "generation": manifest["edits"]["savedGeneration"],
                   "sampleRateHz": RATE, "channels": 2, "routes": routes}
        if starts:
            receipt["starts"] = {scene: route(source, manifest, locations, False, start=scene) for scene in starts}
            receipt["startsWithStay"] = {scene: route(source, manifest, locations, True, start=scene)
                                         for scene in starts if stay_ahead(manifest, scene)}
        ready = {row["asset"]: row["readyAtByte"] for row in self.ready}
        first = routes["handsOff"]["events"][0]["asset"]
        receipt["progressive"] = {"bytes": self.size, "tailBytes": self.size - self.central_start,
                                  "manifestReadyAtByte": manifest_end,
                                  "firstAudioAtByte": max(manifest_end, ready[first]),
                                  "members": self.ready, "retries": self.retried}
        return receipt


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("archive", type=Path, help="a .sasplay file")
    parser.add_argument("--starts", default="", help="comma-separated scenes to start at as well, such as b,c")
    parser.add_argument("--chunk", type=int, default=CHUNK, help="bytes asked for at a time (default %(default)s)")
    parser.add_argument("--retries", type=int, default=RETRIES, help="how often a failed read is tried again (default %(default)s)")
    parser.add_argument("--simulate", metavar="PLAN",
                        help="read as over a bad network: partial=N, stall@OFFSETxTIMES, truncate@OFFSET")
    args = parser.parse_args(argv)
    reader = None
    try:
        source = simulated(args.archive, args.simulate) if args.simulate else FileSource(args.archive)
        reader = Reader(source, chunk=max(1, args.chunk), retries=args.retries,
                        sleep=(lambda seconds: None) if args.simulate else time.sleep)
        receipt = reader.read([scene for scene in args.starts.split(",") if scene])
    except (OSError, Refusal, ValueError, KeyError) as error:
        print(json.dumps({"issues": [str(error)], "verifiedBeforeRefusal": reader.ready if reader else []}, indent=1))
        return 2
    print(json.dumps(receipt, indent=1))
    return 0


if __name__ == "__main__":
    from lf_output import lf_stdout
    lf_stdout()
    raise SystemExit(main(sys.argv[1:]))
