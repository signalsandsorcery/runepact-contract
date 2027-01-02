"""The kit's own tests: that its guide is true, and that `check` finds a fault instead of passing over it.

    python3 -EB conformance/tests/test_conformance_kit.py                      # seconds, without a kit
    SASPLAY_KIT=KIT_DIR python3 -EB conformance/tests/test_conformance_kit.py   # all of them, with a kit that `make` wrote
"""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import wave

CONFORMANCE = Path(__file__).resolve().parents[1]
GENERATOR = CONFORMANCE / "generator"
sys.path.insert(0, str(GENERATOR))

import conformance_kit  # noqa: E402
from large_archive import LARGE_JOIN_FRAMES, carried, package_large  # noqa: E402
from stream_reference import inspect  # noqa: E402
from wav_folder import Refusal  # noqa: E402

KIT = os.environ.get("SASPLAY_KIT")
README = (CONFORMANCE / "README.md").read_text(encoding="utf-8")


def run(*arguments):
    return subprocess.run([sys.executable, "-EB", str(GENERATOR / "conformance_kit.py"), *map(str, arguments)],
                          capture_output=True, text=True, timeout=300)


class Folder(unittest.TestCase):
    def setUp(self):
        held = tempfile.TemporaryDirectory()
        self.addCleanup(held.cleanup)
        self.folder = Path(held.name)


class CommandLine(Folder):
    def test_help_names_both_commands_and_what_they_take(self):
        for asked, words in ((["-h"], ("make", "check", "expected.json")), (["make", "-h"], ("NEW_DIR", "52 songs")),
                             (["check", "-h"], ("KIT_DIR", "expected.json"))):
            with self.subTest(asked):
                said = run(*asked)
                self.assertEqual(said.returncode, 0, said.stderr)
                for word in words:
                    self.assertIn(word, said.stdout)

    def test_without_a_command_it_says_how_to_use_it(self):
        said = run()
        self.assertEqual(said.returncode, 2)
        self.assertIn("usage:", said.stderr)

    def test_check_of_a_folder_without_a_kit_says_to_make_one(self):
        said = run("check", self.folder)
        self.assertEqual(said.returncode, 2)
        self.assertIn("first run make", said.stderr)
        self.assertNotIn("Traceback", said.stderr)

    def test_make_leaves_a_folder_that_exists_alone(self):
        (self.folder / "mine.txt").write_text("mine", encoding="utf-8")
        said = run("make", self.folder)
        self.assertEqual(said.returncode, 2)
        self.assertIn("choose a new folder", said.stdout)
        self.assertEqual([path.name for path in self.folder.iterdir()], ["mine.txt"])


class LongBridges(Folder):
    def packed(self, frames):
        """Two silent scenes of a bar at 120 BPM, and a bridge that makes a join of `frames`."""
        bridges = self.folder / "bridges"
        bridges.mkdir()
        for path, length in ((self.folder / "A.wav", 96_000), (self.folder / "B.wav", 96_000),
                             (bridges / "A-to-B.wav", frames - carried(("a", "b")))):
            with wave.open(str(path), "wb") as clip:
                clip.setparams((2, 2, 48_000, 0, "NONE", ""))
                clip.writeframes(bytes(length * 4))
        song = self.folder / "song.sasplay"
        package_large(self.folder, 120, song, bridge_directory=bridges, region=(4_800, 90_000))
        return song

    def test_the_longest_bridge_of_a_large_song_is_packed_and_read(self):
        inspect(self.packed(LARGE_JOIN_FRAMES))

    def test_one_frame_more_is_refused(self):
        with self.assertRaisesRegex(Refusal, "a bridge is"):
            self.packed(LARGE_JOIN_FRAMES + 1)


