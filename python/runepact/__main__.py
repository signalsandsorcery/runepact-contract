"""CLI entry point: `python3 -m runepact {pack|inspect|cut}`."""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys

from .pack import Pack, cut_to_wav_bytes, inspect_archive


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="runepact", description="Pack, inspect, or duration-cut .sasplay v3 songs.")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_pack = sub.add_parser("pack", help="Pack 1-15 WAV files into a .sasplay archive")
    p_pack.add_argument("--id", required=True, help="Song id (lowercase letters, digits, hyphens)")
    p_pack.add_argument(
        "--protocol-version",
        default="3",
        choices=("3", "1.0.0"),
        help="Archive format version ('3' default or '1.0.0' 4-layer Runepact open protocol)",
    )
    p_pack.add_argument(
        "--scene",
        action="append",
        required=True,
        help="Scene specification: id:path.wav[:bpm[:tag1,tag2]]",
    )
    p_pack.add_argument("-o", "--output", required=True, help="Output .sasplay path")

    p_insp = sub.add_parser("inspect", help="Print JSON summary of a .sasplay archive")
    p_insp.add_argument("archive", help="Path to .sasplay file")

    p_cut = sub.add_parser("cut", help="Render an exact-duration stereo WAV cut of a .sasplay song")
    p_cut.add_argument("archive", help="Path to .sasplay file")
    p_cut.add_argument("--seconds", type=float, required=True, help="Target duration in seconds (e.g. 37.5)")
    p_cut.add_argument("-o", "--output", required=True, help="Output .wav path")

    args = parser.parse_args(argv)
    if args.cmd == "pack":
        builder = Pack(args.id)
        for spec in args.scene:
            parts = spec.split(":")
            if len(parts) > 2 and len(parts[1]) == 1 and parts[2][:1] in ("\\", "/"):
                parts[1:3] = [":".join(parts[1:3])]  # a Windows drive: C:\songs\a.wav
            if len(parts) < 2:
                raise SystemExit(f"Invalid --scene {spec!r}; expected id:path.wav[:bpm[:tags]]")
            sid, wav_path = parts[0], parts[1]
            bpm = int(parts[2]) if len(parts) >= 3 and parts[2] else 120
            tags = parts[3].split(",") if len(parts) >= 4 and parts[3] else ()
            builder.add_scene(sid, wav_path, name=sid.replace("-", " ").title(), bpm=bpm, tags=tags)
        builder.save(args.output, protocol_version=args.protocol_version)
        return 0

    if args.cmd == "inspect":
        print(json.dumps(inspect_archive(args.archive), indent=2))
        return 0

    if args.cmd == "cut":
        wav_bytes = cut_to_wav_bytes(args.archive, args.seconds)
        Path(args.output).write_bytes(wav_bytes)
        return 0

    return 1


if __name__ == "__main__":
    sys.exit(main())
