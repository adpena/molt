---
name: prove-and-land
description: Use when selecting proofs for a change, running gates, committing, handing off, landing or reporting completion in Molt.
---

# Prove and land a change

Moved verbatim from AGENTS.md "Prove the changed claim once". The rules stay in AGENTS.md; these are the steps.

- **Proof selection.** One owner selects affected obligations under `tools/proof_plan.toml`
  and `docs/agent/PROOF_QUEUE.md`. Inspect receipts first. Reuse only matching source,
  tools, environment, workload and artifacts with proven process closure. Reconcile upstream
  before long proofs and freeze inputs through receipt generation. Repeat or widen only
  for changed inputs, new failure or uncovered obligations. Once development evidence suffices,
  continue to handoff or landing. Mandatory landing and release gates run once.
- **Execution.** Verify actual child prerequisites and validate mutations at their canonical
  boundary. Reuse compatible producers and selectors. Avoid unrelated suites, cold targets
  and competing Cargo writers. Measure before changing concurrency or coverage. On failure
  stop dependent batches, retain evidence and classify product, harness, artifact drift or
  unknown before retry. Resolve silence with live process, log, artifact or guard evidence.
- **Commit and handoff.** Before each commit run `tools/consumer_gate.py run -- PATHS`
  in the selected environment. It selects static gates, reached Rust lib tests and
  first-hop importers (`-n auto --skip-slow`). Mark median ≥60 s tests `@pytest.mark.slow`
  for postsubmit. For landing-ready handoff run
  `tools/molt_dev.py land --repo <checkout> --precheck-only` and changed tests in the
  runner's plain environment outside lane `env.sh`. Precheck can commit repairs but
  queues nothing.
- **Integration.** Follow `docs/ops/INTEGRATION.md` and `tools/molt_dev.py` for managed
  lanes, landing and automatic retirement. Integrators using receipt reuse or bounded
  pre-commit must name remaining obligations. Run required gates on the actual merge
  candidate. CI qualifies releases. Keep trunk green with few lanes, short presubmit,
  separate release gates and reverts within an hour.
- **Completion.** Review scoped diffs, projections, diagnostics, failure paths, resources
  and cleanup. Report what changed and what the evidence supports. Include identities,
  affected siblings, exceptions, failures, unknowns, unverified cells and obligations
  relevant to the claim. Distinguish implementation, verified cells and release acceptance.
  Report submission, publication and retirement separately as observed. Align affected
  README/onboarding, contracts, ledger and status with canonical matrices.
