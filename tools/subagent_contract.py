#!/usr/bin/env python3
"""Bounded dispatch support; AGENTS.md owns standing project policy.

Routing blocks do not add proof, research or landing obligations. The composer
requires an outcome, deliverable, owners, starting aperture, reserved paths,
extra proof commands and stop condition. Historical doctrine is documented
in the owning apparatus doc.
"""

from __future__ import annotations

__all__ = [
    "BUILD_ENV",
    "CONTRACT_CONSTANT_NAMES",
    "DESIGN_REVIEW",
    "DISTILL",
    "EVIDENCE_REVIEW",
    "GIT_CUSTODY",
    "GROUNDED_PROGRESS",
    "HANDOFF_PRECHECK",
    "LANDING_CONTRACT",
    "MECHANIZES",
    "MODEL_TIER",
    "NO_ENDING_ON_PROMISES",
    "NO_FAKES",
    "PREMISE_VERIFICATION",
    "PROJECT_IDENTITY",
    "TRIALITY_WIRING",
    "TYPED_FACTS",
    "VERIFY_CHANGED_CONTRACT",
    "WEB_AUTHORITY",
    "standard_contract",
]

PROJECT_IDENTITY = (
    "Molt compiles Python ahead of time to standalone native and WASM programs. "
    "Carry typed facts through SSA. Resolve immutable facts at compile time. "
    "A guard, cache or site record requires a possible writer named in diagnostics "
    "and measured justification."
)

GROUNDED_PROGRESS = (
    "GROUNDED PROGRESS: audit each claim against a tool result or matching retained evidence. "
    "Report the assigned outcome, evidence, failures and unknowns concisely; test counts and "
    "activity are not progress."
)

NO_ENDING_ON_PROMISES = (
    "COMPLETE THE ASSIGNMENT: return the deliverable at the stated stop condition. "
    "A timeout or failure count alone cannot identify a blocker."
)

VERIFY_CHANGED_CONTRACT = (
    "VERIFY THE CHANGED CONTRACT: use the assigned proof owner, standard proof families and "
    "listed extras. Reuse matching "
    "evidence; no automatic full-suite run, repeated PASS, benchmark or extra verifier. A "
    "changed input, new failure or uncovered obligation must justify a rerun. Mandatory landing "
    "and release gates remain required once."
)

EVIDENCE_REVIEW = (
    "EVIDENCE REVIEW: review the result against the written specification and its "
    "source/tool/environment/workload identities. Inspect existing receipts first. Independent "
    "review challenges the oracle and changed contract; it does not reproduce a matching PASS "
    "by default."
)

WEB_AUTHORITY = (
    "WEB AUTHORITY: use primary sources for uncertain, changing or load-bearing design facts "
    "needed by this task. Reuse applicable research and cite it. Broader surveys require a "
    "concrete unresolved decision on the critical path."
)

LANDING_CONTRACT = (
    "LANDING OWNERSHIP: the integration owner carries the authorized change through landing and "
    "retirement. Workers return their assigned artifact and evidence; read-only work does not "
    "create a commit, proof run or second lane merely to show progress."
)

NO_FAKES = (
    "NO FAKES: zero stubs, zero theater, weakened assertions, silent fallbacks or unmeasured "
    "performance claims. Solve the complete owned contract through its canonical authority. "
    "More tests cannot substitute for a coherent design."
)

HANDOFF_PRECHECK = (
    "HANDOFF PRECHECK: for a landing-ready commit the proof owner runs "
    "tools/molt_dev.py land --repo <checkout> --precheck-only and changed tests in the "
    "runner's plain environment outside lane env.sh. Precheck can commit repairs and "
    "queues nothing. Resolve ownership before allowing repairs."
)

GIT_CUSTODY = (
    "GIT CUSTODY: use the assigned managed checkout and exact owned paths; preserve other work. "
    "NEVER `git add -A` or broadly stage, reset, clean or overwrite. Reuse existing WIP and "
    "lanes. Regenerate affected projections within scope. Escalate reserved outputs."
)

BUILD_ENV = (
    "BUILD ENV: resolve the supported CPython 3.12+ interpreter and child environment through "
    "canonical DX/toolchain authorities. Artifact placement must never change source, seal, "
    "worktree, or toolchain custody. Use the proof plan for actual profiles and prerequisites. "
    "Run every driver, probe and helper with the slot image's interpreter, never a system or "
    "bare `python3`; the repository's own Git hooks are exempt."
)

DISTILL = (
    "DISTILL: simplify the canonical mechanism when it advances the assigned outcome. Remove "
    "replaced consumers together; preserve valuable fast paths until measured. Do not pursue a "
    "deletion quota or adjacent cleanup at the expense of the critical path."
)

MODEL_TIER = (
    "MODEL AND DELEGATION: inherit the selected model and effort unless the operator or "
    "AGENTS.md directs otherwise. Never delegate: spawn no subagent, fork, Codex session or "
    "other agent. You own the assigned "
    "deliverable. Only the integrator dispatches. Open no independent proof fanout and no new "
    "integration lane."
)

TRIALITY_WIRING = (
    "KEEP AUTHORITIES ALIGNED: reconcile all three legs where applicable: implementation, "
    "existing proof authority and owning public contract or ledger. Update affected consumers; "
    "do not create a new gate, registry or ledger ritual for every finding."
)

