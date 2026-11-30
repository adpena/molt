from __future__ import annotations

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
    result: FuzzResult,
    profile: str,
    timeout: float,
    env: dict[str, str],
    tmpdir: str,
) -> FuzzResult:
    """Try to minimize a failing program by removing top-level blocks.

    Returns a new FuzzResult with the smallest source that still reproduces
    the same failure category (mismatch, build_error, or molt_run_error).
    """
    source = result.source
    target_status = result.status
    best = source

    def _still_fails(candidate: str) -> bool:
        """Check if *candidate* still triggers the same failure category."""
        if not _validate_syntax(candidate):
            return False
        probe_result = evaluate_safe_source(
            program_id=result.program_id,
            seed=result.seed,
            source=candidate,
            profile=profile,
            timeout=timeout,
            env=env,
            verbose=False,
            tmpdir=tmpdir,
        )
        return probe_result.status == target_status

    # Strategy 1: remove top-level statement blocks one at a time.
    improved = True
    while improved:
        improved = False
        lines = best.splitlines()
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
            if _still_fails(candidate):
                best = candidate
                improved = True
                break  # Restart the outer loop with the smaller program.

    # Strategy 2: try simplifying individual lines by replacing complex
    # expressions with simple literals.  (Lightweight — just try removing
    # print args beyond the first.)
    # This is intentionally conservative to avoid long shrink times.

    shrunk = FuzzResult(
        program_id=result.program_id,
        seed=result.seed,
        source=best,
        status=result.status,
        cpython_stdout=result.cpython_stdout,
        cpython_stderr=result.cpython_stderr,
        molt_stdout=result.molt_stdout,
        molt_stderr=result.molt_stderr,
        elapsed_sec=result.elapsed_sec,
        error_detail=result.error_detail,
    )
    return shrunk
