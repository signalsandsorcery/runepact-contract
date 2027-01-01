"""Zero-dependency Python packer, inspector, and duration cutter for Runepact (.sasplay v3)."""

from __future__ import annotations

from array import array
from dataclasses import dataclass, field
from hashlib import sha256
import io
import json
import math
from pathlib import Path
from struct import pack as spack, unpack as sunpack
from typing import Iterable, Sequence
import wave
import zlib

from .flac import (
    CHANNELS,
    RATE,
    build_chunks_table,
    decode_flac_stereo_16,
    encode_flac_with_blocks,
)

FADE_FRAMES = 480
QUIET_FRAMES = 96
MOST_SCENES = 15
PLAIN_SCENE = 1_536_000
PLAIN_ROUTE = 5_000_000
PLAIN_PLACES = 8
TICK = RATE * 60 // 960  # 3000


def _valid_id(text: str) -> bool:
    return (
        1 <= len(text) <= 24
        and text != "silence"
        and all(c.islower() or c.isdigit() or c == "-" for c in text)
    )


def _read_audio_source(source: str | Path | bytes | Sequence[int] | array[int]) -> array[int]:
    """Load stereo 48 kHz 16-bit PCM from a WAV path, WAV bytes, or raw interleaved i16 sequence."""
    if isinstance(source, array):
        return array("h", source)
    if isinstance(source, (list, tuple)):
        return array("h", source)
    if isinstance(source, (str, Path)):
        raw = Path(source).read_bytes()
    elif isinstance(source, (bytes, bytearray, memoryview)):
        raw = bytes(source)
    else:
        raise TypeError(f"Unsupported audio source type: {type(source)!r}")

    with wave.open(io.BytesIO(raw), "rb") as wf:
        ch = wf.getnchannels()
        sw = wf.getsampwidth()
        sr = wf.getframerate()
        nframes = wf.getnframes()
        pcm_bytes = wf.readframes(nframes)

    if ch not in (1, 2):
        raise ValueError(f"Expected mono or stereo WAV, got {ch} channels")
    if sw == 2:
        samples = array("h")
        samples.frombytes(pcm_bytes)
    elif sw == 1:
        samples = array("h", ((b - 128) << 8 for b in pcm_bytes))
    elif sw == 3:
        vals = []
        for i in range(0, len(pcm_bytes), 3):
            v = int.from_bytes(pcm_bytes[i : i + 3], "little", signed=True)
            vals.append(max(-32768, min(32767, v >> 8)))
        samples = array("h", vals)
    elif sw == 4:
        vals = []
        for i in range(0, len(pcm_bytes), 4):
            v = int.from_bytes(pcm_bytes[i : i + 4], "little", signed=True)
            vals.append(max(-32768, min(32767, v >> 16)))
        samples = array("h", vals)
    else:
        raise ValueError(f"Unsupported WAV sample width: {sw} bytes")

    if ch == 1:
        stereo = array("h")
        for s in samples:
            stereo.append(s)
            stereo.append(s)
        samples = stereo

    if sr != RATE:
        # Linear stereo resample to 48 kHz so 44.1 kHz / 32 kHz / 24 kHz AI outputs pack seamlessly.
        in_frames = len(samples) // 2
        out_frames = max(1, round(in_frames * RATE / sr))
        resampled = array("h")
        ratio = (in_frames - 1) / max(1, out_frames - 1) if out_frames > 1 else 0.0
        for i in range(out_frames):
            pos = i * ratio
            idx = min(in_frames - 1, int(pos))
            nxt = min(in_frames - 1, idx + 1)
            frac = pos - idx
            for c in range(2):
                a = samples[idx * 2 + c]
                b = samples[nxt * 2 + c]
                resampled.append(int(round(a + (b - a) * frac)))
        samples = resampled

    return samples


def align_frames_to_ticks(samples: array[int], bpm: int) -> tuple[array[int], int]:
    """Align stereo sample length to an exact whole number of 960-PPQ ticks at `bpm`."""
    frames = len(samples) // CHANNELS
    ticks = max(1, round(frames * bpm / TICK))
    target_frames = round(ticks * TICK / bpm)
    # Search nearby tick counts if rounding is >= 1 frame off
    while abs(target_frames * bpm - ticks * TICK) >= bpm:
        ticks += 1
        target_frames = round(ticks * TICK / bpm)
    out = array("h", samples[: target_frames * CHANNELS])
    if len(out) < target_frames * CHANNELS:
        out.extend([0] * (target_frames * CHANNELS - len(out)))
    return out, ticks


