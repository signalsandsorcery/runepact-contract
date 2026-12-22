"""Approve-time bridge level.

Approve only ever LOWERS a bridge. A bridge more than 1 LU louder than BOTH neighbours (in practice a
breakdown, about -1.65 dB) gets minus the mean of its two edge deltas baked into its PCM16. A bridge quieter than both
is never raised: raising belongs to per-type level targets set by ear. When its mean deficit is over 6 LU
it is flagged "much quieter than its scenes: listen". A riser or sweep whose level changes across it is flagged as an
arc, never trimmed.
- Edge deltas (/827): BS.1770 short-term loudness (3 s, K-weighted, both channels, filters warmed on the
  0.5 s before) of the bridge's first 3 s against the context's 3 s before the gap, and of its last 3 s against the
  context's 3 s after it. None next to silence (below -70 LUFS) or where a side is shorter than 3 s.
- True peak, reported, never a refusal: the bridge's, after its gain, against the song's own ceiling, the louder
  of -1 dBTP and the hotter kept side of the context (the neighbouring scenes as the approve step sees them). The
  -1 dBTP guard bounds only a gain approve adds; approve adds none now, so scene and Lyria peaks pass untouched.
  Meter: 4x oversampled (Kaiser-windowed sinc, 48 taps a phase) around every sample within 3 dB of the peak; the
  context sides use the same kernels around each local maximum within 3 dB, which reads the same values faster.
- The gain is applied as round(sample x 10^(gain/20)), rounded half to even and held to PCM16.
These meters are ports of the mixer's (`p232-option-audition.py` at 159812bf), so the two agree.
"""

from array import array
import math
import sys

RATE = 48_000
FULL_SCALE = 32_768
FLAG_LU = 1.0
CEILING_DBTP = -1.0
WINDOW = 3 * RATE
WARMUP = RATE // 2
K_WEIGHTING = (((1.53512485958697, -2.69169618940638, 1.19839281085285), (-1.69065929318241, 0.73248077421585)),
               ((1.0, -2.0, 1.0), (-1.99004745483398, 0.99007225036621)))


def channels(pcm):
    """(left, right) sample lists of interleaved little-endian PCM16."""
    data = array("h", pcm)
    if sys.byteorder != "little":
        data.byteswap()
    return list(data[0::2]), list(data[1::2])


def loudness(chans, start, frames, warmup=WARMUP):
    total = 0.0
    first = max(0, start - warmup)
    for channel in chans:
        x = [v / FULL_SCALE for v in channel[first:start + frames]]
        for (b0, b1, b2), (a1, a2) in K_WEIGHTING:
            y, x1, x2, y1, y2 = [0.0] * len(x), 0.0, 0.0, 0.0, 0.0
            for i, v in enumerate(x):
                out = b0 * v + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2
                x2, x1, y2, y1 = x1, v, y1, out
                y[i] = out
            x = y
        window = x[start - first:]
        total += sum(v * v for v in window) / max(1, len(window))
    return -math.inf if total <= 0 else -0.691 + 10 * math.log10(total)


def _bessel_i0(x):
    total, term, k = 1.0, 1.0, 1
    while term > 1e-12 * total:
        term *= (x / (2 * k)) ** 2
        total += term
        k += 1
    return total


