"""Inspect and prepare generated WAV inputs for the Minstrel fixture."""

import argparse
from array import array
from dataclasses import dataclass
from fractions import Fraction
from io import BytesIO
import json
import os
import sys
from pathlib import Path
from stat import S_ISREG
from struct import iter_unpack, pack_into, unpack, unpack_from
import wave

RATE = 48_000
PPQ = 960
MAX_WAV_FRAMES = 499_999
MAX_ARCHIVE_BYTES = 6 * 1024 * 1024
MAX_ROUTE_FRAMES = 3_000_000
TAIL = 12_000
STAY = (96_000, 192_000)
STRIDE = 4
SCENES = ("a", "b", "c")
PCM_GUID = bytes.fromhex("0100000000001000800000aa00389b71")
PCM_EXPORT = "export stereo 48 kHz signed PCM16 or PCM24"


class Refusal(ValueError):
    """An input is outside the prototype's supported profile."""


@dataclass(frozen=True)
class Wav:
    path: Path
    bits: int
    frames: int
    data_offset: int


def open_input(path):
    if not S_ISREG(path.lstat().st_mode):
        raise Refusal(f"{path.name} must be a regular file")
    return path.open("rb")


def wav_info(path):
    def invalid(detail):
        return Refusal(f"{path.name}: {detail}")

    with open_input(path) as source:
        total = os.fstat(source.fileno()).st_size
        header = source.read(12)
        if len(header) != 12 or header[:4] != b"RIFF" or header[8:] != b"WAVE":
            raise invalid("expected a complete RIFF/WAVE file")
        declared = unpack_from("<I", header, 4)[0] + 8
        if declared != total:
            raise invalid(f"RIFF/WAVE declares {declared} bytes and the file has {total}; "
                          f"first mismatched byte offset: {min(declared, total)}")
        fmt = data = None
        offset = 12
        for _ in range(1024):
            if offset == total:
                break
            source.seek(offset)
            header = source.read(8)
            if len(header) != 8:
                raise invalid("truncated chunk header")
            name, size = unpack("<4sI", header)
            start = offset + 8
            offset = start + size + (size & 1)
            if offset > total:
                raise invalid("truncated chunk or missing RIFF alignment byte")
            if name == b"fmt ":
                if fmt is not None or size not in (16, 18, 40):
                    raise invalid("unsupported or duplicate format chunk")
                fmt = source.read(size)
                if len(fmt) != size:
                    raise invalid("truncated format chunk")
            elif name == b"data":
                if fmt is None or data is not None:
                    raise invalid("data must follow a single format chunk")
                data = (start, size)
            # All other RIFF chunks are opaque. Their payload and pad are skipped by offset.
        if offset != total or fmt is None or data is None:
            raise invalid("missing format/data chunk or too many chunks")
        code, channels, rate, byte_rate, block, bits = unpack_from("<HHIIHH", fmt)
        if (channels, rate) != (2, RATE) or bits not in (16, 24):
            layout = {1: "mono", 2: "stereo"}.get(channels, f"{channels} channels")
            kind = "float" if code == 3 else "integer"
            raise invalid(f"found {layout}, {rate / 1000:g} kHz, {bits}-bit {kind}; {PCM_EXPORT}")
        if code == 0xFFFE:
            if len(fmt) != 40 or fmt[24:] != PCM_GUID:
                raise invalid(f"unsupported extensible encoding; {PCM_EXPORT} with integer PCM")
            extension_bytes, valid_bits, speakers = unpack_from("<HHI", fmt, 16)
            if extension_bytes != 22 or valid_bits != bits:
                raise invalid(f"valid bits must match the sample width; {PCM_EXPORT}")
            if speakers != 3:
                raise invalid(f"ambiguous stereo speaker mapping; {PCM_EXPORT} with Front Left and Front Right")
        elif code != 1 or fmt[16:] not in (b"", b"\0\0"):
            raise invalid(f"unsupported encoding; {PCM_EXPORT} with integer PCM")
        stride = bits // 4
        start, size = data
        if block != stride or byte_rate != RATE * stride or not size or size % stride:
            raise invalid("inconsistent PCM stride, rate or data length")
        return Wav(path, bits, size // stride, start)


def read_pcm(clip, first, stop):
    if not 0 <= first < stop <= clip.frames:
        raise Refusal(f"{clip.path.name}: PCM range [{first}, {stop}) is out of bounds")
    stride = clip.bits // 4
    size = (stop - first) * stride
    with open_input(clip.path) as source:
        source.seek(clip.data_offset + first * stride)
        raw = source.read(size)
    if len(raw) != size:
        raise Refusal(f"{clip.path.name}: PCM data changed after inspection")
    return raw


def pcm_wav(body, bits=16):
    stream = BytesIO()
    with wave.open(stream, "wb") as writer:
        writer.setparams((2, bits // 8, RATE, 0, "NONE", "not compressed"))
        writer.writeframes(body)
    return stream.getvalue()


def pcm16(clip, max_frames=MAX_WAV_FRAMES):
    if not 1 <= clip.frames <= max_frames:
        raise Refusal(f"{clip.path.name}: exceeds the supported WAV frame range")
    raw = read_pcm(clip, 0, clip.frames)
    if clip.bits == 16:
        return raw, 0

    return pcm24_to_16(raw)


def pcm24_to_16(raw):
    """The one PCM24 to PCM16 rule: round half away from zero, saturating at 32,767. Returns (bytes, saturated).

    Bulk form: each 24-bit sample s is widened to w = s * 256 in a native int32 view, then rounded with
    (w + 32768) >> 16 on its magnitude. Byte-identical to the per-sample rule (see test_pcm24_speed).
    """
    count = len(raw) // 3
    wide = bytearray(count * 4)
    wide[1::4], wide[2::4], wide[3::4] = raw[0:count * 3:3], raw[1:count * 3:3], raw[2:count * 3:3]
    if sys.byteorder != "little":
        wide = array("i", bytes(wide))
        wide.byteswap()
        values = wide.tolist()
    else:
        values = memoryview(bytes(wide)).cast("i").tolist()
    quantized = [(w + 32768) >> 16 if w >= 0 else -((32768 - w) >> 16) for w in values]
    saturated = quantized.count(32768)
    if saturated:
        quantized = [32_767 if q == 32768 else q for q in quantized]
    output = array("h", quantized)
    if sys.byteorder != "little":
        output.byteswap()
    return output.tobytes(), saturated


def stay_seam_issue(pcm, scene="a", region=STAY):
    label = f"{scene.upper()}.wav"
    for frame in (region[0], region[1] - 1):
        offset = frame * STRIDE
        if offset + STRIDE > len(pcm):
            return f"{label}: required Stay seam frame {frame} is missing"
        left, right = unpack_from("<hh", pcm, offset)
        if (left, right) != (0, 0):
            return (f"{label}: prepared Stay requires stereo zero frames after conversion; "
                    f"first incompatible frame {frame} is L={left}, R={right}")
    return None


def scene_ticks(frames, bpm):
    return divmod(frames * bpm * PPQ, 60 * RATE)


def rounded_ticks(frames, bpm):
    """Whole ticks for a scene length. Exact when the frames are a whole number of ticks. At a tempo where
    that tick count is not a whole number of frames (105 BPM: 8 bars of 4/4 = 30,720 ticks = 877,714.29 frames), a
    bounce rounded either way (877,714 or 877,715) is that tick count. None otherwise: a length that is off by a frame
    at a whole-frame tempo is still refused."""
    ticks, remainder = scene_ticks(frames, bpm)
    if not remainder:
        return ticks
    for candidate in (ticks, ticks + 1):
        exact = Fraction(candidate * 60 * RATE, bpm * PPQ)
        if abs(exact - frames) < 1:      # an integral exact length would have had no remainder
            return candidate
    return None


def inspect_inputs(inputs, bpm, max_frames=MAX_WAV_FRAMES):
    if not 1 <= bpm <= 999:
        raise Refusal("BPM must be an integer from 1 to 999")
    if set(inputs) != set(SCENES):
        raise Refusal("expected explicitly selected A, B and C WAVs")
    clips = {scene: source if isinstance(source, Wav) else wav_info(source)
             for scene, source in inputs.items()}
    issues = []
    scenes = {}
    for scene, clip in clips.items():
        ticks, remainder = scene_ticks(clip.frames, bpm)
        rounded = rounded_ticks(clip.frames, bpm)
        label = clip.path.name
        scenes[scene] = {"file": label, "bits": clip.bits, "frames": clip.frames, "lengthTicks": rounded}
        if remainder and rounded is not None:
            scenes[scene]["lengthTicksRounded"] = True
        if max_frames is not None and clip.frames > max_frames:
            issues.append(f"{label}: {clip.frames} frames exceeds WAV limit {max_frames}")
        if rounded is None:
            issues.append(f"{label}: integer ticks do not exactly describe {clip.frames} frames at {bpm} BPM")
    return clips, {"bpm": bpm, "sampleRateHz": RATE, "channels": 2, "scenes": scenes,
                   "scenePcm16Bytes": sum(clip.frames for clip in clips.values()) * STRIDE,
                   "issues": issues}


def folder_inputs(folder):
    return {scene: folder / f"{scene.upper()}.wav" for scene in SCENES}


def inspect_folder(folder, bpm):
    return inspect_inputs(folder_inputs(folder), bpm)


def stereo_frames(pcm, bits):
    if bits == 16:
        return iter_unpack("<hh", pcm)
    return ((int.from_bytes(pcm[offset:offset + 3], "little", signed=True),
             int.from_bytes(pcm[offset + 3:offset + 6], "little", signed=True))
            for offset in range(0, len(pcm), 6))


def measure_audio(clip):
    native_pcm = read_pcm(clip, 0, clip.frames)
    frames = stereo_frames(native_pcm, clip.bits)
    full_scale = 1 << (clip.bits - 1)
    first = last = next(frames)
    totals = list(first)
    endpoints = [int(value in (-full_scale, full_scale - 1)) for value in first]
    for last in frames:
        for channel, value in enumerate(last):
            totals[channel] += value
            endpoints[channel] += value in (-full_scale, full_scale - 1)

    return {
        channel: {"firstSample": first[i], "lastSample": last[i],
                  "loopJump": first[i] - last[i],
                  "dcFullScale": totals[i] / (full_scale * clip.frames),
                  "fullScaleSamples": endpoints[i]}
        for i, channel in enumerate(("left", "right"))
    }


def add_quality_report(clips, report):
    warnings = []
    measurements = {}
    for scene, clip in clips.items():
        if clip.frames > MAX_WAV_FRAMES:
            continue
        channels = measure_audio(clip)
        measurements[scene] = channels
        full_scale = 1 << (clip.bits - 1)
        for channel, values in channels.items():
            prefix = f"{clip.path.name} {channel}"
            if abs(values["loopJump"]) * 50 >= full_scale:
                warnings.append(f"{prefix}: loop seam jump is at least 2% of full scale")
            if abs(values["dcFullScale"]) >= 0.01:
                warnings.append(f"{prefix}: DC mean is at least 1% of full scale")
            if values["fullScaleSamples"]:
                warnings.append(f"{prefix}: {values['fullScaleSamples']} sample(s) at a PCM endpoint")
    report["quality"] = measurements
    report["warnings"] = warnings

    if clips["a"].frames <= MAX_WAV_FRAMES:
        a, _ = pcm16(clips["a"])
        seam = stay_seam_issue(a)
        if seam:
            report["issues"].append(seam)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("--bpm", type=int, required=True)
    parser.add_argument("--quality", action="store_true", help="measure source audio and check the Stay seam")
    args = parser.parse_args()
    try:
        clips, report = inspect_folder(args.folder, args.bpm)
        if args.quality:
            add_quality_report(clips, report)
    except (OSError, Refusal) as error:
        report = {"issues": [str(error)]}
    print(json.dumps(report, indent=2))
    return 2 if report["issues"] else 0


if __name__ == "__main__":
    from lf_output import lf_stdout
    lf_stdout()
    raise SystemExit(main())
