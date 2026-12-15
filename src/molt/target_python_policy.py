"""Admitted language coordinates, independent of generated source-release facts.

Adding a source pin does not admit a target. This policy also bootstraps the
generators when their installed release-fact projection needs regeneration.

It also owns the version feature table (HF-1088): each row names one semantic
difference between admitted targets, the first target that has it and the
oracle that shows it. Code asks `target_python_has` and never compares a
version number; `tools/gen_host_capabilities.py` projects the table to Rust.
"""

from dataclasses import dataclass
from enum import Enum
from typing import Literal

TargetPythonShortVersion = Literal["3.12", "3.13", "3.14", "3.15"]
SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS: tuple[TargetPythonShortVersion, ...] = (
    "3.12",
    "3.13",
    "3.14",
    "3.15",
)
# The default and only Tier 1 target (owner decision 2026-11-16).
DEFAULT_TARGET_PYTHON_SHORT_VERSION: TargetPythonShortVersion = "3.15"
# Every proof tier selects only these cells; other admitted versions are
# deferred, never deleted (owner decision 2026-12-07: 3.15 first).
REQUIRED_TARGET_PYTHON_SHORT_VERSIONS: tuple[TargetPythonShortVersion, ...] = (
    DEFAULT_TARGET_PYTHON_SHORT_VERSION,
)


class TargetPythonFeature(Enum):
    """A semantic difference between admitted targets. The Rust projection
    names each variant in CamelCase."""

    FRAME_CLEAR_DESCENDING = "frame_clear_descending"
    FRAME_KEEPS_HISTORY = "frame_keeps_history"
    FRAME_RELEASES_UNSTARTED = "frame_releases_unstarted"
    GENEXPR_KEEPS_OUTER_ITERABLE = "genexpr_keeps_outer_iterable"


@dataclass(frozen=True, slots=True)
class TargetPythonFeatureRow:
    feature: TargetPythonFeature
    # The first admitted target that has the feature; every later one has it.
    first: TargetPythonShortVersion
    meaning: str
    oracle: str


TARGET_PYTHON_FEATURES: tuple[TargetPythonFeatureRow, ...] = (
    TargetPythonFeatureRow(
        TargetPythonFeature.FRAME_CLEAR_DESCENDING,
        "3.14",
        "A frame clears its evaluation stack top down, then its locals from "
        "the last slot to the first; earlier targets clear the locals first "
        "to last.",
        "Python/frame.c `_PyFrame_ClearLocals` (3.14.10, 3.15.2) walks from "
        "the stack pointer down to `localsplus`; 3.13.18 "
        "`_PyFrame_ClearExceptCode` walks forward. Probe: a function binding "
        "`a` then `b` finalizes a, b on 3.12.16/3.13.18 and b, a on "
        "3.14.10/3.15.2.",
    ),
    TargetPythonFeatureRow(
        TargetPythonFeature.FRAME_KEEPS_HISTORY,
        "3.14",
        "A frame-locals proxy write keeps the object it displaces until the "
        "frame clears; earlier targets release it during the write.",
        "Probe: `sys._getframe().f_locals['x'] = 1` displacing a finalizable "
        "object finalizes it during the write on 3.13.18 and after the write, "
        "at frame clear, on 3.14.10/3.15.2.",
    ),
    TargetPythonFeatureRow(
        TargetPythonFeature.FRAME_RELEASES_UNSTARTED,
        "3.14",
        "A task that never started releases its frame bindings when its "
        "activation exits.",
        "Witness not recovered, under test: no probe of an unstarted "
        "generator, coroutine, async generator or cancelled asyncio Task "
        "distinguishes 3.13.18 from 3.14.10/3.15.2 (2026-12-15). The row "
        "keeps the runtime's existing value.",
    ),
    TargetPythonFeatureRow(
        TargetPythonFeature.GENEXPR_KEEPS_OUTER_ITERABLE,
        "3.15",
        "A generator expression's `.0` holds the original outer iterable and "
        "its frame carries the prepared iterator on the operand stack; "
        "earlier targets pass the iterator as `.0`.",
        "Probe: `type((x for x in [1]).gi_frame.f_locals['.0'])` is "
        "`tuple_iterator` on 3.13.18/3.14.10 and `list` on 3.15.2.",
    ),
)

_FEATURE_FIRST: dict[TargetPythonFeature, tuple[int, int]] = {
    row.feature: (int(row.first.split(".")[0]), int(row.first.split(".")[1]))
    for row in TARGET_PYTHON_FEATURES
}
assert set(_FEATURE_FIRST) == set(TargetPythonFeature), "one row per feature"


def target_python_has(
    target_python: tuple[int, int], feature: TargetPythonFeature
) -> bool:
    """Whether `target_python` (major, minor) has `feature`."""
    return target_python >= _FEATURE_FIRST[feature]
