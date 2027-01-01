"""What Athanor (github.com/signalsandsorcery/athanor-packer) measures in the test song.

  cargo test -p runepact-mir --test parity -- --ignored        writes the song into target/athanor-song
  PYTHONPATH=<athanor-packer>/src python3 measure.py target/athanor-song > athanor.json

Needs numpy, scipy, librosa, soundfile and soxr. The answers are kept beside this file, so the tests do not need it.
"""
import json
import sys
from pathlib import Path

import numpy as np
from athanor_packer.mir import extract_song_mir
from athanor_packer.rhythm_and_sections import RhythmGrid, SectionSpan
from athanor_packer.stems import StemBundle

BAR = 96_000
folder = Path(sys.argv[1])


def part(name):
    return np.concatenate([np.fromfile(folder / f"{n}-{name}.f32", "<f4").reshape(-1, 2) for n in range(3)])


mix = part("mix")
bars = np.arange(0, len(mix), BAR)
grid = RhythmGrid(bpm=120.0, bpm_int=120, milli_bpm=120_000, beats_per_bar=4, meter="4/4",
                  beat_frames=np.arange(0, len(mix), BAR // 4), downbeat_frames=bars)
sections = [SectionSpan(index=n, scene_id=str(n), display_name=str(n), role="verse", cluster_id=n,
                        start_frame=n * 4 * BAR, end_frame=(n + 1) * 4 * BAR, bpm=120, length_ticks=15_360,
                        beat_frames_local=[], downbeat_frames_local=[b * BAR for b in range(4)]) for n in range(3)]
stems = StemBundle(vocals=part("vocals"), drums=part("drums"), bass=part("bass"), other=part("harmony"), backend="test")
for_all = []
for given in (stems, None):
    report = extract_song_mir(mix, grid, sections, given)
    for_all.append([{
        "lufs": s.loudness.integrated_lufs, "energy": s.energy, "density": s.density, "tension": s.tension,
        "warmth": s.warmth, "vocalWindows": s.vocal_windows_ticks, **s.drum_transient_ticks,
        "sevenths": [[c.start_tick, c.end_tick] for c in s.chords if c.quality == "dom7"],
    } for s in report.scenes])
print(json.dumps({"withStems": for_all[0], "mixOnly": for_all[1]}, indent=1))
