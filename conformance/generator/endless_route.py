"""The first N steps of an endless performance of one .sasplay, version 2 or 3. A reference, not a player.

A port of an earlier `endless-route.py`, which reads only
version 2 WAV members. This one reads both versions through stream_reference.py's checks (every member's sha256,
the format gate, the FLAC profile and its checked decode), then lists the same route with the same digests, so a
version 2 and a version 3 archive of one song give the same chain.

A step is one scene: the join into it, then the scene's own audio up to its next join. Step 1 starts with the
authored entrance. --stop ends the last step with its authored exit. The order loops and is never random: the song's
arrangement, or --order. When it ends on the scene it starts with (A, B, A), the two meet at that scene's own loop
seam, under the rule (stream_reference.self_seam): literal when clean, the packager's 480-frame default fade
when the jump is larger than every step inside the scene.

Each step's digest covers its own PCM16: SHA-256 of the join's audio then the scene's span. `chain` is
SHA-256(previous chain + step digest), both as hexadecimal text, starting from no text. The route's audio is never
built.
"""

import argparse
from hashlib import sha256
import json
from pathlib import Path
import sys
from zipfile import ZipFile

from flac_codec import FlacError, decode
from stream_reference import inspect, self_seam
from wav_folder import Refusal

MAX_STEPS = 1_000_000


def looped(order):
    if not order or any(first == second for first, second in zip(order, order[1:])):
        raise Refusal("the order needs a scene, and never the same scene twice in a row")
    while True:
        yield from order


class Song:
    def __init__(self, path):
        receipt = inspect(path)                                   # every check first: refuses a changed archive
        self.archive_sha256 = receipt["archiveSha256"]
        with ZipFile(path) as archive:
            manifest = json.loads(archive.read("manifest.json"))
            self.version = manifest["proposalVersion"]
            self.data = {}
            for asset, pin in manifest["assets"].items():
                data = archive.read(pin["path"])
                self.data[asset] = memoryview(decode(data) if pin.get("codec") == "flac" else data[44:])
        name = lambda end: "silence" if end["kind"] == "silence" else end["sceneId"]
        self.scenes = {scene: row["asset"] for scene, row in manifest["song"]["scenes"].items()}
        self.order = [row["scene"] for row in manifest["song"]["arrangement"]]
        self.joins = {}
        for row in manifest["edits"]["treatments"]:
            pair = name(row["from"]), name(row["to"])
            if pair in self.joins:
                raise Refusal(f"two treatments for {pair[0]} to {pair[1]}")
            self.joins[pair] = row
        self.known, self.seams = {}, {}

    def join(self, source, target):
        if source == target:
            report, audio = self.loop_seam(source)
            return {"sourceTrim": report["sourceTrim"], "destinationTrim": report["destinationTrim"]}, audio
        if (source, target) not in self.joins:
            raise Refusal(f"the song has no join from {source} to {target}")
        row = self.joins[source, target]
        return row, self.data[row["overlapAsset"]] if row.get("overlapAsset") else b""

    def wrap(self, order):
        if order[-1] == order[0]:
            return "loop-seam"
        row, audio = self.join(order[-1], order[0])
        edge, frames = row["destinationTrim"][1], len(audio) // 4
        return ("bridge" if edge < frames else "cut" if row["kind"] == "cut" else
                "default-fade" if frames == 480 else "fade")

    def loop_seam(self, scene):
        if scene not in self.seams:
            self.seams[scene] = self_seam(bytes(self.data[self.scenes[scene]]))
        return self.seams[scene]

    def seam_report(self, scene):
        report = self.loop_seam(scene)[0]
        return {"loopSeam": "jump" if report["flag"] else "clean", "seamFadeFrames": report["destinationTrim"][1],
                "seamStep": report["jump"], "largestInnerStep": report["largestInnerStep"]}

    def step(self, before, scene, after):
        key = before, scene, after
        if key not in self.known:
            body = self.data[self.scenes[scene]]
            into, audio = self.join(before, scene)
            start, end = into["destinationTrim"][1], self.join(scene, after)[0]["sourceTrim"][0]
            if not 0 <= start <= end <= len(body) // 4:
                raise Refusal(f"the joins around {scene} (from {before}, to {after}) leave it no valid span")
            digest = sha256(audio)
            digest.update(body[4 * start:4 * end])
            self.known[key] = len(audio) // 4, end - start, digest.hexdigest()
        return self.known[key]

    def route(self, steps, order=None, stop=False):
        if type(steps) is not int or not 1 <= steps <= MAX_STEPS:
            raise Refusal(f"steps must be 1 to {MAX_STEPS}")
        unknown = [name for name in order or () if name not in self.scenes]
        if unknown:
            raise Refusal(f"the song has no scene {unknown[0]}")
        names = looped(order or self.order)
        before, scene, at, chain = "silence", next(names), 0, ""
        for number in range(1, steps + 1):
            after = "silence" if stop and number == steps else next(names)
            join, own, digest = self.step(before, scene, after)
            chain = sha256((chain + digest).encode()).hexdigest()
            yield {"step": number, "scene": scene, "joinFrom": before, "startFrame": at, "joinFrames": join,
                   "sceneFrames": own, "pcmSha256": digest, "chain": chain}
            at += join + own
            before, scene = scene, after
        if stop:
            audio = self.join(before, "silence")[1]
            digest = sha256(audio).hexdigest()
            yield {"step": "exit", "scene": "silence", "joinFrom": before, "startFrame": at,
                   "joinFrames": len(audio) // 4, "sceneFrames": 0, "pcmSha256": digest,
                   "chain": sha256((chain + digest).encode()).hexdigest()}


def listing(path, steps, order=None, stop=False):
    """The report main prints: every step, the wrap and the final chain."""
    song = Song(path)
    order = list(order) if order else song.order
    rows = list(song.route(steps, order, stop))
    last = rows[-1]
    plays = {}
    for row in rows:
        if row["step"] != "exit":
            plays[row["scene"]] = plays.get(row["scene"], 0) + 1
    wrap = {"wrapJoin": song.wrap(order)}
    if wrap["wrapJoin"] == "loop-seam":
        wrap.update(song.seam_report(order[0]))
    return {"status": "listed", "archiveSha256": song.archive_sha256, "formatVersion": song.version,
            "order": order, "steps": steps, "stopped": stop,
            "frames": last["startFrame"] + last["joinFrames"] + last["sceneFrames"], "plays": plays, **wrap,
            "chain": last["chain"], "route": rows}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("archive", type=Path, help="a .sasplay file")
    parser.add_argument("--steps", type=int, required=True, help="how many scenes to go through")
    parser.add_argument("--order", help="an authored order to loop instead of the arrangement, such as a,b,a")
    parser.add_argument("--stop", action="store_true", help="the listener stops during the last step")
    args = parser.parse_args(argv)
    try:
        report = listing(args.archive, args.steps, args.order.split(",") if args.order else None, args.stop)
    except (OSError, ValueError, KeyError, FlacError, Refusal) as error:
        print(json.dumps({"status": "refused", "problem": f"{type(error).__name__}: {error}"}, indent=2))
        return 2
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    from lf_output import lf_stdout
    lf_stdout()
    raise SystemExit(main())
