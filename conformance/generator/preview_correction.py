"""Render an explicit scratch copy with a local taper at the two prepared Stay frames."""

import argparse
from hashlib import sha256
import json
from pathlib import Path

from wav_folder import MAX_WAV_FRAMES, STAY, Refusal, pcm_wav, read_pcm, stereo_frames, wav_info


def taper(original, bits, region, radius, *, max_frames=MAX_WAV_FRAMES):
    frames = len(original) // (bits // 4)
    if not 1 <= radius <= 4096:
        raise Refusal("radius must be 1–4096 frames")
    centers = (region[0], region[1] - 1)
    if (frames > max_frames or centers[0] < radius - 1
            or centers[-1] + radius >= frames or centers[1] - centers[0] < 2 * radius - 1):
        raise Refusal("input cannot hold both complete Stay tapers within the private WAV limit")
    replacement = bytearray(original)
    stride = bits // 4
    width = bits // 8

    changed = []
    support = []
    for center in centers:
        start, stop = center - radius + 1, center + radius
        support.append([start, stop])
        for frame, samples in enumerate(stereo_frames(original[start * stride:stop * stride], bits), start):
            numerator = abs(frame - center)
            rendered = []
            for value in samples:
                magnitude = (abs(value) * numerator + radius // 2) // radius
                rendered.append(-magnitude if value < 0 else magnitude)
            if tuple(rendered) == samples:
                continue
            index = frame * stride
            replacement[index:index + stride] = b"".join(
                value.to_bytes(width, "little", signed=True) for value in rendered
            )
            if changed and changed[-1][1] == frame:
                changed[-1][1] += 1
            else:
                changed.append([frame, frame + 1])

    return bytes(replacement), {"frames": frames, "bits": bits, "radiusFrames": radius,
            "correctionWindows": support, "changedFrameRanges": changed,
            "originalPcmSha256": sha256(original).hexdigest(),
            "previewPcmSha256": sha256(replacement).hexdigest()}


def preview(source, output, radius):
    clip = wav_info(source)
    if clip.frames > MAX_WAV_FRAMES:
        raise Refusal("input cannot hold both complete Stay tapers within the private WAV limit")
    replacement, report = taper(read_pcm(clip, 0, clip.frames), clip.bits, STAY, radius)
    with output.open("xb") as stream:
        stream.write(pcm_wav(replacement, clip.bits))
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path, help="new scratch WAV path")
    parser.add_argument("--radius", type=int, required=True)
    args = parser.parse_args()
    try:
        report = preview(args.source, args.output, args.radius)
    except (OSError, Refusal) as error:
        print(json.dumps({"issues": [str(error)]}, indent=2))
        return 2
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    from lf_output import lf_stdout
    lf_stdout()
    raise SystemExit(main())
