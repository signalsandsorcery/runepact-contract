"""Zero-dependency Python 3 reference consumer/validator for Runepact 1.0 open protocol vectors."""
from __future__ import annotations

import json
import math
from pathlib import Path
import sys
from typing import Any

SILENCE_NODE_ID = "SILENCE"
FLAC_CHUNK_ALIGNMENT = 4096
POWER_OF_TWO_DENOMS = {1, 2, 4, 8, 16, 32}


class CoreValidationError(Exception):
    def __init__(self, code: str, detail: str) -> None:
        super().__init__(f"{code}: {detail}")
        self.code = code
        self.detail = detail


def _check_unit(val: Any, label: str) -> None:
    if not isinstance(val, (int, float)) or isinstance(val, bool) or not math.isfinite(val) or val < 0.0 or val > 1.0:
        raise CoreValidationError("EXPRESSION_OUT_OF_RANGE", f"{label} must be in [0.0, 1.0]")


def _is_sha256(val: Any) -> bool:
    return isinstance(val, str) and len(val) == 64 and all(ch in "0123456789abcdefABCDEF" for ch in val)


def _validate_ladder(ladder: list[dict[str, Any]], owner: str, strict_writer: bool, has_req_ext: bool) -> None:
    if not ladder:
        raise CoreValidationError("INVALID_REALIZATION_LADDER", f"{owner} ladder empty")
    if strict_writer and not has_req_ext:
        if not any(r.get("kind") in ("baked-audio", "parametric-join") for r in ladder):
            raise CoreValidationError("INVALID_REALIZATION_LADDER", f"{owner} missing baseline fallback")
    for rung in ladder:
        kind = rung.get("kind")
        if kind == "realtime-generative":
            if int(rung.get("maxBlockLatencyMs", 0)) <= 0:
                raise CoreValidationError("INVALID_REALIZATION_LADDER", f"{owner} maxBlockLatencyMs <= 0")
        elif kind == "aot-generative":
            cond = rung.get("conditioning", {})
            if int(rung.get("leadTimeBars", 0)) <= 0 or int(cond.get("targetSpanTicks", 0)) <= 0:
                raise CoreValidationError("INVALID_REALIZATION_LADDER", f"{owner} invalid AotGenerative")
            for pt in cond.get("energyContour", []):
                _check_unit(pt.get("value"), "energyContour.value")
        elif kind == "symbolic-score":
            for note in rung.get("notes", []):
                if int(note.get("durationTicks", 0)) <= 0 or int(note.get("pitch", 255)) > 127:
                    raise CoreValidationError("INVALID_REALIZATION_LADDER", f"{owner} invalid SymbolicNote")
                _check_unit(note.get("velocity"), "SymbolicNote.velocity")
        elif kind == "baked-audio":
            assets = rung.get("assets", [])
            if int(rung.get("sampleRateHz", 0)) <= 0 or not assets:
                raise CoreValidationError("INVALID_BAKED_AUDIO_BINDING", f"{owner} invalid BakedAudio")
            for asset in assets:
                if int(asset.get("frameCount", 0)) <= 0 or not asset.get("uri") or not _is_sha256(asset.get("sha256")):
                    raise CoreValidationError("INVALID_BAKED_AUDIO_BINDING", f"{owner} invalid BakedAudioAsset")
                if asset.get("codec") == "flac" and int(asset.get("firstSample", 0)) % FLAC_CHUNK_ALIGNMENT != 0:
                    raise CoreValidationError("INVALID_BAKED_AUDIO_BINDING", f"{owner} misaligned FLAC firstSample")
        elif kind == "parametric-join":
            if rung.get("curve") == "hard-cut" and int(rung.get("overlapTicks", 0)) != 0:
                raise CoreValidationError("INVALID_REALIZATION_LADDER", f"{owner} HardCut overlap != 0")