class Guide(unittest.TestCase):
    def test_the_numbers_of_songs_are_the_kits(self):
        plays, refusals = len(conformance_kit.PLAYS), len(conformance_kit.REFUSALS)
        self.assertIn(f"writes {plays + refusals} songs", README)
        self.assertIn(f"**{plays} songs that play**", README)
        self.assertIn(f"**{refusals} songs that are refused**", README)
        names = [*conformance_kit.PLAYS, *(row[0] for row in conformance_kit.REFUSALS)]
        self.assertEqual(len(set(names)), len(names), "two songs of the kit have one name")

    def test_the_limits_are_told_as_they_are(self):
        told = re.search(r"- \*\*`limits`\*\*:.*?(?=\n- )", README, re.S)[0]
        self.assertEqual(sorted(re.findall(r"play-[a-z0-9-]+\.sasplay", told)), sorted(conformance_kit.LIMIT_SONGS))
        self.assertEqual(len(re.search(r"limit \((.*?)\)", told, re.S)[1].split(",")), len(conformance_kit.LIMIT_NAMES))

    def test_every_code_of_the_kit_has_a_sentence_for_the_listener(self):
        rows = re.findall(r"^\| (`[A-Z_`, ]+`) \| (.+) \|$", README, re.M)
        told = {code for codes, _ in rows for code in re.findall(r"[A-Z_]+", codes)}
        codes = {row[3] for row in conformance_kit.REFUSALS} | {conformance_kit.LIMIT_CODE}
        self.assertEqual(sorted(codes - told), [])


@unittest.skipUnless(KIT, "SASPLAY_KIT names no kit")
class Check(Folder):
    """A small kit of two songs out of the real one, with one thing wrong in it."""

    PLAYS, REFUSED = "play-v3.sasplay", next(row[0] for row in conformance_kit.REFUSALS
                                             if row[3] == "SCENE_COUNT_OUT_OF_RANGE")

    def setUp(self):
        super().setUp()
        expected = json.loads((Path(KIT) / "expected.json").read_text(encoding="utf-8"))
        expected["songs"] = [row for row in expected["songs"] if row["file"] in (self.PLAYS, self.REFUSED)]
        del expected["limits"]              # they ask for every song that plays
        self.expected = expected
        for row in expected["songs"]:
            shutil.copyfile(Path(KIT) / row["file"], self.folder / row["file"])

    def row(self, name):
        return next(row for row in self.expected["songs"] if row["file"] == name)

    def problems(self):
        (self.folder / "expected.json").write_text(json.dumps(self.expected), encoding="utf-8")
        return conformance_kit.check(self.folder)

    def test_a_sound_kit_has_no_problems(self):
        self.assertEqual(self.problems(), [])

    def test_a_damaged_song_is_reported_and_the_rest_still_read(self):
        path = self.folder / self.PLAYS
        body = bytearray(path.read_bytes())
        body[len(body) // 2] ^= 1
        path.write_bytes(body)
        self.row(self.REFUSED)["expect"] = "play"
        found = self.problems()
        self.assertEqual(len(found), 2, found)
        self.assertIn(f"{self.PLAYS}: not the kit's bytes", found)

    def test_a_reader_that_answers_otherwise_is_reported(self):
        for name, change, word in (
                (self.PLAYS, lambda row: row["route"].update(chain="0" * 64), "route"),
                (self.PLAYS, lambda row: row.update(firstAudioAtByte=row["firstAudioAtByte"] + 1), "firstAudioAtByte"),
                (self.REFUSED, lambda row: row.update(expect="ARCHIVE_MALFORMED"), "expect"),
                (self.REFUSED, lambda row: row.update(message="other words"), "message")):
            with self.subTest(word):
                kept = json.dumps(self.expected)
                change(self.row(name))
                found = self.problems()
                self.expected = json.loads(kept)
                self.assertEqual(len(found), 1, found)
                self.assertTrue(found[0].startswith(f"{name}: {word} differ"), found)

    def test_the_command_ends_with_1_when_a_song_differs(self):
        self.row(self.REFUSED)["message"] = "other words"
        self.problems()
        said = run("check", self.folder)
        self.assertEqual(said.returncode, 1, said.stderr)
        self.assertFalse(json.loads(said.stdout)["conforms"])


if __name__ == "__main__":
    unittest.main()
