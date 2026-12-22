"""Plan absolute A/B/C bar windows on a generated stereo master."""

import argparse
from fractions import Fraction
from hashlib import sha256
import json
from pathlib import Path
import wave

from wav_folder import MAX_WAV_FRAMES, RATE, SCENES, Refusal, open_input, rounded_ticks, scene_ticks, wav_info


def marker(value):
    try:
        start, count = map(int, value.split(":"))
        if start < 1 or count < 1:
            raise ValueError
    except ValueError:
        raise argparse.ArgumentTypeError("expected START:COUNT with positive one-based start and bar count")
    return start, count


def beat_offset(value):
    try:
        return Fraction(value)
    except (ValueError, ZeroDivisionError):
        raise argparse.ArgumentTypeError("expected a rational or decimal beat offset")


def nearest_frame(absolute):
    value, remainder = divmod(absolute.numerator, absolute.denominator)
    return value + (2 * remainder >= absolute.denominator)


def plan(master, bpm, offset, beats_per_bar, markers):
    return plan_clip(wav_info(master), bpm, offset, beats_per_bar, markers)


def plan_clip(clip, bpm, offset, beats_per_bar, markers):
    if not 1 <= bpm <= 999 or beats_per_bar < 1 or offset < 0:
        raise Refusal("expected BPM 1–999, positive beats per bar and a nonnegative beat offset")
    scale = Fraction(60 * RATE, bpm)
    rows = {}
    issues = []
    for scene, (start_bar, bar_count) in zip(SCENES, markers):
        start_beat = offset + (start_bar - 1) * beats_per_bar
        end_beat = start_beat + bar_count * beats_per_bar
        ideal_start, ideal_end = start_beat * scale, end_beat * scale
        first, stop = nearest_frame(ideal_start), nearest_frame(ideal_end)
        frames = stop - first
        ticks, remainder = scene_ticks(frames, bpm)
        rounded = rounded_ticks(frames, bpm)    # The packager accepts a length rounded at a fractional bar
        rows[scene] = {"startBar": start_bar, "bars": bar_count, "absoluteBeats": [str(start_beat), str(end_beat)],
                       "idealFrames": [str(ideal_start), str(ideal_end)], "sourceFrames": [first, stop],
                       "frames": frames, "lengthTicks": rounded, "packageIssues": []}
        if remainder and rounded is not None:
            rows[scene]["lengthTicksRounded"] = True
        if not 0 <= first < stop <= clip.frames:
            issues.append(f"{scene.upper()}: [{first}, {stop}) is outside the {clip.frames}-frame master")
        if frames > MAX_WAV_FRAMES:
            rows[scene]["packageIssues"].append(f"scene exceeds {MAX_WAV_FRAMES} frames")
        if rounded is None:
            rows[scene]["packageIssues"].append("rounded source length is not exactly representable in private ticks")
    beats = Fraction(beats_per_bar)
    return clip, {"bpm": bpm, "beatsPerBar": int(beats) if beats.denominator == 1 else str(beats),
                  "beatOffset": str(offset),
                  "sourceBits": clip.bits, "sourceFrames": clip.frames,
                  "sampleRateHz": RATE, "selections": rows, "issues": issues}


def file_hash(stream):
    digest = sha256()
    for block in iter(lambda: stream.read(1024 * 1024), b""):
        digest.update(block)
    return digest.hexdigest()


def export_windows(clip, report, destination):
    if report["issues"]:
        raise Refusal("resolve out-of-master selections before exporting")
    stride = clip.bits // 4
    with open_input(clip.path) as source:
        report["sourceWavSha256"] = file_hash(source)
        destination.mkdir()
        for scene, row in report["selections"].items():
            first, stop = row["sourceFrames"]
            start_byte, stop_byte = clip.data_offset + first * stride, clip.data_offset + stop * stride
            source.seek(start_byte)
            remaining = stop_byte - start_byte
            name = f"{scene.upper()}.wav"
            path = destination / name
            digest = sha256()
            with path.open("xb") as stream, wave.open(stream, "wb") as writer:
                writer.setparams((2, clip.bits // 8, RATE, 0, "NONE", "not compressed"))
                while remaining:
                    count = min(remaining, 8192 * stride)
                    body = source.read(count)
                    if len(body) != count:
                        raise Refusal("master PCM was truncated during export")
                    writer.writeframesraw(body)
                    digest.update(body)
                    remaining -= count
            with path.open("rb") as output:
                row.update(file=name, sourceBytes=[start_byte, stop_byte],
                           pcmSha256=digest.hexdigest(), wavSha256=file_hash(output))
    with (destination / "provenance.json").open("x", encoding="utf-8") as table:
        json.dump(report, table, indent=2)
        table.write("\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("master", type=Path)
    parser.add_argument("--bpm", type=int, required=True)
    parser.add_argument("--beat-offset", type=beat_offset, default=Fraction(0))
    parser.add_argument("--beats-per-bar", type=int, help="quarter notes per bar (or give --meter)")
    parser.add_argument("--meter", metavar="N/D", help="the song's meter, for example 4/4, 3/4 or 7/8; required")
    for scene in SCENES:
        parser.add_argument(f"--{scene}", type=marker, required=True, metavar="START:COUNT")
    parser.add_argument("--export", type=Path, help="write three WAVs and provenance into a new directory")
    args = parser.parse_args()
    from package_folder import stay_beats       # here, because package_folder imports this module
    try:
        if args.meter is None and args.beats_per_bar is None:
            raise Refusal("say the song's meter: add --meter N/D (for example --meter 3/4 or --meter 7/8) or "
                          "--beats-per-bar N (quarter notes per bar). The bar cutter does not assume 4/4.")
        clip, report = plan(args.master, args.bpm, args.beat_offset,
                            stay_beats(args.beats_per_bar, args.meter), [getattr(args, scene) for scene in SCENES])
        if args.export and not report["issues"]:
            export_windows(clip, report, args.export)
    except (OSError, Refusal) as error:
        report = {"issues": [str(error)]}
    print(json.dumps(report, indent=2))
    return 2 if report["issues"] else 0


if __name__ == "__main__":
    from lf_output import lf_stdout
    lf_stdout()
    raise SystemExit(main())
