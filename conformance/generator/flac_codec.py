"""Lossless FLAC for .sasplay version 3 members, in pure Python (stdlib only).

encode(pcm, frames) turns 48 kHz stereo PCM16 (a WAV member's payload) into a FLAC file: STREAMINFO only, blocks of
4,096 frames, fixed predictors (orders 0-4) chosen per channel, independent or mid/side stereo chosen per block, Rice
residuals with the best partition order up to 4. The output is a function of the samples alone, so archive hashes can
be pinned without an encoder version.

decode(data) reads any FLAC of the common subset back to PCM16: CONSTANT, VERBATIM, FIXED and LPC subframes, wasted
bits, all four channel assignments, Rice and Rice2 residuals with escapes, fixed or variable block sizes. It checks
every frame's CRC-8 and CRC-16 and the STREAMINFO MD5, so it also reads ffmpeg's FLAC (ruling: frame CRCs are
an early error only; the member's sha256 before play stays the integrity check). Errors raise FlacError with a code:
FLAC_MEMBER_INVALID for the container, FLAC_DECODE_MISMATCH for frames and the MD5.
"""

from array import array
from hashlib import md5
from struct import pack
import sys

RATE, CHANNELS, BITS = 48000, 2, 16
BLOCK = 4096
MAX_PARTITION_ORDER = 4


class FlacError(ValueError):
    def __init__(self, code, message):
        super().__init__(f"{code}: {message}")
        self.code = code


def _crc_table(poly, width):
    top, mask, table = 1 << (width - 1), (1 << width) - 1, []
    for byte in range(256):
        crc = byte << (width - 8)
        for _ in range(8):
            crc = ((crc << 1) ^ poly) & mask if crc & top else (crc << 1) & mask
        table.append(crc)
    return table


CRC8, CRC16 = _crc_table(0x07, 8), _crc_table(0x8005, 16)


def crc8(data):
    crc = 0
    for byte in data:
        crc = CRC8[crc ^ byte]
    return crc


def crc16(data):
    crc = 0
    for byte in data:
        crc = ((crc << 8) & 0xFFFF) ^ CRC16[(crc >> 8) ^ byte]
    return crc


# ---------------------------------------------------------------------------------------------------- encoding

def _signed(value, bits):
    return format(value & ((1 << bits) - 1), f"0{bits}b")


def _utf8_number(number):
    """FLAC's frame number coding (UTF-8 style, up to 7 bytes)."""
    if number < 0x80:
        return bytes([number])
    count = next(n for n in range(2, 8) if number < 1 << (5 * n + 1))
    tail = [0x80 | ((number >> (6 * i)) & 0x3F) for i in reversed(range(count - 1))]
    lead = ((0xFF << (8 - count)) & 0xFF) | (number >> (6 * (count - 1)))
    return bytes([lead, *tail])


def _residuals(samples, order):
    if order == 0:
        return samples[:]
    s = samples
    if order == 1:
        return [s[i] - s[i - 1] for i in range(1, len(s))]
    if order == 2:
        return [s[i] - 2 * s[i - 1] + s[i - 2] for i in range(2, len(s))]
    if order == 3:
        return [s[i] - 3 * s[i - 1] + 3 * s[i - 2] - s[i - 3] for i in range(3, len(s))]
    return [s[i] - 4 * s[i - 1] + 6 * s[i - 2] - 4 * s[i - 3] + s[i - 4] for i in range(4, len(s))]


def _rice_bits(values, k):
    return sum(((u >> k) + 1 + k) for u in values)


