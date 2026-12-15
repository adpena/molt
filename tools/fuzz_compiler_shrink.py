from __future__ import annotations

from tools.compat.backends import TirCorpus

import ast

from tools.fuzz_compiler_core import evaluate_safe_source
from tools.fuzz_compiler_types import FuzzResult


# ---------------------------------------------------------------------------
# Shrinking
# ---------------------------------------------------------------------------


def _validate_syntax(source: str) -> bool:
    """Return True if *source* parses as valid Python."""
    try:
        ast.parse(source)
        return True
    except SyntaxError:
        return False


def _shrink_program(
    oracle: tuple[str, ...],
    result: FuzzResult,
    profile: str,
    timeout: float,
    env: dict[str, str],
    tmpdir: str,
    targets: tuple[str, ...] = ("native",),
    tir_reference: TirCorpus | None = None,
) -> FuzzResult:
    """Keep the last actual execution reproducing the original observations."""
    best = result

    def reproduce(candidate: str) -> FuzzResult | None:
        if not _validate_syntax(candidate):
            return None
        probe_result = evaluate_safe_source(
            targets=targets,
            tir_reference=tir_reference,
            oracle=oracle,
            program_id=result.program_id,
            seed=result.seed,
            source=candidate,
            profile=profile,
            timeout=timeout,
            env=env,
            verbose=False,
            tmpdir=tmpdir,
        )
        if probe_result.failure_identity == result.failure_identity:
            return probe_result
        return None

    # Strategy 1: remove top-level statement blocks one at a time.
    improved = True
    while improved:
        improved = False
        lines = best.source.splitlines()
        # Identify top-level block start indices (non-empty, non-indented lines
        # that are not the final print).
        block_starts: list[int] = []
        for i, line in enumerate(lines):
            if not line.strip():
                continue
            # Top-level: first character is not whitespace.
            if line[0:1] in ("", " ", "\t"):
                continue
            block_starts.append(i)

        # Try removing each block (from end to start to preserve indices).
        for idx in reversed(block_starts):
            # Find the extent of this block (include indented continuation lines).
            end = idx + 1
            while end < len(lines):
                next_line = lines[end]
                if next_line.strip() == "":
                    end += 1
                    continue
                if next_line[0] in (" ", "\t"):
                    end += 1
                    continue
                break
            candidate_lines = lines[:idx] + lines[end:]
            candidate = "\n".join(candidate_lines) + "\n"
            if not candidate.strip():
                continue
            if (probe := reproduce(candidate)) is not None:
                best = probe
                improved = True
                break  # Restart the outer loop with the smaller program.

    return best
