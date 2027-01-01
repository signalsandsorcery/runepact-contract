# `runepact` — Python SDK & CLI for Third-Party Audio Generators

Zero-dependency Python (`>= 3.10`, standard library only) producer/inspector/cutter for `.sasplay` v3 archives matching `runepact-reader` and `runepact-writer`.

Use this package to export interactive, infinitely loopable, and duration-elastic songs from **any** Python audio pipeline — full-mix AI generators (Lyria, ElevenLabs, Stable Audio, ACE-Step, Gradio/HuggingFace Spaces), stem splitters, or DAW loop folders — with zero MIDI or layer assumptions.

## 10-Line Quickstart

```python
from runepact import Pack

pack = Pack("neon-chase")
pack.add_scene("explore", "explore.wav", name="Explore", bpm=120, tags=["explore"], energy=0.35)
pack.add_scene("combat", "combat.wav", name="Combat", bpm=120, tags=["combat"], energy=0.90)
# Optional authored/AI bridge; omitted transitions use sample-accurate equal-power fades.
pack.add_transition("explore", "combat", "riser_bridge.wav")
pack.save("neon-chase.sasplay")
```

## CLI

```bash
# Pack 1 to 15 WAV files into a verified .sasplay v3 archive:
PYTHONPATH=python python3 -m runepact pack --id neon-chase \
  --scene explore:explore.wav:120 \
  --scene combat:combat.wav:120 \
  -o neon-chase.sasplay

# Pack a 4-layer Runepact 1.0 (.sasplay) container with progressive 1-MiB chunk hashes:
PYTHONPATH=python python3 -m runepact pack --id neon-chase --protocol-version 1.0.0 \
  --scene explore:explore.wav:120 \
  --scene combat:combat.wav:120 \
  -o neon-chase-v1.sasplay

# Inspect scenes, tags, energy, and transitions (v3 or 1.x):
PYTHONPATH=python python3 -m runepact inspect neon-chase.sasplay

# Render an exact-duration stereo WAV cut (e.g. 37.5s for a Reel/video):
PYTHONPATH=python python3 -m runepact cut neon-chase.sasplay --seconds 37.5 -o reel.wav
```