def _validate_common(work: dict[str, Any], strict_writer: bool) -> None:
    tpq = int(work.get("ticksPerQuarter", 960))
    if tpq <= 0 or not str(work.get("workId", "")).strip():
        raise CoreValidationError("INVALID_MUSICAL_TIME", "invalid ticksPerQuarter or workId")
    nodes = work.get("nodes", [])
    if not nodes:
        raise CoreValidationError("INVALID_GRAPH_TOPOLOGY", "empty nodes")

    has_req_ext = bool(work.get("extensionsRequired"))
    node_map: dict[str, dict[str, Any]] = {}
    for node in nodes:
        nid = str(node.get("id", ""))
        if not nid or nid == SILENCE_NODE_ID or nid in node_map:
            raise CoreValidationError("INVALID_GRAPH_TOPOLOGY", f"invalid or duplicate node '{nid}'")
        node_map[nid] = node
        milli_bpm = int(node.get("milliBpm", 0))
        meter = node.get("meter", {})
        num = int(meter.get("numerator", 0))
        den = int(meter.get("denominator", 0))
        length_ticks = int(node.get("lengthTicks", 0))
        if not (1000 <= milli_bpm <= 999000) or num <= 0 or den not in POWER_OF_TWO_DENOMS or length_ticks <= 0:
            raise CoreValidationError("INVALID_MUSICAL_TIME", f"node '{nid}' invalid time/meter")
        groupings = meter.get("groupings", [])
        if groupings and (sum(groupings) != num or any(g <= 0 for g in groupings)):
            raise CoreValidationError("INVALID_MUSICAL_TIME", f"node '{nid}' invalid groupings")
        expr = node.get("expression", {"energy": 0.5, "density": 0.5, "tension": 0.25, "warmth": 0.5})
        for axis in ("energy", "density", "tension", "warmth"):
            _check_unit(expr.get(axis, 0.5), f"expression.{axis}")
        for k, v in expr.get("custom", {}).items():
            _check_unit(v, k)
        for chord in node.get("harmonicMap", {}).get("chordTimeline", []):
            if int(chord["startTick"]) >= int(chord["endTick"]) or int(chord["endTick"]) > length_ticks:
                raise CoreValidationError("INVALID_TIMELINE_WINDOW", "chord outside lengthTicks")
            _check_unit(chord.get("functionTension", 0.0), "functionTension")
        for start, end in node.get("occupancy", {}).get("vocalWindows", []):
            if start >= end or end > length_ticks:
                raise CoreValidationError("INVALID_TIMELINE_WINDOW", "vocalWindow invalid")
        for tick in node.get("occupancy", {}).get("drumTransientTicks", []):
            if tick >= length_ticks:
                raise CoreValidationError("INVALID_TIMELINE_WINDOW", "drumTransientTicks >= lengthTicks")
        _validate_ladder(node.get("realizations", []), f"node '{nid}'", strict_writer, has_req_ext)

    if work.get("entryNode") not in node_map:
        raise CoreValidationError("INVALID_GRAPH_TOPOLOGY", "unknown entryNode")

    edge_ids: set[str] = set()
    for edge in work.get("edges", []):
        eid = str(edge.get("id", ""))
        if not eid or eid in edge_ids:
            raise CoreValidationError("INVALID_GRAPH_TOPOLOGY", f"duplicate edge '{eid}'")
        edge_ids.add(eid)
        src, dst = edge.get("from"), edge.get("to")
        if src == SILENCE_NODE_ID and dst == SILENCE_NODE_ID:
            raise CoreValidationError("INVALID_GRAPH_TOPOLOGY", "SILENCE -> SILENCE")
        if src != SILENCE_NODE_ID and src not in node_map:
            raise CoreValidationError("INVALID_GRAPH_TOPOLOGY", f"unknown edge from '{src}'")
        if dst != SILENCE_NODE_ID and dst not in node_map:
            raise CoreValidationError("INVALID_GRAPH_TOPOLOGY", f"unknown edge to '{dst}'")
        quant = edge.get("quantization", {})
        if quant.get("kind") == "cue":
            cue_id = quant.get("cueId")
            if src == SILENCE_NODE_ID or cue_id not in node_map[src].get("cueMarkers", {}):
                raise CoreValidationError("UNKNOWN_CUE_MARKER", f"unknown cue '{cue_id}'")
        _validate_ladder(edge.get("realizations", []), f"edge '{eid}'", strict_writer, has_req_ext)