def _best_k(values):
    total = sum(values)
    count = len(values) or 1
    best = None
    guess = max(0, min(14, (total // count).bit_length()))
    for k in range(max(0, guess - 2), min(14, guess + 2) + 1):
        bits = _rice_bits(values, k)
        if best is None or bits < best[0]:
            best = (bits, k)
    return best


def _residual_section(residual, size, order):
    """(bits as a string) of the best Rice coding with partition orders 0..4."""
    folded = [value << 1 if value >= 0 else ((-value) << 1) - 1 for value in residual]
    best = None
    for partition_order in range(MAX_PARTITION_ORDER + 1):
        parts = 1 << partition_order
        if size % parts or (size >> partition_order) <= order:
            break
        length = size >> partition_order
        plan, start, total = [], 0, 6
        for index in range(parts):
            count = length - order if index == 0 else length
            chunk = folded[start:start + count]
            start += count
            bits, k = _best_k(chunk)
            plan.append((k, chunk))
            total += 4 + bits
        if best is None or total < best[0]:
            best = (total, partition_order, plan)
    _, partition_order, plan = best
    out = ["00", format(partition_order, "04b")]
    for k, chunk in plan:
        out.append(format(k, "04b"))
        if k:
            out.extend("0" * (u >> k) + "1" + format(u & ((1 << k) - 1), f"0{k}b") for u in chunk)
        else:
            out.extend("0" * u + "1" for u in chunk)
    return "".join(out)


def _subframe(samples, bits):
    if all(value == samples[0] for value in samples):
        return "0" + "000000" + "0" + _signed(samples[0], bits)
    size = len(samples)
    best = None
    for order in range(min(4, size - 1) + 1):
        residual = _residuals(samples, order)
        cost = sum(abs(value) for value in residual)
        if best is None or cost < best[0]:
            best = (cost, order, residual)
    _, order, residual = best
    head = "0" + format(0b001000 | order, "06b") + "0" + "".join(_signed(value, bits) for value in samples[:order])
    coded = head + _residual_section(residual, size, order)
    verbatim = 8 + bits * size
    if len(coded) >= verbatim:
        return "0" + "000001" + "0" + "".join(_signed(value, bits) for value in samples)
    return coded


def _frame(index, left, right):
    size = len(left)
    side = [a - b for a, b in zip(left, right)]
    mid = [(a + b) >> 1 for a, b in zip(left, right)]
    independent = _subframe(left, BITS) + _subframe(right, BITS)
    mid_side = _subframe(mid, BITS) + _subframe(side, BITS + 1)
    assignment, body = (0b0001, independent) if len(independent) <= len(mid_side) else (0b1010, mid_side)
    code, extra = (0b1100, b"") if size == BLOCK else (0b0111, pack(">H", size - 1))
    header = bytes([0xFF, 0xF8, (code << 4) | 0b1010, (assignment << 4) | (0b100 << 1)]) + _utf8_number(index) + extra
    header += bytes([crc8(header)])
    body += "0" * (-len(body) % 8)
    frame = header + int(body, 2).to_bytes(len(body) // 8, "big")
    return frame + pack(">H", crc16(frame))


def encode(pcm, frames):
    """FLAC bytes for `frames` frames of interleaved little-endian stereo PCM16."""
    if len(pcm) != frames * 4 or frames < 1:
        raise FlacError("FLAC_MEMBER_INVALID", "PCM16 stereo payload and frame count disagree")
    samples = array("h", pcm)               # 2 bytes a sample, not a list of ints
    if sys.byteorder != "little":
        samples.byteswap()
    out = []
    for index, start in enumerate(range(0, frames, BLOCK)):
        stop = min(start + BLOCK, frames)
        out.append(_frame(index, samples[2 * start:2 * stop:2], samples[2 * start + 1:2 * stop:2]))
    sizes = [len(frame) for frame in out]
    block = BLOCK if frames > BLOCK else frames
    info = (pack(">HH", block, block) + min(sizes).to_bytes(3, "big") + max(sizes).to_bytes(3, "big")
            + ((RATE << 44) | ((CHANNELS - 1) << 41) | ((BITS - 1) << 36) | frames).to_bytes(8, "big")
            + md5(pcm).digest())
    return b"fLaC" + bytes([0x80, 0, 0, 34]) + info + b"".join(out)


# ---------------------------------------------------------------------------------------------------- decoding

class _Bits:
    """An MSB-first bit reader over `data` from byte `start`. `pos` counts bits from `start`. It reads the bytes it
    needs and no more: no copy of the rest of the stream (the old reader turned everything after each frame
    header into a string of '0'/'1', about 25 MiB per 1 MiB chunk and quadratic in a member's length)."""

    def __init__(self, data, start):
        self.data, self.start, self.pos = data, start, 0
        self.bits = max(0, len(data) - start) * 8

    def uint(self, count):
        if count == 0:
            return 0
        if self.pos + count > self.bits:
            raise FlacError("FLAC_DECODE_MISMATCH", "a frame ends early")
        first = self.start + (self.pos >> 3)
        stop = self.start + ((self.pos + count + 7) >> 3)
        value = int.from_bytes(self.data[first:stop], "big")
        value = (value >> ((stop - self.start) * 8 - self.pos - count)) & ((1 << count) - 1)
        self.pos += count
        return value

    def sint(self, count):
        value = self.uint(count)
        return value - (1 << count) if count and value >> (count - 1) else value

    def unary(self):
        """The count of 0 bits before the next 1 bit, which is consumed."""
        data, count = self.data, 0
        at = self.start + (self.pos >> 3)
        offset = self.pos & 7
        end = self.start + (self.bits >> 3)
        while at < end:
            byte = (data[at] << offset) & 0xFF
            if byte:
                zeros = 8 - byte.bit_length()
                self.pos += count + zeros + 1
                return count + zeros
            count += 8 - offset
            offset = 0
            at += 1
        raise FlacError("FLAC_DECODE_MISMATCH", "a frame ends early")


def _residual(bits, size, order, out):
    method = bits.uint(2)
    if method > 1:
        raise FlacError("FLAC_DECODE_MISMATCH", "reserved residual coding method")
    width, escape = (4, 15) if method == 0 else (5, 31)
    partition_order = bits.uint(4)
    parts = 1 << partition_order
    for index in range(parts):
        count = (size >> partition_order) - (order if index == 0 else 0)
        if count < 0:
            raise FlacError("FLAC_DECODE_MISMATCH", "residual partition is shorter than the predictor order")
        k = bits.uint(width)
        if k == escape:
            raw = bits.uint(5)
            out.extend(bits.sint(raw) for _ in range(count))
            continue
        for _ in range(count):
            u = (bits.unary() << k) | bits.uint(k)
            out.append((u >> 1) ^ -(u & 1))


def _subframe_decode(bits, size, depth):
    if bits.uint(1):
        raise FlacError("FLAC_DECODE_MISMATCH", "subframe padding bit set")
    kind = bits.uint(6)
    wasted = 0
    if bits.uint(1):
        wasted = bits.unary() + 1
    depth -= wasted
    if kind == 0:
        samples = [bits.sint(depth)] * size
    elif kind == 1:
        samples = [bits.sint(depth) for _ in range(size)]
    elif 8 <= kind <= 12:
        order = kind - 8
        samples = [bits.sint(depth) for _ in range(order)]
        residual = []
        _residual(bits, size, order, residual)
        coefficients = ((), (1,), (2, -1), (3, -3, 1), (4, -6, 4, -1))[order]
        for value in residual:
            samples.append(value + sum(c * samples[-1 - i] for i, c in enumerate(coefficients)))
    elif kind >= 32:
        order = kind - 31
        samples = [bits.sint(depth) for _ in range(order)]
        precision = bits.uint(4) + 1
        if precision == 16:
            raise FlacError("FLAC_DECODE_MISMATCH", "invalid LPC precision")
        shift = bits.sint(5)
        coefficients = [bits.sint(precision) for _ in range(order)]
        residual = []
        _residual(bits, size, order, residual)
        for value in residual:
            total = sum(c * samples[-1 - i] for i, c in enumerate(coefficients))
            samples.append(value + (total >> shift if shift >= 0 else total << -shift))
    else:
        raise FlacError("FLAC_DECODE_MISMATCH", f"reserved subframe type {kind}")
    return [value << wasted for value in samples] if wasted else samples


def streaminfo(data):
    """(STREAMINFO fields, offset of the first frame, number of metadata blocks)."""
    if data[:4] != b"fLaC":
        raise FlacError("FLAC_MEMBER_INVALID", "not a FLAC stream")
    at, blocks, info = 4, 0, None
    while True:
        if at + 4 > len(data):
            raise FlacError("FLAC_MEMBER_INVALID", "metadata ends early")
        last, kind, length = data[at] >> 7, data[at] & 0x7F, int.from_bytes(data[at + 1:at + 4], "big")
        body = data[at + 4:at + 4 + length]
        if len(body) != length:
            raise FlacError("FLAC_MEMBER_INVALID", "metadata ends early")
        if blocks == 0:
            if kind != 0 or length != 34:
                raise FlacError("FLAC_MEMBER_INVALID", "the first metadata block is not STREAMINFO")
            packed = int.from_bytes(body[10:18], "big")
            info = {"minBlock": int.from_bytes(body[0:2], "big"), "maxBlock": int.from_bytes(body[2:4], "big"),
                    "rate": packed >> 44, "channels": ((packed >> 41) & 7) + 1, "bits": ((packed >> 36) & 31) + 1,
                    "frames": packed & ((1 << 36) - 1), "md5": body[18:34]}
        blocks += 1
        at += 4 + length
        if last:
            return info, at, blocks


def decode(data):
    """Interleaved little-endian PCM16 for a 48 kHz stereo 16-bit FLAC; checks every CRC and the MD5."""
    info, at, _ = streaminfo(data)
    if (info["rate"], info["channels"], info["bits"]) != (RATE, CHANNELS, BITS):
        raise FlacError("FLAC_MEMBER_INVALID", "not 48 kHz stereo 16-bit")
    out, decoded, _ = decode_frames(data, at)
    if decoded != info["frames"]:
        raise FlacError("FLAC_DECODE_MISMATCH", f"decoded {decoded} frames, STREAMINFO says {info['frames']}")
    if md5(out).digest() != info["md5"]:
        raise FlacError("FLAC_DECODE_MISMATCH", "decoded PCM differs from the STREAMINFO MD5")
    return bytes(out)


def frame_starts(data):
    """Byte offset and first sample of every frame of a FLAC stream, after its metadata (the chunk cuts)."""
    _, at, _ = streaminfo(data)
    return decode_frames(data, at)[2]


def header_at(data, at):
    """True when a frame header with sync and a matching CRC-8 starts at `at` ."""
    try:
        if data[at] != 0xFF or data[at + 1] >> 1 != 0x7C:
            return False
        code, rate_code = data[at + 2] >> 4, data[at + 2] & 15
        cursor = at + 4
        first = data[cursor]
        if first >= 0x80 and not 0xC0 <= first < 0xFE:
            return False
        cursor += 1 if first < 0x80 else next(n for n in range(2, 8) if not (first << n) & 0x80)
        cursor += 1 if code == 6 else 2 if code == 7 else 0
        cursor += 1 if rate_code == 12 else 2 if rate_code in (13, 14) else 0
        return crc8(data[at:cursor]) == data[cursor]
    except IndexError:
        return False


def decode_frames(data, at=0, first_sample=None, limit=None):
    """(PCM16 bytes, frames, [(byte, first sample), ...]) for the whole FLAC frames in data[at:], every CRC checked.
    A chunk of whole frames decodes on its own: a frame needs nothing from STREAMINFO.

    With `first_sample` (the chunk's place in its member), every frame must be a fixed-block frame whose own
    number is the next one there: frame n holds samples from n x 4096. A frame missing, repeated or out of order is
    FLAC_DECODE_MISMATCH, as the whole-member decode's frame count and MD5 make it. With `limit`, a chunk
    that would decode to more than `limit` frames stops before decoding the frame that passes it: CHUNK_TABLE_INVALID,
    so a reader never holds more PCM than the chunk's span says."""
    out, decoded, starts = bytearray(), 0, []
    if first_sample is not None and not header_at(data, at):        # The reference's chunk-start code
        raise FlacError("CHUNK_TABLE_INVALID", f"byte {at}: no frame starts here")
    try:
        while at < len(data):
            starts.append((at, decoded))
            if data[at] != 0xFF or data[at + 1] >> 1 != 0x7C:
                raise FlacError("FLAC_DECODE_MISMATCH", f"no frame sync at byte {at}")
            code, rate_code = data[at + 2] >> 4, data[at + 2] & 15
            assignment, size_code = data[at + 3] >> 4, (data[at + 3] >> 1) & 7
            cursor = at + 4
            first = data[cursor]
            length = 1 if first < 0x80 else next(n for n in range(2, 8) if not (first << n) & 0x80)
            number = first & (0x7F >> length) if length > 1 else first      # UTF-8-style: n leading 1s, then a 0
            for extra in data[cursor + 1:cursor + length]:
                number = (number << 6) | (extra & 0x3F)
            cursor += length
            if code == 1:
                size = 192
            elif 2 <= code <= 5:
                size = 576 << (code - 2)
            elif code == 6:
                size, cursor = data[cursor] + 1, cursor + 1
            elif code == 7:
                size, cursor = int.from_bytes(data[cursor:cursor + 2], "big") + 1, cursor + 2
            elif code >= 8:
                size = 256 << (code - 8)
            else:
                raise FlacError("FLAC_DECODE_MISMATCH", "reserved block size")
            if rate_code == 12:
                cursor += 1
            elif rate_code in (13, 14):
                cursor += 2
            if size_code not in (0, 4) or rate_code == 15:
                raise FlacError("FLAC_DECODE_MISMATCH", "frame is not 16-bit 48 kHz")
            if crc8(data[at:cursor]) != data[cursor]:
                raise FlacError("FLAC_DECODE_MISMATCH", f"frame header CRC-8 differs at byte {at}")
            if first_sample is not None:
                sample = first_sample + decoded
                if data[at + 1] & 1 or sample % BLOCK or number != sample // BLOCK:
                    raise FlacError("FLAC_DECODE_MISMATCH", f"the frame at byte {at} is frame {number}, but frame "
                                                            f"{sample // BLOCK} (sample {sample}) belongs there: a frame "
                                                            "is missing or out of order")
            if limit is not None and decoded + size > limit:
                raise FlacError("CHUNK_TABLE_INVALID", f"the frame at byte {at} would take the chunk past the {limit} "
                                                       "samples its table gives it")
            bits = _Bits(data, cursor + 1)
            depths = {8: (16, 17), 9: (17, 16), 10: (16, 17)}.get(assignment, (16, 16))
            if assignment > 10 or (assignment != 1 and assignment < 8):
                raise FlacError("FLAC_DECODE_MISMATCH", "not a stereo channel assignment")
            a = _subframe_decode(bits, size, depths[0])
            b = _subframe_decode(bits, size, depths[1])
            if assignment == 8:
                left, right = a, [x - y for x, y in zip(a, b)]
            elif assignment == 9:
                left, right = [x + y for x, y in zip(a, b)], b
            elif assignment == 10:
                left, right = [], []
                for mid, side in zip(a, b):
                    mid = (mid << 1) | (side & 1)
                    left.append((mid + side) >> 1)
                    right.append((mid - side) >> 1)
            else:
                left, right = a, b
            end = cursor + 1 + (bits.pos + 7) // 8
            if end + 2 > len(data):
                raise FlacError("FLAC_DECODE_MISMATCH", f"a frame ends early at byte {at}")
            if crc16(data[at:end]) != int.from_bytes(data[end:end + 2], "big"):
                raise FlacError("FLAC_DECODE_MISMATCH", f"frame CRC-16 differs at byte {at}")
            for x, y in zip(left, right):
                if not (-32768 <= x <= 32767 and -32768 <= y <= 32767):
                    raise FlacError("FLAC_DECODE_MISMATCH", "a decoded sample is outside 16 bits")
            out += pack(f"<{2 * size}h", *(v for pair in zip(left, right) for v in pair))
            decoded += size
            at = end + 2
    except (IndexError, StopIteration):          # A frame cut off by the end of the data, never a crash
        raise FlacError("FLAC_DECODE_MISMATCH", f"a frame ends early at byte {at}") from None
    return out, decoded, starts
