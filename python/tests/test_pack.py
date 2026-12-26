"""Unit & reference-reader conformance tests for the zero-dependency Python Runepact SDK."""

from __future__ import annotations

from array import array
import io
import math
from pathlib import Path
import sys
import tempfile
import unittest
import wave

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "python"))
sys.path.insert(0, str(ROOT / "conformance" / "generator"))

from runepact import Pack, RATE, cut_to_wav_bytes, inspect_archive  # noqa: E402
import chunked_reader  # noqa: E402
import stream_reference  # noqa: E402


def _make_wav_bytes(frames: int = 96_000, freq_hz: float = 220.0, sr: int = RATE) -> bytes:
    pcm = array("h")
    for i in range(frames):
        v = int(8000 * math.sin(2.0 * math.pi * freq_hz * i / sr))
        pcm.append(v)
        pcm.append(-v // 2)
    buf = io.BytesIO()
    with wave.open(buf, "wb") as wf:
        wf.setnchannels(2)
        wf.setsampwidth(2)
        wf.setframerate(sr)
        wf.writeframes(pcm.tobytes())
    return buf.getvalue()


class PythonRunepactSdkTests(unittest.TestCase):
    def test_two_scene_pack_passes_reference_chunked_reader_and_cuts_exact_duration(self) -> None:
        pack = Pack("neon-chase", extensions_used=["runepact.scene-tags.v1"])
        pack.add_scene(
            "explore",
            _make_wav_bytes(96_017, 220.0, sr=44_100),  # non-48k + non-tick-aligned input!
            name="Explore",
            bpm=120,
            tags=["explore"],
            energy=0.35,
            beat_frames=[0, 24_000, 48_000, 72_000],
        )
        pack.add_scene(
            "combat",
            _make_wav_bytes(96_000, 330.0),
            name="Combat",
            bpm=120,
            tags=["combat"],
            energy=0.9,
        )
        pack.add_transition("explore", "combat")  # auto equal-power join
        sasplay = pack.to_bytes()

        info = inspect_archive(sasplay)
        self.assertEqual(info["songId"], "neon-chase")
        self.assertIn("large-archive-v1", info["requiredFeatures"])
        self.assertEqual(len(info["scenes"]), 2)

        with tempfile.NamedTemporaryFile(suffix=".sasplay") as tmp:
            tmp.write(sasplay)
            tmp.flush()
            # Validate against the conformance kit's own chunked & stream reference readers!
            stream_reference.inspect(Path(tmp.name))
            receipt = chunked_reader.measure(Path(tmp.name), 3)
            self.assertEqual(receipt["steps"], 3)

        cut_wav = cut_to_wav_bytes(sasplay, 5.5)
        with wave.open(io.BytesIO(cut_wav), "rb") as wf:
            self.assertEqual(wf.getframerate(), RATE)
            self.assertEqual(wf.getnchannels(), 2)
            self.assertEqual(wf.getnframes(), int(5.5 * RATE))

    def test_three_scene_plain_archive_passes_reference_reader(self) -> None:
        pack = Pack("three-way")
        for idx, sid in enumerate(["intro", "groove", "outro"]):
            pack.add_scene(sid, _make_wav_bytes(96_000, 180.0 + idx * 60), bpm=120)
        sasplay = pack.to_bytes()
        info = inspect_archive(sasplay)
        self.assertNotIn("large-archive-v1", info["requiredFeatures"])
        with tempfile.NamedTemporaryFile(suffix=".sasplay") as tmp:
            tmp.write(sasplay)
            tmp.flush()
            stream_reference.inspect(Path(tmp.name))


if __name__ == "__main__":
    unittest.main()
