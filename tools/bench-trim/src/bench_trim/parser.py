"""Parser for the servo calibration bench output.

Two wire formats are supported so old captures stay parseable:

1. Legacy defmt rows (emitted live during the sweep, 2026-12-21 and
   earlier) — one row per step, prefixed with a defmt timestamp:

   ```text
   bench pan: cmd=-30.00 raw_pos=547 actual_deg=+14.37 delta=+44.37
   ```

2. Current plain-text rows (buffered during the sweep, burst after
   centring, three replay rounds) — sequenced for de-duplication:

   ```text
   BENCH_ROW 00 pan cmd=-30.00 raw_pos=547 actual_deg=14.37 delta=44.37
   ```

The parser locates the axis marker anywhere in the line and pulls the
four ``key=value`` fields by name, so it tolerates prefixes and field
format quirks (``-30`` vs ``-30.00``, ``+14.37`` vs ``14.37``). Repeated
``BENCH_ROW`` sequence numbers collapse to one step, so replay rounds
never double-count. Warn/error rows are counted as dropped steps;
``BENCH_BEGIN`` / ``BENCH_DONE`` / ``BENCH_ROUND`` banners are ignored.
"""

from __future__ import annotations

import re
from collections.abc import Iterable
from dataclasses import dataclass, field

# Shared field pattern for the four readings.
_FIELDS = (
    r"cmd=(?P<cmd>[-+]?\d+(?:\.\d+)?)\s+"
    r"raw_pos=(?P<raw>\d+)\s+"
    r"actual_deg=(?P<actual>[-+]?\d+(?:\.\d+)?)\s+"
    r"delta=(?P<delta>[-+]?\d+(?:\.\d+)?)"
)

# Legacy defmt step line, located anywhere in the row.
_LEGACY_STEP_RE = re.compile(
    r"bench\s+(?P<axis>pan|tilt):\s+" + _FIELDS
)

# Current plain-text step line with sequence number.
_PLAIN_STEP_RE = re.compile(
    r"BENCH_ROW\s+(?P<seq>\d{2})\s+"
    r"(?P<axis>pan|tilt)\s+" + _FIELDS
)

# A bench row tagged with an axis but carrying a failure marker instead
# of readings — set_pose failure, read error, or readback timeout.
_DROP_RE = re.compile(r"bench\s+(?:pan|tilt):.*(?:failed|err|timed out)")

# Any axis-tagged bench row, used to count rows that matched neither a
# step nor a known failure marker.
_AXIS_TAG_RE = re.compile(r"bench\s+(?:pan|tilt):")


@dataclass(frozen=True)
class BenchStep:
    """One parsed sweep step. ``delta_deg = actual_deg - cmd_deg``."""

    axis: str
    cmd_deg: float
    raw_pos: int
    actual_deg: float
    delta_deg: float


@dataclass
class ParseResult:
    """Outcome of parsing a bench capture.

    ``dropped`` counts axis-tagged failure rows (failed move, read error,
    timeout); ``unparsed`` counts bench-tagged rows that matched neither
    the step shape nor a known failure marker (e.g. a truncated capture).
    """

    steps: list[BenchStep] = field(default_factory=list)
    dropped: int = 0
    unparsed: int = 0
    replays: int = 0


def parse_bench_lines(lines: Iterable[str]) -> ParseResult:
    """Parse bench output rows into a :class:`ParseResult`.

    Tolerant by design: a malformed but bench-tagged row is counted as
    ``unparsed`` rather than raising, so a truncated or noisy capture
    still yields a usable suggestion from the rows that did parse.

    Plain-text rows are de-duplicated by sequence number (``replays``
    counts the duplicates), so the three replay rounds collapse to a
    single set of steps.
    """
    result = ParseResult()
    seen_seq: set[int] = set()
    for line in lines:
        m = _PLAIN_STEP_RE.search(line)
        if m is None:
            m = _LEGACY_STEP_RE.search(line)
        if m is not None:
            seq = m.groupdict().get("seq")
            if seq is not None:
                seq_int = int(seq)
                if seq_int in seen_seq:
                    result.replays += 1
                    continue
                seen_seq.add(seq_int)
            result.steps.append(
                BenchStep(
                    axis=m.group("axis"),
                    cmd_deg=float(m.group("cmd")),
                    raw_pos=int(m.group("raw")),
                    actual_deg=float(m.group("actual")),
                    delta_deg=float(m.group("delta")),
                )
            )
            continue
        if _DROP_RE.search(line):
            result.dropped += 1
            continue
        if _AXIS_TAG_RE.search(line):
            result.unparsed += 1
    return result
