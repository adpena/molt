#!/usr/bin/env python3
"""Compose bounded subagent assignments under the canonical AGENTS.md policy.

Use --task-file or --task-text with --bounds bounds.json. Every DispatchBounds
field is required; owned_paths is the starting aperture (empty means read only),
reserved_paths names other lanes' paths, and proof_commands adds extras to the
standard proof families. Choose optional sections by deliverable with --sections.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
import sys
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from tools import subagent_contract as sc  # noqa: E402


@dataclass(frozen=True)
class DispatchBounds:
    outcome: str
    deliverable: str
    integration_owner: str
    proof_owner: str
    owned_paths: tuple[str, ...]
    reserved_paths: tuple[str, ...]
    proof_commands: tuple[str, ...]
    stop_when: str

    def __post_init__(self) -> None:
        for name in (
            "outcome",
            "deliverable",
            "integration_owner",
            "proof_owner",
            "stop_when",
        ):
            value = getattr(self, name)
            if not isinstance(value, str) or not value.strip():
                raise ValueError(f"{name} must be explicit and nonempty")
        for name in ("owned_paths", "reserved_paths", "proof_commands"):
            value = getattr(self, name)
            if not isinstance(value, tuple) or any(
                not isinstance(item, str) or not item.strip() for item in value
            ):
                raise ValueError(
                    f"{name} must be an explicit tuple of nonempty strings"
                )

    @classmethod
    def from_payload(cls, payload: dict) -> DispatchBounds:
        if not isinstance(payload, dict):
            raise ValueError("dispatch bounds must be a JSON object")
        fields = dict(payload)
        for name in ("owned_paths", "reserved_paths", "proof_commands"):
            if not isinstance(fields.get(name), list):
                raise ValueError(f"{name} must be an explicit JSON array")
            fields[name] = tuple(fields[name])
        return cls(**fields)

    def render(self) -> str:
        return "\n".join(
            (
                "Follow the assigned checkout's AGENTS.md.",
                f"User outcome: {self.outcome}",
                f"Assigned deliverable: {self.deliverable}",
                f"Integration owner: {self.integration_owner}",
                f"Proof owner: {self.proof_owner}",
                f"Starting aperture: {json.dumps(self.owned_paths) if self.owned_paths else 'read only'}",
                f"Reserved paths (including descendants): {json.dumps(self.reserved_paths)}",
                (
                    "Fix in-scope defects. Extend to the canonical owners of each invariant you change, "
                    "including tests and generated outputs. Report extensions, defect mechanisms, "
                    "affected siblings and unverified cells. Never edit reserved paths."
                    if self.owned_paths
                    else "Make no source changes."
                ),
                f"Additional proof commands: {json.dumps(self.proof_commands)}",
                "Only the named proof owner runs affected proofs under tools/proof_plan.toml.",
                "Only the integration owner dispatches, lands and retires the change.",
                "Report milestones, blockers and outstanding defects to the integration owner. "
                "Diagnose failures and continue independent work. Escalate collisions, scope "
                "changes and unresolved decisions. Close owned commands before returning evidence.",
                f"Stop condition: {self.stop_when}",
            )
        )


#: Short section key -> the ordered constant names it expands to.
SECTIONS: dict[str, tuple[str, ...]] = {
    "identity": ("PROJECT_IDENTITY",),
    "grounded": ("GROUNDED_PROGRESS",),
    "promises": ("NO_ENDING_ON_PROMISES",),
    "verify": ("VERIFY_CHANGED_CONTRACT", "EVIDENCE_REVIEW"),
    "web": ("WEB_AUTHORITY",),
    "landing": ("LANDING_CONTRACT",),
    "fakes": ("NO_FAKES",),
    "git": ("GIT_CUSTODY",),
    "build": ("BUILD_ENV",),
    "distill": ("DISTILL",),
    "model-tier": ("MODEL_TIER",),
    "triality": ("TRIALITY_WIRING",),
    "preflight": ("PREMISE_VERIFICATION",),
    "egm": ("DESIGN_REVIEW",),
    "typed": ("TYPED_FACTS",),
    "handoff": ("HANDOFF_PRECHECK",),
}


def _resolve_sections(sections: list[str] | None) -> tuple[str, ...]:
    """Expand only explicitly selected blocks, in canonical order."""
    wanted: set[str] = set()
    for key in sections or ():
        key = key.strip()
        if not key:
            continue
        if key not in SECTIONS:
            raise KeyError(f"unknown section {key!r}; known: {sorted(SECTIONS)}")
        wanted.update(SECTIONS[key])
    # Emit in canonical order for determinism.
    return tuple(n for n in sc.CONTRACT_CONSTANT_NAMES if n in wanted)


def compose(
    task: str, *, bounds: DispatchBounds, sections: list[str] | None = None
) -> str:
    """Compose the assignment with only the requested guidance."""
    if not isinstance(bounds, DispatchBounds):
        raise ValueError("dispatch requires validated DispatchBounds")
    if not task.strip():
        raise ValueError("dispatch requires a nonempty task")
    names = _resolve_sections(sections)
    if "HANDOFF_PRECHECK" in names and (
        "DESIGN_REVIEW" in names or not bounds.owned_paths
    ):
        raise ValueError("handoff requires an implementation assignment")
    body = f"{task.rstrip()}\n\n{bounds.render()}"
    contract = sc.standard_contract(names)
    return f"{body}\n\n{contract}" if contract else body


#: Header of a brief dispatched as a file (``--out``): corrections reach a running worker.
BRIEF_HEADER = (
    "This file is your brief. Re-read it before each commit and before each long command. "
    'The integrator may append corrections at the end, under a dated "Correction" heading. '
    "A correction overrides the text above it. "
    "Put every scratch clone, build target and measurement output under $TMPDIR, "
    "your lane's scratch root (set by the lane's env.sh). Move durable "
    "evidence to the evidence store before scratch retention expires."
)


def launch_prompt(brief: Path) -> str:
    """The one-line launch prompt that points a worker at its live brief file."""
    return (
        f"Read and follow the brief at {brief}, including any dated Correction at its end. "
        "It is a live file: re-read it before each commit and before each long command."
    )


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    src = ap.add_mutually_exclusive_group()
    src.add_argument("--task-file", type=Path, help="file holding the task body")
    src.add_argument("--task-text", help="task body inline (default: read stdin)")
    ap.add_argument(
        "--bounds", type=Path, help="JSON object containing all DispatchBounds fields"
    )
    ap.add_argument(
        "--sections",
        default="",
        help="comma-separated section keys (default: none). e.g. landing,web,git,verify",
    )
    ap.add_argument(
        "--out",
        type=Path,
        help="write the brief to this file with the live-brief header and print the launch prompt",
    )
    ap.add_argument(
        "--list-sections",
        action="store_true",
        help="print the section keys and the constants each expands to, then exit",
    )
    args = ap.parse_args(argv)

    if args.list_sections:
        for key in SECTIONS:
            print(f"{key:12s} -> {', '.join(SECTIONS[key])}")
        return 0

    if args.bounds is None:
        ap.error("--bounds is required for every dispatch")

    if args.task_file is not None:
        task = args.task_file.read_text(encoding="utf-8")
    elif args.task_text is not None:
        task = args.task_text
    else:
        task = sys.stdin.read()
    if not task.strip():
        ap.error("empty task body (pass --task-file / --task-text or pipe it on stdin)")

    sections = [s for s in args.sections.split(",") if s.strip()]
    try:
        bounds = DispatchBounds.from_payload(
            json.loads(args.bounds.read_text(encoding="utf-8"))
        )
        if args.out is not None:
            task = f"{BRIEF_HEADER}\n\n{task}"
        prompt = compose(task, bounds=bounds, sections=sections)
        if args.out is None:
            print(prompt)
        else:
            args.out.write_text(f"{prompt}\n", encoding="utf-8")
            print(launch_prompt(args.out))
    except (KeyError, TypeError, ValueError, OSError) as exc:
        ap.error(str(exc))
    return 0


if __name__ == "__main__":
    sys.exit(main())
