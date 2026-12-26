"""Pure-Python 48 kHz 16-bit stereo FLAC codec & chunk indexer for Runepact v3."""

from __future__ import annotations

from array import array
from hashlib import md5, sha256
from struct import pack
import sys

RATE = 48_000
CHANNELS = 2
BITS = 16
BLOCK = 4096
CHUNK_BYTES = 1 << 20
CHUNK_BLOCKS = 128


def _crc_table(poly: int, width: int) -> list[int]:
    top, mask, table = 1 << (width - 1), (1 << width) - 1, []
    for byte in range(256):
        crc = byte << (width - 8)
        for _ in range(8):
            crc = ((crc << 1) ^ poly) & mask if crc & top else (crc << 1) & mask
        table.append(crc)
    return table


_CRC8 = _crc_table(0x07, 8)
_CRC16 = _crc_table(0x8005, 16)


def crc8(data: bytes | bytearray) -> int:
    crc = 0
    for b in data:
        crc = _CRC8[crc ^ b]
    return crc


def crc16(data: bytes | bytearray) -> int:
    crc = 0
    for b in data:
        crc = ((crc << 8) & 0xFFFF) ^ _CRC16[(crc >> 8) ^ b]
    return crc


def _utf8_number(number: int) -> bytes:
    if number < 0x80:
        return bytes([number])
    count = next(n for n in range(2, 8) if number < (1 << (5 * n + 1)))
    tail = [0x80 | ((number >> (6 * i)) & 0x3F) for i in reversed(range(count - 1))]
    lead = ((0xFF << (8 - count)) & 0xFF) | (number >> (6 * (count - 1)))
    return bytes([lead, *tail])


class _BitWriter:
    __slots__ = ("_buf", "_acc", "_bits")

    def __init__(self) -> None:
        self._buf = bytearray()
        self._acc = 0
        self._bits = 0

    def write_uint(self, value: int, width: int) -> None:
        if width <= 0:
            return
        self._acc = ((self._acc << width) | (value & ((1 << width) - 1)))
        self._bits += width
        while self._bits >= 8:
            self._bits -= 8
            self._buf.append((self._acc >> self._bits) & 0xFF)
        self._acc &= (1 << self._bits) - 1

    def write_sint(self, value: int, width: int) -> None:
        self.write_uint(value & ((1 << width) - 1), width)

    def write_unary(self, zeros: int) -> None:
        while zeros >= 16:
            self.write_uint(0, 16)
            zeros -= 16
        self.write_uint(1, zeros + 1)

    def align_zero(self) -> None:
        if self._bits:
            self.write_uint(0, 8 - self._bits)

    def to_bytes(self) -> bytes:
        self.align_zero()
        return bytes(self._buf)


def _trailing_zeros_16(samples: list[int]) -> int:
    mask = 0
    for s in samples:
        mask |= abs(s)
    if mask == 0:
        return 0
    w = 0
    while w < 14 and (mask & (1 << w)) == 0:
        w += 1
    return w


def _encode_subframe(bw: _BitWriter, samples: list[int], bps: int) -> None:
    first = samples[0]
    if all(s == first for s in samples):
        # CONSTANT subframe: type 000000, wasted_bits=0
        bw.write_uint(0, 1)
        bw.write_uint(0, 6)
        bw.write_uint(0, 1)
        bw.write_sint(first, bps)
        return

    wasted = _trailing_zeros_16(samples)
    eff_bps = bps - wasted
    shifted = [s >> wasted for s in samples] if wasted else samples

    # FIXED order 1 predictor with Rice partition order 0 (fast, compact, lossless).
    n = len(shifted)
    if n >= 4:
        res = [shifted[i] - shifted[i - 1] for i in range(1, n)]
        mean_abs = sum(abs(r) for r in res) / max(1, len(res))
        k = 0
        while k < 14 and (1 << k) < mean_abs:
            k += 1
        max_q = max((((r << 1) ^ (r >> 31)) >> k) for r in res)
        if max_q < 256:
            bw.write_uint(0, 1)
            bw.write_uint(0x08 | 1, 6)  # FIXED order 1
            if wasted:
                bw.write_uint(1, 1)
                bw.write_unary(wasted - 1)
            else:
                bw.write_uint(0, 1)
            bw.write_sint(shifted[0], eff_bps)
            bw.write_uint(0, 2)  # Rice method 0
            bw.write_uint(0, 4)  # partition order 0
            bw.write_uint(k, 4)
            mask = (1 << k) - 1
            for r in res:
                folded = (r << 1) if r >= 0 else ((-r << 1) - 1)
                bw.write_unary(folded >> k)
                if k:
                    bw.write_uint(folded & mask, k)
            return

    # Fallback: VERBATIM subframe (type 000001)
    bw.write_uint(0, 1)
    bw.write_uint(1, 6)
    if wasted:
        bw.write_uint(1, 1)
        bw.write_unary(wasted - 1)
    else:
        bw.write_uint(0, 1)
    for s in shifted:
        bw.write_sint(s, eff_bps)