PREMISE_VERIFICATION = (
    "PREMISE VERIFICATION: before your first Write, check the canonical owner, relevant history "
    "and preserved WIP for an existing solution. Reuse or reconcile it. Return reserved-path "
    "conflicts or unsettled semantic decisions to the parent; do not open a competing lane."
)

DESIGN_REVIEW = (
    "DESIGN REVIEW (Elephant Goldfish Model): the egm plugin from "
    "github.com/google/elephant-goldfish-model is the authority for the method; read its files, "
    "not a summary of them. A Goldfish review needs fresh-context reviewer agents, and workers "
    "spawn none, so the integrator runs it. For a design assignment, write design.md beside your "
    "brief, outside tracked source (the public-source boundary refuses a tracked artifacts/ "
    "entry, HF-768), against the plugin's resources/document_standards/feature-spec-standard.md: the "
    "measured problem, prior art, the mechanism, its invariants, the test plan and the consumers "
    "it changes. Trace affected rules, fixtures, environment readers, registries and "
    "projections. Identify existing tools or cells that already do the job. "
    "List those consumer files in a GoldfishContext section, and add a Threading section: new "
    "global or static mutable state with its owner, every reliance on the interpreter lock, and "
    "refcount sequences checked against biased counting (call_anatomy.md 4.6; HF-980). design.md "
    "also carries a skeleton "
    "in the source language (Skeleton Coding, arXiv 2610.38214): signature stubs with "
    "one-paragraph docstrings and placeholder bodies, Requires/Ensures/Raises contracts on the "
    "high-complexity callables, and numbered global invariants cited from those docstrings. "
    "Structural requirements, such as one authority or no duplicate implementation, belong in "
    "those invariants and their generated checks, because output tests cannot see them. Keep "
    "the skeleton short: it states only the decisions that bind the implementation. Save "
    "design.md outside tracked source and return its path. The integrator runs egm-review "
    "and egm-resolve before implementation and supplies the settled design and skeleton "
    "in the implementation brief or a dated Correction. Keep its types, signatures and "
    "owners. A one-line fix needs no design. If the brief names a design with a recorded "
    "Goldfish round, use it without another review stop. The integrator runs "
    "egm-drift-report after implementation."
)

TYPED_FACTS = (
    "TYPED FACTS (owner 2026-11-08): no fact is carried as a loose string or an untyped "
    "value unless a closed type is impossible or measurably slower. Each identity (a kind, "
    "role, mode, state, name drawn from a closed set, table key or tier) is a closed type "
    "generated from its one authority: a Rust enum, a Python Literal or enum, a newtype. "
    "Wrap a stringly framework API (pytest marks, CLI flags, JSON fields) in a typed "
    "constructor at its boundary. Annotate every parameter and return; no Any, no bare "
    "`type: ignore`. A runtime validator alone never satisfies this rule. A design "
    "skeleton states each fact's type. Justify each exception in the changed contract. "
    "`tools/check_typed_facts.py` blocks new untyped signatures, `Any` and casts to `Any` at landing."
)

# --- Registry (consumed by the anti-rot gate + the tests) ----------------------------------

CONTRACT_CONSTANT_NAMES: tuple[str, ...] = (
    "PROJECT_IDENTITY",
    "GROUNDED_PROGRESS",
    "NO_ENDING_ON_PROMISES",
    "VERIFY_CHANGED_CONTRACT",
    "EVIDENCE_REVIEW",
    "WEB_AUTHORITY",
    "LANDING_CONTRACT",
    "NO_FAKES",
    "GIT_CUSTODY",
    "BUILD_ENV",
    "DISTILL",
    "MODEL_TIER",
    "TRIALITY_WIRING",
    "PREMISE_VERIFICATION",
    "DESIGN_REVIEW",
    "TYPED_FACTS",
    "HANDOFF_PRECHECK",
)

MECHANIZES: dict[str, str] = {
    "PROJECT_IDENTITY": "M05",
    "GROUNDED_PROGRESS": "M05",
    "NO_ENDING_ON_PROMISES": "M12",
    "VERIFY_CHANGED_CONTRACT": "M05",
    "EVIDENCE_REVIEW": "M05",
    "WEB_AUTHORITY": "M06",
    "LANDING_CONTRACT": "M12",
    "NO_FAKES": "M05",
    "GIT_CUSTODY": "M17/M18/M19/M20/M23",
    "BUILD_ENV": "M14/M28/M62",
    "DISTILL": "M33",
    "MODEL_TIER": "M70",
    "TRIALITY_WIRING": "M63",
    "PREMISE_VERIFICATION": "M22/M24",
    "DESIGN_REVIEW": "M22/M24 (owner 2026-11-04: Elephant Goldfish review before implementation)",
    "TYPED_FACTS": "M22/M24 (owner 2026-11-08: no fact as a loose string or untyped value; extends DESIGN_REVIEW)",
    "HANDOFF_PRECHECK": "M05/M12",
}


def standard_contract(names: tuple[str, ...]) -> str:
    """Join selected blocks once, rejecting unknown names."""
    seen: set[str] = set()
    blocks: list[str] = []
    for name in names:
        if name in seen:
            continue
        if name not in CONTRACT_CONSTANT_NAMES:
            raise KeyError(
                f"{name!r} is not a contract constant; known: {CONTRACT_CONSTANT_NAMES}"
            )
        seen.add(name)
        blocks.append(globals()[name])
    return "\n\n".join(blocks)
