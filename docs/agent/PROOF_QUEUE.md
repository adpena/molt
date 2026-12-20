# Proof queue custody

[Testing and verification](../spec/areas/testing/0007-testing.md) owns what
to run. `tools/proof_queue.py` owns expensive, contentious and long-running
proofs. Use it to reserve a contention key, enforce dependencies and keep
source, execution and evidence together. [Integration](../ops/INTEGRATION.md)
owns landing. Do not enqueue a second run to observe the first.

## Select a run

Use the assigned checkout, selected environment and current
[provisioning contract](../ops/INTEGRATION.md#checkout-provisioning).
Inspect existing receipts first. A matching successful result needs the same
source, workload, tools, effective environment, artifacts and closed process
tree. A log line, a stale path or a result for another cell cannot grant it.

Use `molt queue --help` or the project launcher for `tools/proof_queue.py`.
Prefer a registered command from [the plan](../../tools/proof_plan.toml).
Keep one command definition. For an ad hoc submission specify why, resource
family, contention key, scope and a note naming the change under test.
Put metadata before the mandatory `--` for `exec` and `cargo`. Pass the
child arguments after it as individual arguments. Cargo uses the queue's
`cargo` subcommand, including for test filters. Raw Cargo inside `exec`,
a shell or the TOML description loses its resource and output contract.

- Use `--print-spec` where supported to inspect the exact invocation.
  A queue-only submission can prepare inputs. Request authorized setup
  separately. Never repair missing prerequisites inside an evidence run.
- Preserve each named cell's declared interpreter, ABI, target, compiler
  features, profile, memory, workers, retry policy and tool permissions.
  A host-optimized performance measurement requires that production profile.
  The `rust.test.compiler-authorities` development cell proves correctness.
- On differential lanes use repeated `--case` or `--cases-from` only where
  `differential_cases` is declared. `tools.compat.test_policy` expands
  repository files, directories and `TESTS.txt` manifests. Reject indirect
  paths, duplicates, empty selections and escapes. For example,
  `molt queue named-lane runtime.public-consumers.native --detach --case tests/differential/stdlib/threading_shared_call_identity.py`
  changes only the input selection.
- The TOML description, CLI and detached runner must resolve to the same
  typed request. Use declared dependencies before submission. A note or
  later link cannot prove a missing prerequisite retroactively.

## Inputs and output ownership

Check the Git snapshot, effective source root including `uv --directory`,
working directory, command, argument boundaries, environment and tool images
at admission and execution. Record interpreter and child toolchains independently.
Resolve actual executables for the target host including platform-specific
lookup and wrappers. Reuse the captured executable at launch. Refuse
ambiguous image resolution. Preserve strict JSON for requests and receipts,
including rejection of duplicate keys and non-finite values. Respect the
[supervisor capability matrix](../../tools/proof_supervisor/README.md#apparatus-capability-matrix).
A platform without a required observation cannot attest it.

Keep result files and `custody-cas` outside the effective source tree. If the
default is inside the checkout, put `--logs-root /absolute/external/proof-runs`
before the subcommand. Resolve existing symlink prefixes before creating
outputs. Log placement leaves SQLite history and existing absolute references
intact. Choose notebook placement independently. Publish files as independent
private clones or copies. Reject changes during capture and verify the
retained identity before reuse. A mutable build path is never archival proof.

### Cargo output placement

The [storage authority](../design/storage_authority.md) owns build generations.
Under queue custody use `--cargo-output-root` to select the payload volume.
Keep the target, state and artifact roots tied to the admitted generation,
including through Python drivers and retries. Reject conflicting selectors,
overlap, link escapes and late relocation before creating a target. Share
compatible products under the target's writer lock. Keep pipeline and suite
limits through all descendants. Test compilation, feature selection,
invocation and the executed inventory must agree. A zero-match filter
provides no test evidence.

An unqueued differential may select an existing physical
`MOLT_DIFF_GUEST_OUTPUT_ROOT` for guest scratch. Verify identity and space,
then keep results, locks and guard events on canonical storage. Never combine
independent relocation with a queue-owned Cargo generation. Retire only the
fresh owned leaves. Report cleanup failure even after a valid comparison.
`tests/molt_diff.py --evidence-dir PURPOSE` writes the summary, results and
log below differential proof scratch. Keep the purpose a portable relative
path and use the admitted scratch root for a queued run.

Rust fixtures use `runtime/test_support/cargo_test_artifacts.rs` for bounded
output names, lossless paths and lifetime. Preserve failures and explicit
replay evidence. Self-executing fixtures use `captured_runtime_children.rs`
to retain streams and attest the child image and mode. Runtime transactions
in `runtime/molt-runtime/src/test_support.rs` preserve a body panic through
cleanup and report cleanup faults independently. Hold `RuntimeExecutionGuard`
through C-API callbacks and object cleanup. Never restart a failed runtime or
release detached owners through partially retired metadata.

## Registered source-extension producers

Use `source-extension-produce` with a registered package, version, module set
and Python/ABI/target cell. Inspect `--print-spec` before provisioning.
Keep source, fresh build and publication roots disjoint. Check them before
setup, at queued preparation and under the publication lock. Bind the pinned
checkout, recursive submodules, locked source-build environment and seals.
Preserve candidate-only isolation. A standalone build and its queued replay
must agree on normalized target and executable images.

Capture the actual [native compiler helpers](../spec/areas/tooling/0001-toolchains.md#native-cc-processes-in-development-proofs).
WASI requires the selected SDK generation, sysroot and compiler-rt archive.
Match the path, digest and extent against the immutable C-ABI plan through
`molt.source_extension_link_inputs` before effects. Rust compiler builtins
cannot discharge C runtime linkage. Keep package, target and archive
provenance through publication. Refuse altered inputs before launch.

## Detached long runs

Use `--detach`. Record the run ID and runner log. The queue transitions
`queued` to `dispatched` before its runner claims that exact ID as `running`.
A dispatched row consumes capacity. Only its runner or authorized stale
recovery can resolve the handoff. The guard owns descendants, cancellation,
termination, reaping and temporary outputs. Preserve proof DAG ordering
and contention through closure. A timed-out observer cannot take ownership.

Use `evidence --run-id RUN_ID` for the request, streams, guard summary,
result and supervisor receipts. `diagnose RUN_ID` classifies a failure.
`audit` checks the stored evidence. Use `note` for append-only observations,
`link` for run relationships and `notebook RUN_ID` for the derived view.
Keep the original command result intact. A notebook or diagnosis cannot
repair an incomplete receipt.

## Named Pact witness lanes

For Kernel A use `pact-witness-acceptance --target native` or
`pact-witness-acceptance --target wasm --detach`. Both use one producer and
contention key. Require a clean pinned source, matching package seals for
the chosen ABI and target, isolated fixtures and the locked CPython oracle.
Use the native JSON `consumer_output` or execute the complete WASM manifest
with the attested Node runtime. Compare `run/candidate_outputs.npz` through
the shared parity engine. Preserve static-extension initialization diagnostics.

Only successful execution and parity authorize atomic publication of
`acceptance-receipt.json`. Preserve the complete attempt under
`pact_witness_acceptance/runs`, including its build and run files, when
relocating evidence. A compilation alone or `latest_attempt.txt` cannot
authorize acceptance. Keep diagnostic iterations and profile changes
outside acceptance.

## Run evidence retention

Use `molt queue retention` to inspect proposed reclamation. Only an authorized
`--apply` changes storage. The writer protects unresolved, stale and failed
runs, explicit `retain` notes, parents of unresolved runs and anything whose
ownership is uncertain. Keep the newest terminal run and retain other
eligible runs newest first within `MOLT_PROOF_QUEUE_RETAIN_RUNS` (200) and
`MOLT_PROOF_QUEUE_RETAIN_GB` (8 GiB) by default. These limits apply to
eligible evidence and per-execution scratch. They exclude Cargo targets,
immutable custody storage and protected failures. Preserve existing evidence
links when moving logs.

## Stall recovery

Inspect the exact run log, guard summary, runner and child identities.
A PID alone, elapsed time or missing output cannot establish death. Preserve
the first fault and separate progress, capacity waits and loss of custody.
Use `prune-stale --run-id RUN_ID` for an owned stale row after verifying the
evidence. Preserve its diagnosis and paths. A live wrapper cannot vouch for
a missing nested child. Never kill broad process groups or unrelated helpers.
