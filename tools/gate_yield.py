#!/usr/bin/env python3
"""Gate yield: what each landing gate costs and what it has caught.

Reads the proof receipts the landing executor writes under the integration
evidence root (``molt.dx.storage_path(..., "integration-receipts")``) and
reports, per gate family (``gate_family``), how often it ran, its wall and child CPU seconds,
its peak memory, and its failures split three ways:

* candidate: the gate exited nonzero and no retry of it on the same source
  commit passed;
* flake: it failed (nonzero or memory pressure) and a retry of the same gate
  on the same commit passed;
* cancelled: the executor stopped it after a sibling gate failed (no
  verdict, and no fault of its own);
* infrastructure: memory pressure, guard or runner faults without a
  passing retry.

A costly gate with no candidate failures over many landings is a postsubmit
candidate. Prior art: Google TAP and Meta's predictive test selection keep
this per-test record and demote costly tests that never catch a defect.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from collections.abc import Sequence
from dataclasses import dataclass, field
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

ROOT = bind_repository_imports(__file__)
# Options whose value names this run's nodes (molt_dev_policy cohorts and
# the landing's test-level reruns).
_PER_RUN_OPTIONS = (
    "--molt-skip-selection=",
    "--molt-run-nodes=",
    "--molt-skip-nodes=",
)


@dataclass
class GateYield:
    command: str
    runs: int = 0
    seconds: float = 0.0
    cpu_seconds: float = 0.0
    peak_rss_bytes: int = 0
    candidate: int = 0
    flake: int = 0
    cancelled: int = 0
    infrastructure: int = 0
    # Runs whose tree passed its declared share (the declaration is low).
    share_overruns: int = 0
    commits: set[str] = field(default_factory=set)

    def record(self) -> dict[str, object]:
        return {
            "command": self.command,
            "runs": self.runs,
            "seconds": round(self.seconds, 1),
            "cpu_seconds": round(self.cpu_seconds, 1),
            "peak_rss_bytes": self.peak_rss_bytes,
            "candidate_failures": self.candidate,
            "flakes": self.flake,
            "cancelled": self.cancelled,
            "infrastructure_failures": self.infrastructure,
            "share_overruns": self.share_overruns,
            "commits": len(self.commits),
        }


def _python_argv(argv: Sequence[object]) -> list[str]:
    parts = [str(part) for part in argv]
    if parts and Path(parts[0]).name.startswith("python"):
        parts[0] = "python"
    return parts


def gate_command(argv: Sequence[object]) -> str:
    """One gate run's identity across landings: its argv after the
    interpreter path, as ``gate_cost_key`` normalises it (commit ids)."""
    from tools.molt_dev_gates import gate_cost_key

    return gate_cost_key(_python_argv(argv)).replace("\0", " ")


def gate_family(argv: Sequence[object]) -> str:
    """The gate family a yield decision moves: ``gate_command`` without the
    per-run test targets a Python program takes after its script or module
    (pytest cohorts, differential programs) and the per-run node options.
    A ``/bin/sh -c`` gate keeps its whole command string."""
    parts = _python_argv(argv)
    if parts[:1] == ["python"] and len(parts) > 1:
        program = 3 if parts[1] == "-m" else 2
        parts = parts[:program] + [
            word
            for word in parts[program:]
            if not word.startswith(("tests/", *_PER_RUN_OPTIONS))
        ]
    return gate_command(parts)


def _is_exit(reason: object) -> bool:
    return isinstance(reason, str) and reason.startswith("exit ")


def gate_yields(receipts: list[tuple[Path, dict]]) -> list[GateYield]:
    """Aggregate receipts, given as (path, payload), most costly first."""
    from tools.proof_plan import MEMORY_PRESSURE

    passed_retries: set[tuple[str, str]] = set()
    for path, payload in receipts:
        if "retry" not in path.name:
            continue
        for command in payload.get("commands", ()):
            if command.get("failure_reason") is None:
                key = gate_command(command.get("argv", ()))
                passed_retries.add((str(payload.get("source_commit")), key))
    gates: dict[str, GateYield] = {}
    for _path, payload in receipts:
        source = str(payload.get("source_commit"))
        for command in payload.get("commands", ()):
            key = gate_command(command.get("argv", ()))
            family = gate_family(command.get("argv", ()))
            gate = gates.setdefault(family, GateYield(family))
            gate.runs += 1
            gate.seconds += float(command.get("duration_seconds") or 0.0)
            gate.cpu_seconds += float(command.get("child_cpu_seconds") or 0.0)
            gate.peak_rss_bytes = max(
                gate.peak_rss_bytes, int(command.get("peak_rss_bytes") or 0)
            )
            gate.commits.add(source)
            gate.share_overruns += command.get("share_overrun") is not None
            reason = command.get("failure_reason")
            if reason is None:
                continue
            retried = (source, key) in passed_retries
            if retried and (_is_exit(reason) or reason.startswith(MEMORY_PRESSURE)):
                gate.flake += 1
            elif _is_exit(reason):
                gate.candidate += 1
            elif reason == "executor cancellation":
                gate.cancelled += 1
            else:
                gate.infrastructure += 1
    return sorted(gates.values(), key=lambda gate: -gate.seconds)


def load_receipts(directory: Path) -> list[tuple[Path, dict]]:
    receipts = []
    for path in sorted(directory.glob("*.json")):
        try:
            payload = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        if isinstance(payload, dict) and isinstance(payload.get("commands"), list):
            receipts.append((path, payload))
    return receipts


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    parser.add_argument(
        "--evidence",
        type=Path,
        help="integration receipts directory (default: this checkout's)",
    )
    parser.add_argument("--top", type=int, default=25)
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    directory = args.evidence
    if directory is None:
        from molt.dx import storage_path

        directory = storage_path(ROOT, "integration-receipts", os.environ)
    gates = gate_yields(load_receipts(directory))
    if args.json:
        print(json.dumps([gate.record() for gate in gates], indent=1))
        return 0
    total = sum(gate.seconds for gate in gates) or 1.0
    print(
        f"{'hours':>6} {'share':>6} {'runs':>5} {'cand':>4} {'flake':>5} "
        f"{'cancl':>5} {'infra':>5} {'overrun':>7}  gate"
    )
    for gate in gates[: args.top]:
        print(
            f"{gate.seconds / 3600:6.1f} {100 * gate.seconds / total:5.1f}% "
            f"{gate.runs:5d} {gate.candidate:4d} {gate.flake:5d} "
            f"{gate.cancelled:5d} {gate.infrastructure:5d} {gate.share_overruns:7d}  "
            f"{gate.command[:110]}"
        )
    print(
        f"gate-yield: {len(gates)} gates, {total / 3600:.1f} gate-hours in {directory}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
