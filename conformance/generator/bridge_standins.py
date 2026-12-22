"""Generated stand-ins for a song with inserted bridges: scenes A, B and C and six bridges X-to-Y.wav,
in the shape of the listening-test song (8, 8 and 4 bars, 4-bar bridges, 105 BPM, 4/4, 48 kHz, 24-bit) or any
other. Each file is a steady tone of its own pitch, so a route's events can be told apart by ear and by hash. Bar k
starts at round(k x the exact bar length), so a file of N bars is round(N x bar) frames long.

Usage: python3 -EB bridge_standins.py NEW_DIRECTORY [--bpm 105] [--meter 4/4] [--bars 8,8,4] [--bridge-bars 4]
       [--bits 24]
"""

import argparse
from fractions import Fraction
import json
import os
from pathlib import Path
import sys

from wav_folder import RATE, Refusal, pcm_wav

# One period, in frames, per file: whole periods, so a tone is one cycle repeated (fast, exact).
PERIODS = {"A": 160, "B": 120, "C": 96, "A-to-B": 200, "B-to-A": 150, "A-to-C": 100, "C-to-A": 80, "B-to-C": 240,
           "C-to-B": 60}
LEVEL = 0.25


def bar_frames(bpm, meter):
    numerator, denominator = (int(part) for part in meter.split("/"))
    return Fraction(60 * RATE * 4 * numerator, bpm * denominator)


def tone(period, frames, bits):
    from math import pi, sin
    full = (1 << (bits - 1)) - 1
    width = bits // 8
    cycle = b"".join(int(round(LEVEL * full * sin(2 * pi * k / period))).to_bytes(width, "little", signed=True) * 2
                     for k in range(period))
    return (cycle * (frames // period + 1))[:frames * 2 * width]


def make(output, bpm=105, meter="4/4", bars=(8, 8, 4), bridge_bars=4, bits=24):
    output = Path(output)
    if os.path.lexists(output):
        raise Refusal("choose a new output directory")
    if bits not in (16, 24):
        raise Refusal("bits must be 16 or 24")
    bar = bar_frames(bpm, meter)
    lengths = {label: int(round(count * bar)) for label, count in zip("ABC", bars)}
    lengths.update({name: int(round(bridge_bars * bar)) for name in PERIODS if "-to-" in name})
    output.mkdir()
    for name, frames in lengths.items():
        (output / f"{name}.wav").write_bytes(pcm_wav(tone(PERIODS[name], frames, bits), bits=bits))
    return {"bpm": bpm, "meter": meter, "barFrames": str(bar), "bits": bits, "frames": lengths}


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("output", type=Path)
    parser.add_argument("--bpm", type=int, default=105)
    parser.add_argument("--meter", default="4/4")
    parser.add_argument("--bars", default="8,8,4")
    parser.add_argument("--bridge-bars", type=int, default=4)
    parser.add_argument("--bits", type=int, default=24)
    args = parser.parse_args(argv)
    try:
        bars = tuple(int(part) for part in args.bars.split(","))
        if len(bars) != 3:
            raise Refusal("--bars needs three counts, for A, B and C")
        print(json.dumps(make(args.output, args.bpm, args.meter, bars, args.bridge_bars, args.bits), indent=1))
    except (Refusal, ValueError) as error:
        print(json.dumps({"issues": [str(error)]}, indent=1))
        return 2
    return 0


if __name__ == "__main__":
    from lf_output import lf_stdout
    lf_stdout()
    raise SystemExit(main(sys.argv[1:]))