def encode_flac_with_blocks(interleaved_i16: array[int] | list[int]) -> tuple[bytes, list[tuple[int, int, int]]]:
    """Encode interleaved stereo i16 at 48 kHz into FLAC (4096-frame blocks).

    Returns `(flac_bytes, blocks)` where each block entry is `(byte_offset, byte_len, sample_offset)`.
    """
    if isinstance(interleaved_i16, array):
        arr = interleaved_i16
    else:
        arr = array("h", interleaved_i16)
    total_samples = len(arr)
    if total_samples == 0 or total_samples % 2 != 0:
        raise ValueError("interleaved_i16 must be non-empty stereo pairs")
    total_frames = total_samples // 2

    le_arr = array("h", arr)
    if sys.byteorder != "little":
        le_arr.byteswap()
    pcm_md5 = md5(le_arr.tobytes()).digest()

    # Placeholder STREAMINFO (updated once min/max frame sizes are known)
    out = bytearray(b"fLaC")
    out.extend(bytes([0x80, 0x00, 0x00, 34]))  # last-metadata-block=1, STREAMINFO, length 34
    streaminfo_pos = len(out)
    out.extend(b"\x00" * 34)

    blocks: list[tuple[int, int, int]] = []
    min_frame_bytes = 1 << 30
    max_frame_bytes = 0
    min_block = BLOCK
    max_block = 0

    frame_number = 0
    for sample_offset in range(0, total_frames, BLOCK):
        n = min(BLOCK, total_frames - sample_offset)
        min_block = min(min_block, n)
        max_block = max(max_block, n)
        left = [int(arr[(sample_offset + i) * 2]) for i in range(n)]
        right = [int(arr[(sample_offset + i) * 2 + 1]) for i in range(n)]
        mid_ch = left
        side_ch = [left[i] - right[i] for i in range(n)]

        # Compare independent stereo vs left-side stereo roughness
        ind_rough = sum(abs(right[i] - right[i - 1]) for i in range(1, n))
        ls_rough = sum(abs(side_ch[i] - side_ch[i - 1]) for i in range(1, n))
        use_left_side = n >= 4 and ls_rough < ind_rough

        header = bytearray()
        header.extend(b"\xFF\xF8")  # fixed blocksize strategy (0)
        # block size code: 0111 -> 16-bit (n-1) at end of header; sample rate: 1010 (48 kHz)
        bs_code = 0x0C if n == 4096 else 0x07  # 0x0C == 4096, 0x07 == 16-bit (n-1)
        # Wait: RFC 9639 block size 0110=8-bit, 0111=16-bit, 1100=4096 (256 * 2^(12-8) = 4096!)
        header.append((bs_code << 4) | 0x0A)  # 0x0A = 48 kHz
        ch_code = 0x08 if use_left_side else 0x01  # 0x08 = left/side stereo, 0x01 = 2ch independent
        header.append((ch_code << 4) | (0x04 << 1) | 0)  # 0x04 = 16 bits/sample
        header.extend(_utf8_number(frame_number))
        if bs_code == 0x07:
            header.extend(pack(">H", n - 1))
        header.append(crc8(header))

        bw = _BitWriter()
        if use_left_side:
            _encode_subframe(bw, mid_ch, 16)
            _encode_subframe(bw, side_ch, 17)
        else:
            _encode_subframe(bw, left, 16)
            _encode_subframe(bw, right, 16)
        sub_bytes = bw.to_bytes()

        raw_frame = bytes(header) + sub_bytes
        full_frame = raw_frame + pack(">H", crc16(raw_frame))
        offset = len(out)
        out.extend(full_frame)
        blocks.append((offset, len(full_frame), sample_offset))
        min_frame_bytes = min(min_frame_bytes, len(full_frame))
        max_frame_bytes = max(max_frame_bytes, len(full_frame))
        frame_number += 1

    # Write STREAMINFO (34 bytes)
    if total_frames <= BLOCK:
        min_block = max_block = total_frames
    si = bytearray()
    si.extend(pack(">HH", BLOCK if total_frames >= BLOCK else min_block, BLOCK if total_frames > BLOCK else max_block))
    si.extend(min_frame_bytes.to_bytes(3, "big"))
    si.extend(max_frame_bytes.to_bytes(3, "big"))
    # 20 bits sample rate (48000), 3 bits (channels-1 = 1), 5 bits (bps-1 = 15), 36 bits total_frames
    packed_64 = (
        (RATE << 44)
        | ((CHANNELS - 1) << 41)
        | ((BITS - 1) << 36)
        | (total_frames & ((1 << 36) - 1))
    )
    si.extend(pack(">Q", packed_64))
    si.extend(pcm_md5)
    out[streaminfo_pos : streaminfo_pos + 34] = si
    return bytes(out), blocks