def true_peak_dbtp(chans, extrema_only=False):
    """dBTP; with extrema_only, the kernels run only around local maxima of |x| (the scene and context reports)."""
    half = 24
    kernels = []
    for phase in range(4):
        frac = phase / 4
        taps = []
        for j in range(-half + 1, half + 1):
            x = j - frac
            sinc = 1.0 if x == 0 else math.sin(math.pi * x * 0.95) / (math.pi * x * 0.95)
            r = x / half
            taps.append(sinc * _bessel_i0(8.0 * math.sqrt(max(0.0, 1 - r * r))) / _bessel_i0(8.0))
        total = sum(taps)
        kernels.append([v / total for v in taps])
    best = 0.0
    for channel in chans:
        peak = max((abs(v) for v in channel), default=0)
        if not peak:
            continue
        best = max(best, peak)
        if extrema_only:
            floor, count, places = peak / 1.4125, len(channel), set()
            for i in range(1, count - 1):
                v = abs(channel[i])
                if v >= floor and v >= abs(channel[i - 1]) and v >= abs(channel[i + 1]):
                    places.update(k for k in (i - 2, i - 1, i, i + 1) if half <= k < count - half)
        else:
            places = (i for i, v in enumerate(channel)
                      if abs(v) >= peak / 1.4125 and half <= i < len(channel) - half)
        for i in places:
            window = channel[i - half + 1:i + half + 1]
            for kernel in kernels[1:]:
                best = max(best, abs(sum(a * b for a, b in zip(window, kernel))))
    return 20 * math.log10(best / FULL_SCALE) if best else -math.inf


def edge_deltas(context, bridge, gap):
    """(in, out) in LU: the bridge's first and last 3 s against the context's 3 s before and after the gap."""
    first, stop = gap
    if first < WINDOW or len(context[0]) - stop < WINDOW or len(bridge[0]) < WINDOW:
        return None, None
    before, after = loudness(context, first - WINDOW, WINDOW), loudness(context, stop, WINDOW)
    start, end = loudness(bridge, 0, WINDOW), loudness(bridge, len(bridge[0]) - WINDOW, WINDOW)
    delta = lambda a, b: None if a < -70 or b < -70 else round(a - b, 2)
    return delta(start, before), delta(end, after)


QUIET_FLAG_LU = 6.0
QUIET_WORDS = "much quieter than its scenes: listen"


def decide(deltas):
    """The rule: (gainDb, decision words, flagged). Never a positive gain."""
    a, b = deltas
    if a is None or b is None:
        return 0.0, "not measured: a side is silent or shorter than 3 s", False
    if a * b <= 0 or min(abs(a), abs(b)) <= FLAG_LU:
        if max(abs(a), abs(b)) > FLAG_LU:
            return 0.0, "flagged, not trimmed: a level arc (a riser or sweep's change is its point)", True
        return 0.0, "within 1 LU of a neighbour: kept as it is", False
    if a < 0:
        if -(a + b) / 2 > QUIET_FLAG_LU:
            return 0.0, QUIET_WORDS, True
        return 0.0, "quieter than both neighbours: kept (approve never raises a bridge)", False
    return round(-(a + b) / 2, 2), "lowered: louder than both neighbours by more than 1 LU", False


def apply_gain(pcm, gain_db):
    if not gain_db:
        return pcm
    factor = 10 ** (gain_db / 20)
    data = array("h", pcm)
    if sys.byteorder != "little":
        data.byteswap()
    out = array("h", (max(-32768, min(32767, round(v * factor))) for v in data))
    if sys.byteorder != "little":
        out.byteswap()
    return out.tobytes()


def level(context_pcm, bridge_pcm, gap):
    """The receipt's `level` block and the bridge PCM16 to write."""
    context, bridge = channels(context_pcm), channels(bridge_pcm)
    deltas = edge_deltas(context, bridge, gap)
    gain, decision, flagged = decide(deltas)
    out = apply_gain(bridge_pcm, gain)
    first, stop = gap
    peak = true_peak_dbtp(channels(out))
    side_peak = max(true_peak_dbtp([channel[:first] for channel in context], extrema_only=True),
                    true_peak_dbtp([channel[stop:] for channel in context], extrema_only=True))
    ceiling = max(CEILING_DBTP, side_peak)
    rounded = lambda value: round(value, 2) if value > -math.inf else None
    block = {"edgeLu": {"in": deltas[0], "out": deltas[1]}, "gainDb": gain, "decision": decision, "flagged": flagged,
             "truePeakDbtp": rounded(peak), "contextTruePeakDbtp": rounded(side_peak),
             "ceilingDbtp": rounded(ceiling), "overCeiling": peak > ceiling}
    return block, out