def quiet_ends(samples: array[int], start_frame: int, end_frame: int) -> None:
    """Zero `start_frame` and `end_frame - 1` with a 2 ms (96-frame) linear ramp on each side."""
    frames = len(samples) // CHANNELS
    for middle in (start_frame, max(0, end_frame - 1)):
        lo = max(0, middle - QUIET_FRAMES)
        hi = min(frames - 1, middle + QUIET_FRAMES)
        for f in range(lo, hi + 1):
            far = abs(f - middle)
            samples[f * 2] = int(samples[f * 2] * far // QUIET_FRAMES)
            samples[f * 2 + 1] = int(samples[f * 2 + 1] * far // QUIET_FRAMES)


def auto_stay_window(samples: array[int], bpm: int, head_margin: int = FADE_FRAMES, tail_margin: int = FADE_FRAMES) -> tuple[int, int]:
    """Find a quiet beat/bar-aligned `[start, end)` repeat window inside `samples`."""
    frames = len(samples) // CHANNELS
    start_min = head_margin + QUIET_FRAMES
    end_max = frames - tail_margin - QUIET_FRAMES
    if end_max <= start_min + FADE_FRAMES:
        raise ValueError("Scene is too short for a Stay repeat window (need >= ~50 ms)")
    beat = max(FADE_FRAMES, (RATE * 60) // max(1, min(999, bpm)))
    bar = beat * 4
    avail = end_max - start_min
    span = (avail // bar) * bar if avail >= bar else ((avail // beat) * beat if avail >= beat else avail)
    step = max(32, min(2048, beat // 8))

    def seam_cost(center: int) -> int:
        lo = max(0, center - QUIET_FRAMES)
        hi = min(frames - 1, center + QUIET_FRAMES)
        return sum(abs(samples[f * 2]) + abs(samples[f * 2 + 1]) for f in range(lo, hi + 1))

    best_cost = None
    best_pair = (start_min, start_min + span)
    pos = start_min
    while pos + span <= end_max:
        cost = seam_cost(pos) + seam_cost(pos + span - 1)
        if best_cost is None or cost < best_cost:
            best_cost = cost
            best_pair = (pos, pos + span)
        pos += step
    return best_pair


def equal_power_join(from_samples: array[int] | None, to_samples: array[int] | None, frames: int = FADE_FRAMES) -> array[int]:
    """Equal-power (`cos`/`sin`) crossfade between `from_samples` tail and `to_samples` head."""
    out = array("h")
    from_frames = (len(from_samples) // 2) if from_samples is not None else 0
    to_frames = (len(to_samples) // 2) if to_samples is not None else 0
    tail_off = max(0, from_frames - frames)
    denom = max(1, frames - 1)
    for i in range(frames):
        if from_samples is None or to_samples is None:
            # Linear ramp for silence entrance/exit to match reference boundary behavior
            g_in = i / denom
            g_out = 1.0 - g_in
        else:
            phase = (i / denom) * (math.pi / 2.0)
            g_out = math.cos(phase)
            g_in = math.sin(phase)
        for c in range(2):
            a = from_samples[(tail_off + i) * 2 + c] if (from_samples is not None and tail_off + i < from_frames) else 0
            b = to_samples[i * 2 + c] if (to_samples is not None and i < to_frames) else 0
            v = int(round(a * g_out + b * g_in))
            out.append(max(-32768, min(32767, v)))
    return out


def _linear_fade(from_samples: array[int] | None, to_samples: array[int] | None, frames: int = FADE_FRAMES) -> array[int]:
    out = array("h")
    end = frames - 1
    from_off = (len(from_samples) - frames * 2) if from_samples is not None else 0
    for at in range(frames * 2):
        along = at // 2
        a = int(from_samples[from_off + at]) if from_samples is not None else 0
        b = int(to_samples[at]) if to_samples is not None else 0
        mixed = a * (end - along) + b * along
        sign = -1 if mixed < 0 else (1 if mixed > 0 else 0)
        out.append(sign * ((abs(mixed) + end // 2) // end))
    return out


def _stored_zip(entries: Sequence[tuple[str, bytes]]) -> bytes:
    """Write a deterministic stored (compression 0, unflagged) ZIP archive matching runepact-writer."""
    date = (1 << 5) | 1  # 1980-01-01
    made_by = 0x0314
    mode = 0o100644 << 16
    body = bytearray()
    central = bytearray()
    for name, payload in entries:
        name_bytes = name.encode("ascii")
        crc = zlib.crc32(payload) & 0xFFFFFFFF
        offset = len(body)
        # Local file header (30 bytes): version=20, flags=0, method=0, time=0, date=1980-01-01
        body.extend(
            spack(
                "<4sHHHHHIIIHH",
                b"PK\x03\x04",
                20,
                0,
                0,
                0,
                date,
                crc,
                len(payload),
                len(payload),
                len(name_bytes),
                0,
            )
        )
        body.extend(name_bytes)
        body.extend(payload)
        # Central directory header (46 bytes) + member name
        central.extend(
            spack(
                "<4sHHHHHHIIIHHHHHII",
                b"PK\x01\x02",
                made_by,
                20,
                0,
                0,
                0,
                date,
                crc,
                len(payload),
                len(payload),
                len(name_bytes),
                0,
                0,
                0,
                0,
                mode,
                offset,
            )
        )
        central.extend(name_bytes)
    cd_offset = len(body)
    cd_size = len(central)
    body.extend(central)
    body.extend(
        spack(
            "<4sHHHHIIH",
            b"PK\x05\x06",
            0,
            0,
            len(entries),
            len(entries),
            cd_size,
            cd_offset,
            0,
        )
    )
    return bytes(body)


@dataclass
class _SceneSpec:
    scene_id: str
    name: str
    bpm: int
    samples: array[int]
    ticks: int
    tags: list[str] = field(default_factory=list)
    energy: float | None = None
    valence: float | None = None
    beat_frames: list[int] = field(default_factory=list)
    pickup_frames: int = 0
    tail_frames: int = 0
    vendor: dict[str, object] | None = None


@dataclass
class _JoinSpec:
    from_id: str | None
    to_id: str | None
    samples: array[int]
    trim: int
    join_kind: str = "authored"


class Pack:
    """High-level Runepact v3 (`.sasplay`) archive builder for third-party audio generators."""

    def __init__(
        self,
        song_id: str,
        *,
        extensions_used: Iterable[str] = (),
        vendor: dict[str, object] | None = None,
        final_silence_frames: int = 12_000,
    ) -> None:
        if not _valid_id(song_id):
            raise ValueError(f"Invalid song_id {song_id!r}: use 1-24 lowercase letters, digits, hyphens (not 'silence')")
        self.song_id = song_id
        self.extensions_used = list(dict.fromkeys(extensions_used))
        self.vendor = vendor
        self.final_silence_frames = final_silence_frames
        self._scenes: list[_SceneSpec] = []
        self._joins: dict[tuple[str | None, str | None], _JoinSpec] = {}
        self._order: list[str] | None = None

    def add_scene(
        self,
        scene_id: str,
        audio: str | Path | bytes | Sequence[int] | array[int],
        *,
        name: str | None = None,
        bpm: int = 120,
        tags: Iterable[str] = (),
        energy: float | None = None,
        valence: float | None = None,
        beat_frames: Iterable[int] = (),
        pickup_frames: int = 0,
        tail_frames: int = 0,
        vendor: dict[str, object] | None = None,
    ) -> "Pack":
        if not _valid_id(scene_id):
            raise ValueError(f"Invalid scene_id {scene_id!r}: use 1-24 lowercase letters, digits, hyphens (not 'silence')")
        if any(s.scene_id == scene_id for s in self._scenes):
            raise ValueError(f"Duplicate scene_id {scene_id!r}")
        if len(self._scenes) >= MOST_SCENES:
            raise ValueError(f"A song supports at most {MOST_SCENES} scenes")
        if not (1 <= int(bpm) <= 999):
            raise ValueError("bpm must be between 1 and 999")
        raw = _read_audio_source(audio)
        aligned, ticks = align_frames_to_ticks(raw, int(bpm))
        self._scenes.append(
            _SceneSpec(
                scene_id=scene_id,
                name=name or scene_id,
                bpm=int(bpm),
                samples=aligned,
                ticks=ticks,
                tags=[str(t) for t in tags if str(t)],
                energy=float(energy) if energy is not None else None,
                valence=float(valence) if valence is not None else None,
                beat_frames=[int(f) for f in beat_frames if int(f) >= 0],
                pickup_frames=max(0, int(pickup_frames)),
                tail_frames=max(0, int(tail_frames)),
                vendor=vendor,
            )
        )
        return self

    def add_transition(
        self,
        from_id: str | None,
        to_id: str | None,
        audio: str | Path | bytes | Sequence[int] | array[int] | None = None,
        *,
        trim_frames: int | None = None,
        crossfade_frames: int = FADE_FRAMES,
        join_kind: str = "authored",
    ) -> "Pack":
        if from_id == to_id:
            raise ValueError("Transition endpoints must differ")
        if audio is None:
            src = next((s for s in self._scenes if s.scene_id == from_id), None) if from_id else None
            dst = next((s for s in self._scenes if s.scene_id == to_id), None) if to_id else None
            samples = equal_power_join(src.samples if src else None, dst.samples if dst else None, crossfade_frames)
            trim = crossfade_frames if trim_frames is None else int(trim_frames)
            kind = "equal-power"
        else:
            samples = _read_audio_source(audio)
            frames = len(samples) // CHANNELS
            trim = FADE_FRAMES if trim_frames is None else int(trim_frames)
            if trim > frames:
                trim = frames
            kind = join_kind
        self._joins[(from_id, to_id)] = _JoinSpec(from_id=from_id, to_id=to_id, samples=samples, trim=trim, join_kind=kind)
        return self

    def set_order(self, scene_ids: Sequence[str]) -> "Pack":
        self._order = list(scene_ids)
        return self

    def to_bytes(self) -> bytes:
        if not self._scenes:
            raise ValueError("Add at least one scene before building")
        by_id = {s.scene_id: i for i, s in enumerate(self._scenes)}
        order_ids = self._order if self._order is not None else [s.scene_id for s in self._scenes]
        order = [by_id[sid] for sid in order_ids]
        if any(order[i] == order[i + 1] for i in range(len(order) - 1)):
            raise ValueError("Arrangement order cannot repeat the same scene twice in a row")

        # Prepare Stay on the first ordered scene (copy samples so repeated to_bytes() is pure)
        scenes_pcm = [array("h", s.samples) for s in self._scenes]
        first_idx = order[0]
        in_trim = self._joins.get((None, self._scenes[first_idx].scene_id))
        out_next_id = self._scenes[order[1]].scene_id if len(order) > 1 else None
        out_trim = self._joins.get((self._scenes[first_idx].scene_id, out_next_id))
        head_m = in_trim.trim if in_trim else FADE_FRAMES
        tail_m = out_trim.trim if out_trim else FADE_FRAMES
        stay_start, stay_end = auto_stay_window(scenes_pcm[first_idx], self._scenes[first_idx].bpm, head_m, tail_m)
        quiet_ends(scenes_pcm[first_idx], stay_start, stay_end)

        sides: list[int | None] = [None, *range(len(self._scenes))]
        placed: list[tuple[int | None, int | None, str, array[int], int, str]] = []
        for f_idx in sides:
            for t_idx in sides:
                if f_idx == t_idx:
                    continue
                f_id = self._scenes[f_idx].scene_id if f_idx is not None else None
                t_id = self._scenes[t_idx].scene_id if t_idx is not None else None
                asset_id = f"{f_id or 'silence'}-to-{t_id or 'silence'}"
                given = self._joins.get((f_id, t_id))
                if given is not None:
                    jsamples = given.samples
                    trim = given.trim
                    jkind = given.join_kind
                else:
                    jsamples = _linear_fade(
                        scenes_pcm[f_idx] if f_idx is not None else None,
                        scenes_pcm[t_idx] if t_idx is not None else None,
                        FADE_FRAMES,
                    )
                    trim = FADE_FRAMES
                    jkind = "equal-power" if (f_idx is not None and t_idx is not None) else "authored"
                placed.append((f_idx, t_idx, asset_id, jsamples, trim, jkind))

        route_frames = self.final_silence_frames + (stay_end - stay_start)
        prev: int | None = None
        prev_trim = 0
        for after in [*order, None]:
            j = next(p for p in placed if p[0] == prev and p[1] == after)
            route_frames += len(j[3]) // CHANNELS
            if prev is not None:
                route_frames += (len(scenes_pcm[prev]) // CHANNELS) - prev_trim - j[4]
            prev = after
            prev_trim = j[4]

        large = (
            len(self._scenes) != 3
            or len(order) > PLAIN_PLACES
            or route_frames > PLAIN_ROUTE
            or any((len(pcm) // CHANNELS) > PLAIN_SCENE for pcm in scenes_pcm)
        )

        assets: dict[str, dict[str, object]] = {}
        encoded_members: dict[str, bytes] = {}
        all_sounds: list[tuple[str, array[int]]] = [
            *[(f"clip-{s.scene_id}", scenes_pcm[i]) for i, s in enumerate(self._scenes)],
            *[(aid, js) for (_f, _t, aid, js, _tr, _jk) in placed],
        ]
        for aid, pcm in all_sounds:
            flac_bytes, blocks = encode_flac_with_blocks(pcm)
            pin: dict[str, object] = {
                "codec": "flac",
                "frames": len(pcm) // CHANNELS,
                "path": f"audio/{aid}.flac",
                "sha256": sha256(flac_bytes).hexdigest(),
            }
            if large:
                pin["chunks"] = build_chunks_table(flac_bytes, blocks)
            assets[aid] = pin
            encoded_members[aid] = flac_bytes

        def endpoint(idx: int | None) -> dict[str, str]:
            if idx is None:
                return {"kind": "silence"}
            return {"kind": "scene", "songId": self.song_id, "sceneId": self._scenes[idx].scene_id}

        features = [
            "artist-stay-v1",
            "edited-transitions-v1",
            "one-sided-fades-v1",
            "flac-members-v1",
        ]
        if any((f is None or t is None) and tr * CHANNELS != len(js) for (f, t, _a, js, tr, _k) in placed):
            features.append("generated-entrances-v1")
        if large:
            features.append("large-archive-v1")

        scenes_manifest: dict[str, dict[str, object]] = {}
        for s in self._scenes:
            row: dict[str, object] = {
                "asset": f"clip-{s.scene_id}",
                "bpm": s.bpm,
                "displayName": s.name,
                "lengthTicks": s.ticks,
            }
            if s.tags:
                row["tags"] = s.tags
            if s.energy is not None:
                row["energy"] = max(0.0, min(1.0, s.energy))
            if s.valence is not None:
                row["valence"] = max(0.0, min(1.0, s.valence))
            if s.beat_frames:
                row["beatFrames"] = s.beat_frames
            if s.pickup_frames > 0:
                row["pickupFrames"] = s.pickup_frames
            if s.tail_frames > 0:
                row["tailFrames"] = s.tail_frames
            if s.vendor:
                row["vendor"] = s.vendor
            scenes_manifest[s.scene_id] = row

        arrangement = [
            {"instance": f"visit-{idx + 1}", "scene": self._scenes[s_idx].scene_id}
            for idx, s_idx in enumerate(order)
        ]
        directed = []
        treatments = []
        for f_idx, t_idx, aid, _js, trim, jkind in placed:
            akind = "entrance" if f_idx is None else ("exit" if t_idx is None else "crossfade")
            dt: dict[str, object] = {
                "from": endpoint(f_idx),
                "to": endpoint(t_idx),
                "asset": aid,
                "authoredKind": akind,
            }
            if jkind != "authored":
                dt["joinKind"] = jkind
            directed.append(dt)
            src_end = (len(scenes_pcm[f_idx]) // CHANNELS) if f_idx is not None else None
            treatments.append(
                {
                    "kind": "fade",
                    "from": endpoint(f_idx),
                    "to": endpoint(t_idx),
                    "overlapAsset": aid,
                    "sourceAsset": f"clip-{self._scenes[f_idx].scene_id}" if f_idx is not None else None,
                    "destinationAsset": f"clip-{self._scenes[t_idx].scene_id}" if t_idx is not None else None,
                    "sourceTrim": [src_end - trim, src_end] if src_end is not None else [0, 0],
                    "destinationTrim": [0, trim if t_idx is not None else 0],
                }
            )

        stay_scene = self._scenes[first_idx]
        stay_asset = f"clip-{stay_scene.scene_id}"
        region = [stay_start, stay_end]
        stay_obj: dict[str, object] = {
            "songId": self.song_id,
            "occurrenceId": "visit-1",
            "assetId": stay_asset,
            "assetSha256": assets[stay_asset]["sha256"],
            "localFrames": region,
            "label": f"Stay on {stay_scene.name}",
            "maxAdditionalPasses": 1,
        }
        repeat_obj: dict[str, object] = {
            "songId": self.song_id,
            "sceneId": stay_scene.scene_id,
            "occurrenceId": "visit-1",
            "assetId": stay_asset,
            "assetSha256": assets[stay_asset]["sha256"],
            "localFrames": region,
            "preparedSeams": region,
        }
        manifest: dict[str, object] = {
            "proposalVersion": 3,
            "sampleRateHz": RATE,
            "ticksPerQuarter": 960,
            "requiredFeatures": features,
            "song": {
                "id": self.song_id,
                "scenes": scenes_manifest,
                "arrangement": arrangement,
            },
            "assets": assets,
            "directedTransitions": directed,
            "edits": {
                "version": 1,
                "savedGeneration": 1,
                "treatments": treatments,
                "repeatRegions": [repeat_obj],
                "artistStay": stay_obj,
                "finalSilenceFrames": self.final_silence_frames,
            },
        }
        if self.extensions_used:
            manifest["extensionsUsed"] = self.extensions_used
        if self.vendor:
            manifest["vendor"] = self.vendor

        # Store members in hands-off play order (ARCHIVE_NOT_IN_PLAY_ORDER compliance)
        play_order: list[str] = []
        prev = None
        for after in [*order, None]:
            j = next(p for p in placed if p[0] == prev and p[1] == after)
            if j[2] not in play_order:
                play_order.append(j[2])
            if after is not None:
                cid = f"clip-{self._scenes[after].scene_id}"
                if cid not in play_order:
                    play_order.append(cid)
            prev = after
        for rem in sorted(encoded_members):
            if rem not in play_order:
                play_order.append(rem)

        zip_entries: list[tuple[str, bytes]] = [
            ("manifest.json", json.dumps(manifest, separators=(",", ":")).encode("utf-8")),
            *[(f"audio/{aid}.flac", encoded_members[aid]) for aid in play_order],
        ]
        return _stored_zip(zip_entries)

    def to_v1_open_bytes(self) -> bytes:
        """Build a 4-layer Runepact 1.0 (`protocolVersion: "1.0.0"`) Stored-ZIP `.sasplay` container."""
        if not self._scenes:
            raise ValueError("Add at least one scene before building")
        by_id = {s.scene_id: i for i, s in enumerate(self._scenes)}
        order_ids = self._order if self._order is not None else [s.scene_id for s in self._scenes]
        order = [by_id[sid] for sid in order_ids]
        if any(order[i] == order[i + 1] for i in range(len(order) - 1)):
            raise ValueError("Arrangement order cannot repeat the same scene twice in a row")

        progressive_chunk = 1_048_576
        encoded_members: list[tuple[str, bytes]] = []
        nodes: list[dict[str, object]] = []

        for s in self._scenes:
            pcm = array("h", s.samples)
            flac_bytes, _blocks = encode_flac_with_blocks(pcm)
            uri = f"audio/clip-{s.scene_id}.flac"
            digest = sha256(flac_bytes).hexdigest()
            chunks = [
                sha256(flac_bytes[off : off + progressive_chunk]).hexdigest()
                for off in range(0, len(flac_bytes), progressive_chunk)
            ]
            encoded_members.append((uri, flac_bytes))

            energy = max(0.0, min(1.0, s.energy)) if s.energy is not None else 0.5
            warmth = max(0.0, min(1.0, s.valence)) if s.valence is not None else 0.5
            beat_ticks = [
                t
                for f in s.beat_frames
                for t in [round(f * s.bpm / TICK)]
                if 0 <= t < s.ticks
            ]
            node: dict[str, object] = {
                "id": s.scene_id,
                "title": s.name,
                "milliBpm": s.bpm * 1000,
                "meter": {"numerator": 4, "denominator": 4},
                "lengthTicks": s.ticks,
                "safeLoopSpan": {"startTick": 0, "endTick": s.ticks},
                "expression": {
                    "energy": energy,
                    "density": 0.5,
                    "tension": round(max(0.0, min(1.0, energy * 0.6)), 4),
                    "warmth": warmth,
                },
                "realizations": [
                    {
                        "kind": "baked-audio",
                        "busLayout": "stereo-master",
                        "sampleRateHz": RATE,
                        "assets": [
                            {
                                "assetId": f"clip-{s.scene_id}",
                                "uri": uri,
                                "codec": "flac",
                                "firstSample": 0,
                                "trimStartFrames": s.pickup_frames,
                                "frameCount": len(pcm) // CHANNELS,
                                "sha256": digest,
                                "chunkSha256": chunks,
                            }
                        ],
                    }
                ],
            }
            if beat_ticks:
                node["occupancy"] = {"drumTransientTicks": sorted(set(beat_ticks))}
            if s.tail_frames > 0:
                node["postExitTailTicks"] = max(1, round(s.tail_frames * s.bpm / TICK))
            if s.tags:
                node["tags"] = list(s.tags)
            if s.vendor:
                node["vendor"] = s.vendor
            nodes.append(node)

        sides: list[int | None] = [None, *range(len(self._scenes))]
        edges: list[dict[str, object]] = []
        for f_idx in sides:
            for t_idx in sides:
                if f_idx == t_idx:
                    continue
                f_id = self._scenes[f_idx].scene_id if f_idx is not None else None
                t_id = self._scenes[t_idx].scene_id if t_idx is not None else None
                src_node = f_id if f_id is not None else "SILENCE"
                dst_node = t_id if t_id is not None else "SILENCE"
                edge_id = f"{f_id or 'silence'}-to-{t_id or 'silence'}"
                ref_bpm = (
                    self._scenes[f_idx].bpm
                    if f_idx is not None
                    else self._scenes[t_idx if t_idx is not None else 0].bpm
                )
                given = self._joins.get((f_id, t_id))
                overlap_frames = given.trim if given is not None else FADE_FRAMES
                overlap_ticks = max(1, round(overlap_frames * ref_bpm / TICK))

                ladder: list[dict[str, object]] = []
                if given is not None and given.join_kind != "equal-power":
                    j_flac, _j_blocks = encode_flac_with_blocks(given.samples)
                    j_uri = f"audio/{edge_id}.flac"
                    j_digest = sha256(j_flac).hexdigest()
                    j_chunks = [
                        sha256(j_flac[off : off + progressive_chunk]).hexdigest()
                        for off in range(0, len(j_flac), progressive_chunk)
                    ]
                    encoded_members.append((j_uri, j_flac))
                    ladder.append(
                        {
                            "kind": "baked-audio",
                            "busLayout": "stereo-master",
                            "sampleRateHz": RATE,
                            "assets": [
                                {
                                    "assetId": edge_id,
                                    "uri": j_uri,
                                    "codec": "flac",
                                    "firstSample": 0,
                                    "trimStartFrames": 0,
                                    "frameCount": len(given.samples) // CHANNELS,
                                    "sha256": j_digest,
                                    "chunkSha256": j_chunks,
                                }
                            ],
                        }
                    )
                ladder.append(
                    {
                        "kind": "parametric-join",
                        "curve": "linear" if (f_id is None or t_id is None) else "equal-power",
                        "overlapTicks": overlap_ticks,
                    }
                )
                edges.append(
                    {
                        "id": edge_id,
                        "from": src_node,
                        "to": dst_node,
                        "quantization": {"kind": "immediate" if f_id is None else "bar"},
                        "overlapTicks": overlap_ticks,
                        "realizations": ladder,
                    }
                )

        manifest: dict[str, object] = {
            "protocolVersion": "1.0.0",
            "workId": self.song_id,
            "title": self.song_id.replace("-", " ").title(),
            "ticksPerQuarter": 960,
            "entryNode": self._scenes[order[0]].scene_id,
            "defaultRoute": [self._scenes[idx].scene_id for idx in order],
            "nodes": nodes,
            "edges": edges,
        }
        if self.extensions_used:
            manifest["extensionsUsed"] = self.extensions_used
        if self.vendor:
            manifest["vendor"] = self.vendor

        zip_entries: list[tuple[str, bytes]] = [
            ("manifest.json", json.dumps(manifest, separators=(",", ":")).encode("utf-8")),
            *encoded_members,
        ]
        return _stored_zip(zip_entries)

    def save(self, path: str | Path, *, protocol_version: str = "3") -> Path:
        out = Path(path)
        if str(protocol_version) in ("1", "1.0", "1.0.0"):
            out.write_bytes(self.to_v1_open_bytes())
        elif str(protocol_version) == "3":
            out.write_bytes(self.to_bytes())
        else:
            raise ValueError(f"Unsupported protocol_version {protocol_version!r}; expected '3' or '1.0.0'")
        return out


def _read_stored_zip(archive_bytes: bytes) -> dict[str, bytes]:
    members: dict[str, bytes] = {}
    at = 0
    while at + 30 <= len(archive_bytes) and archive_bytes[at : at + 4] == b"PK\x03\x04":
        (_sig, _ver, _flags, method, _mt, _md, _crc, csize, _usize, nlen, elen) = sunpack(
            "<4sHHHHHIIIHH", archive_bytes[at : at + 30]
        )
        if method != 0:
            raise ValueError("Expected stored (uncompressed) ZIP archive")
        name = archive_bytes[at + 30 : at + 30 + nlen].decode("utf-8")
        body_start = at + 30 + nlen + elen
        body_end = body_start + csize
        members[name] = archive_bytes[body_start:body_end]
        at = body_end
    return members


def inspect_archive(source: str | Path | bytes) -> dict[str, object]:
    """Return a concise summary of a `.sasplay` v3 or Runepact 1.x archive."""
    raw = Path(source).read_bytes() if isinstance(source, (str, Path)) else bytes(source)
    members = _read_stored_zip(raw)
    manifest = json.loads(members["manifest.json"].decode("utf-8"))
    if isinstance(manifest.get("protocolVersion"), str) and str(manifest["protocolVersion"]).startswith("1."):
        scenes = []
        for node in manifest.get("nodes", []):
            frames = 0
            sample_rate = RATE
            for rung in node.get("realizations", []):
                if rung.get("kind") == "baked-audio" and rung.get("assets"):
                    sample_rate = int(rung.get("sampleRateHz", RATE))
                    frames = int(rung["assets"][0].get("frameCount", 0))
                    break
            bpm = round(int(node.get("milliBpm", 120_000)) / 1000)
            expr = node.get("expression", {})
            scenes.append(
                {
                    "id": node["id"],
                    "name": node.get("title", node["id"]),
                    "bpm": bpm,
                    "seconds": round(frames / max(1, sample_rate), 3),
                    "tags": node.get("tags", []),
                    "energy": expr.get("energy"),
                }
            )
        default_route = manifest.get("defaultRoute") or [n["id"] for n in manifest.get("nodes", [])]
        return {
            "songId": manifest["workId"],
            "protocolVersion": manifest["protocolVersion"],
            "bytes": len(raw),
            "extensionsRequired": manifest.get("extensionsRequired", []),
            "extensionsUsed": manifest.get("extensionsUsed", []),
            "scenes": scenes,
            "arrangement": list(default_route),
            "transitions": len(manifest.get("edges", [])),
        }

    scenes = []
    for sid, s in manifest["song"]["scenes"].items():
        asset = manifest["assets"][s["asset"]]
        scenes.append(
            {
                "id": sid,
                "name": s.get("displayName", sid),
                "bpm": s.get("bpm"),
                "seconds": round(asset["frames"] / RATE, 3),
                "tags": s.get("tags", []),
                "energy": s.get("energy"),
            }
        )
    return {
        "songId": manifest["song"]["id"],
        "proposalVersion": manifest["proposalVersion"],
        "bytes": len(raw),
        "requiredFeatures": manifest["requiredFeatures"],
        "extensionsUsed": manifest.get("extensionsUsed", []),
        "scenes": scenes,
        "arrangement": [row["scene"] for row in manifest["song"]["arrangement"]],
        "transitions": len(manifest.get("directedTransitions", [])),
    }


def cut_to_wav_bytes(source: str | Path | bytes, target_seconds: float) -> bytes:
    """Deterministically render a `.sasplay` v3 song to an exact-duration 48 kHz stereo WAV."""
    raw = Path(source).read_bytes() if isinstance(source, (str, Path)) else bytes(source)
    target_frames = max(1, round(float(target_seconds) * RATE))
    members = _read_stored_zip(raw)
    manifest = json.loads(members["manifest.json"].decode("utf-8"))
    assets_meta = manifest["assets"]
    decoded_cache: dict[str, array[int]] = {}

    def pcm_of(asset_id: str) -> array[int]:
        if asset_id not in decoded_cache:
            path = assets_meta[asset_id]["path"]
            decoded_cache[asset_id] = decode_flac_stereo_16(members[path])
        return decoded_cache[asset_id]

    treatments = manifest["edits"]["treatments"]

    def find_treatment(from_scene: str | None, to_scene: str | None) -> dict[str, object]:
        for t in treatments:
            f_ok = (from_scene is None and t["from"]["kind"] == "silence") or (
                from_scene is not None and t["from"].get("sceneId") == from_scene
            )
            t_ok = (to_scene is None and t["to"]["kind"] == "silence") or (
                to_scene is not None and t["to"].get("sceneId") == to_scene
            )
            if f_ok and t_ok:
                return t
        raise ValueError(f"Missing treatment {from_scene} -> {to_scene}")

    order = manifest["song"]["arrangement"]
    stay = manifest["edits"].get("artistStay")
    stay_occ = stay.get("occurrenceId") if isinstance(stay, dict) else None
    stay_frames = tuple(stay.get("localFrames", [0, 0])) if isinstance(stay, dict) else (0, 0)
    stay_len = max(0, int(stay_frames[1]) - int(stay_frames[0]))

    # Measure single-pass arrangement length
    base_frames = 0
    prev_scene: str | None = None
    for idx, row in enumerate(order):
        cur_scene = row["scene"]
        next_scene = order[idx + 1]["scene"] if idx + 1 < len(order) else None
        into = find_treatment(prev_scene, cur_scene)
        out_of = find_treatment(cur_scene, next_scene)
        join_len = int(assets_meta[into["overlapAsset"]]["frames"])
        enter_at = int(into["destinationTrim"][1])
        leave_at = int(out_of["sourceTrim"][0])
        base_frames += join_len + max(0, leave_at - enter_at)
        prev_scene = cur_scene
    exit_t = find_treatment(prev_scene, None)
    exit_len = int(assets_meta[exit_t["overlapAsset"]]["frames"])
    full_once = base_frames + exit_len
    repeats = math.ceil((target_frames - full_once) / stay_len) if (target_frames > full_once and stay_len > 0) else 0

    out = array("h")

    def push(pcm: array[int], start_f: int, end_f: int) -> None:
        rem = target_frames - (len(out) // 2)
        if rem <= 0 or end_f <= start_f:
            return
        take = min(rem, end_f - start_f)
        out.extend(pcm[start_f * 2 : (start_f + take) * 2])

    truncated = False
    while len(out) // 2 < target_frames:
        prev_scene = None
        for idx, row in enumerate(order):
            cur_scene = row["scene"]
            next_scene = order[idx + 1]["scene"] if idx + 1 < len(order) else None
            into = find_treatment(prev_scene, cur_scene)
            out_of = find_treatment(cur_scene, next_scene)
            j_pcm = pcm_of(into["overlapAsset"])
            push(j_pcm, 0, len(j_pcm) // 2)
            if len(out) // 2 >= target_frames:
                truncated = True
                break
            s_asset = manifest["song"]["scenes"][cur_scene]["asset"]
            s_pcm = pcm_of(s_asset)
            enter_at = int(into["destinationTrim"][1])
            leave_at = int(out_of["sourceTrim"][0])
            if row["instance"] == stay_occ and repeats > 0:
                push(s_pcm, enter_at, int(stay_frames[1]))
                while repeats > 0 and len(out) // 2 < target_frames:
                    repeats -= 1
                    push(s_pcm, int(stay_frames[0]), int(stay_frames[1]))
                push(s_pcm, int(stay_frames[1]), leave_at)
            else:
                push(s_pcm, enter_at, leave_at)
            if len(out) // 2 >= target_frames:
                truncated = True
                break
            prev_scene = cur_scene
        if truncated:
            break
        if stay_len == 0 and (len(out) // 2) + exit_len + FADE_FRAMES < target_frames:
            continue
        e_pcm = pcm_of(exit_t["overlapAsset"])
        before_e = len(out) // 2
        push(e_pcm, 0, len(e_pcm) // 2)
        if (len(out) // 2) - before_e < len(e_pcm) // 2:
            truncated = True
        break

    if truncated:
        written = len(out) // 2
        fade_len = min(2400, written)
        if fade_len > 1:
            start = written - fade_len
            denom = fade_len - 1
            for i in range(fade_len):
                gain = math.cos((i / denom) * (math.pi / 2.0))
                out[(start + i) * 2] = int(round(out[(start + i) * 2] * gain))
                out[(start + i) * 2 + 1] = int(round(out[(start + i) * 2 + 1] * gain))

    if len(out) < target_frames * 2:
        out.extend([0] * (target_frames * 2 - len(out)))

    buf = io.BytesIO()
    with wave.open(buf, "wb") as wf:
        wf.setnchannels(2)
        wf.setsampwidth(2)
        wf.setframerate(RATE)
        wf.writeframes(out.tobytes())
    return buf.getvalue()