def verify_reader(work: dict[str, Any], supported_extensions: set[str] | None = None) -> None:
    supported = supported_extensions or set()
    if not str(work.get("protocolVersion", "")).startswith("1."):
        raise CoreValidationError("UNSUPPORTED_PROTOCOL_VERSION", "unsupported major version")
    for req in work.get("extensionsRequired", []):
        if req not in supported:
            raise CoreValidationError("UNSUPPORTED_REQUIRED_EXTENSION", req)
    _validate_common(work, strict_writer=False)


def verify_writer(work: dict[str, Any]) -> None:
    if work.get("protocolVersion") != "1.0.0":
        raise CoreValidationError("UNSUPPORTED_PROTOCOL_VERSION", "writer expects 1.0.0")
    used = set(work.get("extensionsUsed", []))
    for req in work.get("extensionsRequired", []):
        if req not in used:
            raise CoreValidationError("REQUIRED_EXTENSION_NOT_DECLARED_IN_USED", req)
    _validate_common(work, strict_writer=True)


def resolve_realization(
    ladder: list[dict[str, Any]],
    *,
    supports_rt: bool = False,
    supports_aot: bool = False,
    supports_symbolic: bool = False,
    supported_codecs: set[str] | None = None,
) -> int | None:
    codecs = supported_codecs if supported_codecs is not None else {"flac", "opus", "qoa", "wav"}
    for idx, rung in enumerate(ladder):
        kind = rung.get("kind")
        if kind == "realtime-generative" and supports_rt:
            return idx
        if kind == "aot-generative" and supports_aot:
            return idx
        if kind == "symbolic-score" and supports_symbolic:
            return idx
        if kind == "baked-audio":
            assets = rung.get("assets", [])
            if assets and all(a.get("codec") in codecs for a in assets):
                return idx
        if kind == "parametric-join":
            return idx
    return None


def _expect(fn, expected: str, label: str) -> None:
    try:
        fn()
    except CoreValidationError as exc:
        if exc.code != expected:
            raise AssertionError(f"{label}: expected {expected}, got {exc.code} ({exc.detail})") from exc
        return
    if expected != "ok":
        raise AssertionError(f"{label}: expected {expected}, got ok")


def run_conformance_suite(root: Path) -> None:
    vec_dir = root / "conformance" / "v1_open_protocol"
    for rel in (
        "golden/two_node_adaptive.json",
        "forward-compat/future_minor_and_unknown_fields.json",
        "ladder-fallback/five_rung_ladder.json",
    ):
        case = json.loads((vec_dir / rel).read_text(encoding="utf-8"))
        _expect(lambda: verify_reader(case["work"]), case["expectReader"], f"{rel}:reader")
        if "expectWriter" in case:
            _expect(lambda: verify_writer(case["work"]), case["expectWriter"], f"{rel}:writer")
        if "expectedBaselineRungIndex" in case:
            ladder = case["work"]["nodes"][0]["realizations"]
            assert resolve_realization(ladder) == case["expectedBaselineRungIndex"]
            assert (
                resolve_realization(ladder, supports_symbolic=True, supported_codecs=set())
                == case["expectedSymbolicOnlyRungIndex"]
            )

    hostile = json.loads((vec_dir / "hostile/invalid_cases.json").read_text(encoding="utf-8"))
    assert len(hostile) == 5
    for c in hostile:
        _expect(lambda w=c["work"]: verify_reader(w), c["expectReader"], c["name"])


if __name__ == "__main__":
    repo_root = Path(__file__).resolve().parent.parent
    run_conformance_suite(repo_root)
    sys.stdout.write("runepact_v1_open.py: all 4 conformance vector suites passed\n")