def build_chunks_table(flac_bytes: bytes, blocks: list[tuple[int, int, int]]) -> list[list[object]]:
    """Build `large-archive-v1` `[sha256, first_sample, byte_len]` chunk table."""
    rows: list[list[object]] = []
    from_byte = 0
    first_idx = 0
    for idx, (offset, length, _sample) in enumerate(blocks):
        end_byte = offset + length
        is_last = idx + 1 == len(blocks)
        if not is_last:
            next_end = blocks[idx + 1][0] + blocks[idx + 1][1]
            full = (next_end - from_byte > CHUNK_BYTES) or (idx + 1 - first_idx == CHUNK_BLOCKS)
        else:
            full = True
        if full:
            start_sample = blocks[first_idx][2]
            digest = sha256(flac_bytes[from_byte:end_byte]).hexdigest()
            rows.append([digest, start_sample, end_byte - from_byte])
            from_byte = end_byte
            first_idx = idx + 1
    return rows


class _BitReader:
    __slots__ = ("data", "pos", "bits")

    def __init__(self, data: bytes, start: int = 0) -> None:
        self.data = data
        self.pos = start * 8
        self.bits = len(data) * 8

    def uint(self, count: int) -> int:
        if count == 0:
            return 0
        if self.pos + count > self.bits:
            raise ValueError("FLAC frame truncated")
        val = 0
        left = count
        while left > 0:
            byte_idx = self.pos >> 3
            bit_off = self.pos & 7
            take = min(8 - bit_off, left)
            piece = (self.data[byte_idx] >> (8 - bit_off - take)) & ((1 << take) - 1)
            val = (val << take) | piece
            self.pos += take
            left -= take
        return val

    def sint(self, count: int) -> int:
        v = self.uint(count)
        return v - (1 << count) if count and (v & (1 << (count - 1))) else v

    def unary(self) -> int:
        zeros = 0
        while True:
            if self.uint(1) == 1:
                return zeros
            zeros += 1

    def align(self) -> None:
        rem = self.pos & 7
        if rem:
            self.pos += 8 - rem


