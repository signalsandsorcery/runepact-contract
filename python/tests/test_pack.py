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

        with tempfile.TemporaryDirectory() as td:  # Windows opens no file a second time that is still open to write
            song = Path(td) / "song.sasplay"
            song.write_bytes(sasplay)
            # Validate against the conformance kit's own chunked & stream reference readers!
            stream_reference.inspect(song)
            receipt = chunked_reader.measure(song, 3)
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
        with tempfile.TemporaryDirectory() as td:
            song = Path(td) / "song.sasplay"
            song.write_bytes(sasplay)
            stream_reference.inspect(song)

    def test_v1_open_protocol_archive_passes_writer_validator_and_cli_inspect(self) -> None:
        import json
        from runepact.__main__ import main as cli_main
        from runepact.pack import _read_stored_zip
        import runepact_v1_open

        pack = Pack("open-horizon", extensions_used=["runepact.visual_glyphs.v1"])
        pack.add_scene(
            "dawn",
            _make_wav_bytes(48_000, 220.0),
            name="Dawn",
            bpm=120,
            tags=["calm"],
            energy=0.35,
            beat_frames=[0, 24_000],
        )
        pack.add_scene(
            "surge",
            _make_wav_bytes(48_000, 330.0),
            name="Surge",
            bpm=120,
            tags=["drive"],
            energy=0.85,
        )
        pack.add_transition("dawn", "surge", _make_wav_bytes(4_800, 275.0))
        v1_bytes = pack.to_v1_open_bytes()

        members = _read_stored_zip(v1_bytes)
        manifest = json.loads(members["manifest.json"].decode("utf-8"))
        self.assertEqual(manifest["protocolVersion"], "1.0.0")
        runepact_v1_open.verify_writer(manifest)
        runepact_v1_open.verify_reader(manifest)

        info = inspect_archive(v1_bytes)
        self.assertEqual(info["songId"], "open-horizon")
        self.assertEqual(info["protocolVersion"], "1.0.0")
        self.assertEqual([s["id"] for s in info["scenes"]], ["dawn", "surge"])
        self.assertEqual(info["transitions"], 6)

        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            w1 = td_path / "a.wav"
            w2 = td_path / "b.wav"
            out = td_path / "out.sasplay"
            w1.write_bytes(_make_wav_bytes(48_000, 220.0))
            w2.write_bytes(_make_wav_bytes(48_000, 330.0))
            rc = cli_main(
                [
                    "pack",
                    "--id",
                    "cli-v1",
                    "--protocol-version",
                    "1.0.0",
                    "--scene",
                    f"a:{w1}:120:intro",
                    "--scene",
                    f"b:{w2}:120:drop",
                    "-o",
                    str(out),
                ]
            )
            self.assertEqual(rc, 0)
            cli_info = inspect_archive(out)
            self.assertEqual(cli_info["protocolVersion"], "1.0.0")
            self.assertEqual(cli_info["songId"], "cli-v1")


if __name__ == "__main__":
    unittest.main()
