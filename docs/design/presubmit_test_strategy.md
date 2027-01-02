# Presubmit action contract

[Testing and verification](../spec/areas/testing/0007-testing.md) owns the
strategy, oracles, placement and census. This contract defines how the
gate machinery discharges an obligation. [Landing](landing_queue.md)
owns scheduling, custody and recovery.

## Approved landing design (owner 2026-12-08)

Select once from the actual diff. Resolve both sides of a change, determine
which actions consume the changed facts and admit their tools and inputs
before execution. Reuse exact passes. Build each required product once per
compatible cell. Schedule independent misses within available CPU, memory,
disk, target-writer and deadline limits. The slice clock includes admission
and collection. Work refused by a host retains the same obligation. A local
run can discharge only a cell permitted on that host.

`GateConfig.select` and `tools/test_dependency_graph.py` own static selection.
The [observed inputs design](observed_inputs.md) governs changes to it.
Include reached functions, module initialization, package parents, static and
literal dynamic imports, applicable fixtures, hooks and plugins. Track data
files and directory traversals separately from executable imports. A changed
generated output reaches its readers. Propagate a generator edit when its
output lacks a reproducibility check. Cache parsing by tracked blob identity.

**Mechanism C.** An apparatus suite groups tests for execution. Editing a
member selects that file and its readers. Membership alone never selects
the whole group. Changes to the driver or shared
`tests/integration_driver_fixture.py` still reach the full driver suite.
Keep shared helpers outside test modules. The consumer
gate runs eligible first-hop readers and leaves artifact-dependent obligations
to their owning cell. A data reader needs evidence that the failing case
read the changed input to promote that edge from postsubmit. Keep all
direct change and import obligations. A broader action subsumes another
only when it executes that entire selection with compatible prerequisites,
profiles, tools and features. Preserve slow and scheduled owners.
`tools/check_cargo_test_truth.py` checks feature-gated targets against
real Cargo test invocations. Its historical baseline may only shrink.

### Differential compiler lifetime

Every landing comparison runs its selected targets through the worker's
batch compiler with attached backends. The worker closes that compiler on a
request timeout before admitting another request. A detached daemon can keep
a timed-out request alive after its client exits. On 66329b9e7c the serial
native and Wasm comparison retained both daemons (9.72 and 4.09 GiB) and
exceeded the 14.06 GiB postsubmit budget. The same rule covers explicit
plan commands, changed programs and the native corpus.

The lifetime follows structured concurrency. A child must finish within its
owner's scope. [Bazel worker cancellation](https://bazel.build/remote/creating#cancellation)
requires a response before a request is complete. The compiler has no such
acknowledgement after a lost socket. Use the existing guarded process group
and verify closure. [Python subprocess timeouts](https://docs.python.org/3/library/subprocess.html#subprocess.Popen.communicate)
alone do not close a process tree. These are design references only
(Bazel, Apache-2.0 and CPython, PSF-2.0).

### Gate keys (built 2026-12-10)

`tools/gate_result_cache.py` owns result identity. Bind schema, exact command,
interpreter, toolchain fingerprints, effective environment, host OS and
architecture, target access, backend profile, mode and declared Git objects.
Union test roots before traversing dependencies. Include the compiler surface,
which a subprocess can read. The existing broad key for unknown pytest
targets uses the root tree. Changed-crate Cargo cells have a declared
surface including configuration and fixtures. Preserve path bytes at Git and
filesystem boundaries. Represent an absent object explicitly.

Recompute the key at use. Only a successful closed result for that key may
satisfy an obligation. Preserve its streams and required JUnit. A missing
record is a miss. A backend prebuild or mutable Cargo output has a separate
lifetime. Confirm availability through its producer before using it. A
commit receipt must bind the prospective tree. If the checkout contains
other edits, isolate that tree or refuse the proof. A run on other bytes
cannot authorize the commit. It cannot by itself satisfy a
landing on a different tree or in a different execution cell.

**Remaining work (HF-623, HF-1310, HF-1311).** Admit declarations in the
pinned controller before changing their producers. A scheduling label cannot
declare a read set. Include both trees for diff readers and the actual range
for history. Refuse undeclared reads with a diagnostic naming the input.
Opaque child reads still limit precision. Retain the last two distinct passes
per normalized command in the writer when that bound is implemented.
Keep the following outcome distinctions through every reader.

| Observation | Required treatment |
| --- | --- |
| Missing input, capacity or closure | Refuse with the cause |
| Host unreachable | Record that host and the failed contact |
| Work omitted after a stop | Keep it unsatisfied |
| Cancellation | Identify the requester and keep completed results |
| Closed command failed | Retain the evidence and block |
| Closed command passed | Credit its exact key only |

The starter takes the collection lease before publishing. The detached
owner must observe release before taking over and reading the final record.
Absence of a lease proves nothing. Retirement errors remain visible alongside
test results. A cancellation request cannot erase a completed observation.
Unresolved cleanup blocks publication. The executor admits no partial pass.

### Yield drives policy

Use `tools/gate_yield.py` and its command normalizer on existing receipts.
Separate candidate failures, retries, infrastructure and cancellations.
Count a product catch once per underlying defect with a demonstrated fix.
The presubmit review threshold for a discretionary gate is a recorded catch
or a cost below one second per run. Move an expensive redundant obligation
only by reviewing its plan rule and the remaining coverage. Commit
attribution, Ruff, rustfmt and encoding checks remain required. The
[baseline](../spec/areas/testing/0007-testing.md#baseline-and-first-decisions)
explains the limits of the available evidence.

## Admission and independent work

The dispatch invariant is mutual exclusion for declared writes. Compare
the requested rows with all active apparatus claims under the existing
slot lock. The [integration contract](../ops/INTEGRATION.md) defines which
explicit assignments may proceed. Row independence does not establish
file independence. Check both. The reasoning follows
[exclusive capabilities](https://clang.llvm.org/docs/ThreadSafetyAnalysis.html)
and [critical sections](https://peps.python.org/pep-0703/). The controller
uses the existing lock and ledger. No external locking code is imported.

## Exit condition and apparatus freeze

The [freeze](../../AGENTS.md#development-apparatus) applies now. Dedicated
work ends when the supported Mac path takes a small compiler change through
commit and landing on the first try, CI verdicts describe products, one
[environment](one_environment.md) serves the path and the short suite
meets the ten-minute p90. Retain the required linked WASM check and measured
CPython sample while moving the wider matrix after submission.

Over ten landings require no idle waits, hand cancellations or missing
toolchains. A tooling fix must land in under 600 seconds and every landed
commit must receive a postsubmit verdict. Then return capacity to the
compiler. Limit future machinery to deletion or a demonstrated defect.

## Typed facts at the gate

`tools/check_typed_facts.py` checks added lines in typed, non-generated
files. Enforce annotated parameters and returns (ANN001–003, ANN201–202),
no `Any` signatures (ANN401), scoped ignores (PGH003) and the generated
boxing and layout ABI (`TYPED-BOX-ABI`). Key inherent members by declaring
type and name. Protect free ABI names and wire values in every scope.
Block new variable annotations containing `Any` (`TYPED-ANY`) and casts
to types containing `Any` (`TYPED-CAST`). Use a named record for fixed
fields and narrow external `object` values before use. Identity-like strings
and direct literal field writes to inferred empty dictionaries (`TYPED-FIELD`)
remain advisory. Tighten existing
debt by rule family through `gate_flip`. Run from the edited checkout
through its selected environment.