def decode_flac_stereo_16(data: bytes) -> array[int]:
    """Minimal pure-Python FLAC decoder supporting CONSTANT, VERBATIM, FIXED & LPC subframes (48 kHz 16-bit stereo)."""
    if not data.startswith(b"fLaC"):
        raise ValueError("Not a FLAC stream")
    pos = 4
    total_frames = 0
    while pos < len(data):
        hdr = data[pos]
        last = bool(hdr & 0x80)
        kind = hdr & 0x7F
        length = int.from_bytes(data[pos + 1 : pos + 4], "big")
        pos += 4
        if kind == 0:
            packed = int.from_bytes(data[pos + 10 : pos + 18], "big")
            total_frames = packed & ((1 << 36) - 1)
        pos += length
        if last:
            break

    out = array("h")
    br = _BitReader(data, pos)
    while (br.pos >> 3) < len(data):
        sync = br.uint(14)
        if sync != 0x3FFE:
            raise ValueError("Invalid FLAC frame sync")
        br.uint(1)  # reserved
        blocking = br.uint(1)
        bs_code = br.uint(4)
        sr_code = br.uint(4)
        ch_assign = br.uint(4)
        _bps_code = br.uint(3)
        br.uint(1)
        # UTF-8 coded number
        lead = br.uint(8)
        extra = 0
        mask = 0x80
        while lead & mask:
            extra += 1
            mask >>= 1
        for _ in range(max(0, extra - 1)):
            br.uint(8)
        if bs_code == 1:
            n = 192
        elif 2 <= bs_code <= 5:
            n = 576 << (bs_code - 2)
        elif bs_code == 6:
            n = br.uint(8) + 1
        elif bs_code == 7:
            n = br.uint(16) + 1
        else:
            n = 256 << (bs_code - 8)
        if sr_code == 12:
            br.uint(8)
        elif sr_code in (13, 14):
            br.uint(16)
        br.uint(8)  # header CRC-8

        chans: list[list[int]] = []
        for ch_idx in range(2):
            bps = 17 if (ch_assign == 8 and ch_idx == 1) or (ch_assign == 9 and ch_idx == 0) or (ch_assign == 10 and ch_idx == 1) else 16
            br.uint(1)
            sub_type = br.uint(6)
            has_wasted = br.uint(1)
            wasted = (br.unary() + 1) if has_wasted else 0
            eff_bps = bps - wasted
            if sub_type == 0:
                v = br.sint(eff_bps)
                samples = [v] * n
            elif sub_type == 1:
                samples = [br.sint(eff_bps) for _ in range(n)]
            elif 8 <= sub_type <= 12:
                order = sub_type - 8
                samples = [br.sint(eff_bps) for _ in range(order)]
                res = _read_residuals(br, n, order)
                for r in res:
                    if order == 0:
                        pred = 0
                    elif order == 1:
                        pred = samples[-1]
                    elif order == 2:
                        pred = 2 * samples[-1] - samples[-2]
                    elif order == 3:
                        pred = 3 * samples[-1] - 3 * samples[-2] + samples[-3]
                    else:
                        pred = 4 * samples[-1] - 6 * samples[-2] + 4 * samples[-3] - samples[-4]
                    samples.append(pred + r)
            elif sub_type >= 32:
                order = sub_type - 31
                samples = [br.sint(eff_bps) for _ in range(order)]
                prec = br.uint(4) + 1
                shift = br.sint(5)
                coeffs = [br.sint(prec) for _ in range(order)]
                res = _read_residuals(br, n, order)
                for r in res:
                    acc = sum(coeffs[j] * samples[-1 - j] for j in range(order))
                    samples.append((acc >> shift) + r)
            else:
                raise ValueError(f"Unsupported FLAC subframe type {sub_type}")
            if wasted:
                samples = [s << wasted for s in samples]
            chans.append(samples)

        if ch_assign == 1:
            left, right = chans[0], chans[1]
        elif ch_assign == 8:
            left = chans[0]
            right = [chans[0][i] - chans[1][i] for i in range(n)]
        elif ch_assign == 9:
            right = chans[1]
            left = [chans[0][i] + chans[1][i] for i in range(n)]
        elif ch_assign == 10:
            left, right = [], []
            for i in range(n):
                side = chans[1][i]
                mid = (chans[0][i] << 1) | (side & 1)
                left.append((mid + side) >> 1)
                right.append((mid - side) >> 1)
        else:
            raise ValueError(f"Unsupported stereo assignment {ch_assign}")

        for i in range(n):
            out.append(left[i])
            out.append(right[i])
        br.align()
        br.uint(16)  # footer CRC-16
        _ = blocking
    if total_frames and len(out) // 2 != total_frames:
        raise ValueError("Decoded frame count mismatch")
    return out


def _read_residuals(br: _BitReader, n: int, order: int) -> list[int]:
    method = br.uint(2)
    width, escape = (4, 15) if method == 0 else (5, 31)
    p_order = br.uint(4)
    parts = 1 << p_order
    res: list[int] = []
    for p in range(parts):
        count = (n >> p_order) - (order if p == 0 else 0)
        k = br.uint(width)
        if k == escape:
            raw = br.uint(5)
            for _ in range(count):
                res.append(br.sint(raw))
        else:
            for _ in range(count):
                u = (br.unary() << k) | br.uint(k)
                res.append(-((u + 1) >> 1) if (u & 1) else (u >> 1))
    return res
