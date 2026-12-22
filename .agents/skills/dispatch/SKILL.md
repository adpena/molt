---
name: dispatch
description: Use when the integrator briefs, dispatches, resumes or closes a worker in Molt.
---

# Dispatch a worker

Moved verbatim from AGENTS.md "Dispatched work". The caps and the model rule stay in AGENTS.md.

Only integrators dispatch. Workers never delegate. A worker holds at most two open or enrolled
Changes; branch kinds, names and the cap are owned by `docs/design/landing_queue.md` §4a. Keep an owner
on the highest-impact compiler path. Delegate independent work or review when it shortens
that path after startup, build-slot and memory costs. Batch reads and proofs, avoid tiny
assignments, duplicate proofs and overlapping writers and respect concurrency limits.
The parent owns architecture and integration. One owner per ledger family, no copied facts.

Use validated `DispatchBounds` via `tools/dispatch_prompt.py` and existing coordination
records. `docs/ops/MULTI_AGENT_COORDINATION.md` owns brief review, budgets, proof families,
parent-controlled expansion, stop conditions, class sweeps, interpreter custody and closure.
The integrator runs Goldfish design review under `DESIGN_REVIEW` in
`tools/subagent_contract.py`. Apply its one-line and already-reviewed exceptions.
Workers close owned commands through the existing custody mechanism.
