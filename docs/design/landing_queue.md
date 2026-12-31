# Landing queue

Status: active design; presubmit/postsubmit slice added 2026-10-30; fast
landing (section 9) added 2026-11-04.
Owner: landing and main health. Part of HF-334.

One queue on the owner's machines publishes the immutable candidate that passed
presubmit, then checks main through postsubmit. The selection and main-health
policy belongs to [observed_inputs.md](observed_inputs.md). No agent pushes to
main by hand.

The current local driver implements immutable candidate custody and
selected-volume readiness through the existing proof plan. Unfiltered pytest
targets share one invocation using the largest declared owning envelope.
The driver retains local rules. Static checks run before heavy gates, which
share the proof executor and leave command receipts; shared Cargo writers remain
serialized. The family queue,
cross-host scheduling and reusable action receipts below remain release work.
The [integration contract](../ops/INTEGRATION.md) owns implemented local
behavior. Which tests a landing selects, and when a passing result may be
reused, follow [observed_inputs.md](observed_inputs.md); this document owns
what a landing runs, bisection and the queue.

## Problem

Measured 2026-10-14 to 2026-10-17:

- CI main failed on 40 consecutive completed runs. The last green run was
  2026-10-14 at c55df5661.
- One CI run (39090704454, 5b913336c) failed in six jobs: 42 frontend tests
  (HF-341), a source-scraping test, rustfmt, a Linux-only Darwin link test,
  33 Windows runtime-gate tests, and others. No landing caught any of them:
  HF-331, HF-332, HF-336 to HF-341 and the uv-fixture gap recorded on
  HF-334. HF-339 and the Windows cluster fail only on a host other than this
  Mac. The frontend fix itself changed four test files, and its landing ran
  none of them.
- `tools/molt_dev.py integrate` selects landing tests from hand-written
  `[[rule]]` globs in `tools/proof_plan.toml`. CI selects proof families from
  the families' declared inputs. These are two selection authorities, and
  the landing one misses tests by construction.
- `integrate` keeps no landing receipt, so nothing shows which gates a landed
  commit passed. 338e1c6c4 reached main unformatted, though the always-run
  rustfmt gate rejects it (HF-338).

## Import-graph selection density

A prototype selected the tests a change reaches through the static import
graph of `src/`, `tools/` and `tests/`, each test's `conftest.py` files, and
asset inference (a string literal or `ROOT / "a" / "b"` chain that names a
tracked file is a dependency).

- It selected the broken test for every break above that runs on this host
  (the uv fixture through `tools/proof_plan.toml`, the weakref scraper through
  its Rust file, the daemon test through `tests/molt_diff.py`).
- Over the last 150 first-parent commits on main, 58 reached all 990 test
  files. The others reached a median of 24 (65 when a test's own directory
  literals count as reads).
- `tests/conftest.py` alone reaches 458 modules, 202 of them in `molt.cli`
  and 82 in `molt.frontend`, so any CLI or frontend change reaches every test.

The shelved per-test result cache (HF-263) found the same density from
runtime records. The landing now selects this way
(`tools/test_dependency_graph.py`, [testing spec](../spec/areas/testing/0007-testing.md#landing-test-selection)).
On 2026-10-30 each hub module's transitive closure selected 983 of 983 test files.
That closure now belongs to postsubmit; presubmit selection follows the linked
policy. Platform-only failures still require the corresponding farm cell.
Observed-input records remain deferred.

## Selecting by plan entry, not by the plan file (HF-457)

`tools/proof_plan.toml` is a shared input: 361 KB of rules, toolchain
policies and CI commands. Three rules globbed the whole file, so any edit to
it ran their suites. On 2026-10-22 a dependency landing changed one CI command
and nothing else in the plan; `dev-tooling` and `source-extension-proof-policy`
matched only through the glob and cost 278 s of its 347 s of gates, 84% of it
the landing driver's own end-to-end tests. Of the 12 commits before it that
edited the plan, each changed one to five entries.

The plan's sections are a closed set (`proof_plan.PLAN_SECTIONS`); a table
section changes entry by entry, by its `name` or `id`. Selection diffs the
upstream and candidate plans into changed entries
(`changed_plan_entities`). A rule claims what it reads with
`plan_entities` (`"section"` or `"section:name"`; a toolchain policy also
claims the policies it depends on) and matches when an entry it claims
changes; a changed rule selects itself, so its new tests run. A plan that
cannot be read selects every rule. `ProofPlan.load` refuses a rule that globs
the plan file and a section that no rule claims whole. Bazel invalidates
only the targets a BUILD-file edit changes for the same reason.

## Prior art

- **bors and homu** (Rust): the "not rocket science rule": main always passes
  its tests. The bot tests each approved change merged onto main and pushes
  only that tested commit. **Rollups** batch small changes into one run.
- **Zuul** (OpenStack): speculative gating. It tests queued changes in
  parallel, each on top of the ones ahead of it, and on a failure removes the
  change and retests the ones behind it.
- **GitHub merge queue** and **Chromium's CQ**: required checks on the merge
  result, not on the branch.
- **Rust's rollup classes** (Rust Forge and the rustc-dev-guide, read 2026-12-13): each change
  is `always`, `maybe`, `iffy` or `never`. A large or performance-sensitive change never
  rides a rollup. When a rollup fails and the log names the suspect, the suspect is dropped
  and the rollup is rebuilt. No bisection. A spurious failure is a retry with its own
  outcome. Molt's rule from this: a compiler stack lands alone, and tooling changes roll up.
  The 2026-12-13 batch that mixed a 678-file ABI stack with tooling deletions was a `never`
  in a rollup.
- **Uber SubmitQueue** (arXiv 2501.03440, ICSE 2025): a production queue with speculative batches.
- **Unrelated failures** (arXiv 2605.05564, abstract only): the median time to decide that a
  CI failure is unrelated to the change is 4 hours. This is the cost of a red main to every lane.
- **Stale caches** (arXiv 2601.19146): 27% of studied projects hold stale cached artifacts. A
  receipt that binds every declared input is the defence.
- **sccache vendor benchmark:** a cold-cache build is 16.8% slower than no cache; a warm one
  is 11.5% faster. Measure the cold-from-cache build before choosing per-run targets.

## Design

1. **One selection authority.** `select_landing_gates` reads the candidate's
   committed plan, with typed `LandingMode` supplied by its caller.
2. **One queue.** Before repair and precheck, both landing paths merge
   the fetched main tip into the lane. Prechecking a stale lane reproduced
   a storage failure already fixed by 6905a5724b in farm run c07a246c.
   `land` enrolls the resulting exact commit. The runner
   merges ready lanes onto main in its registered sandbox, invokes `integrate`
   for presubmit and confirmed publication, then finishes managed retirement.
3. **One executor.** Both modes prepare toolchain closures and output capacity
   through the same authorities. Since 2026-12-07 the gates run on a farm host
   ([trunk_loop.md](trunk_loop.md#remote-landing-gates)); one host's results do
   not qualify cells on other hosts.
4. **Rollups and bisection.** The runner tests all N ready lanes in one
   candidate, as bors rollups do. A failure tests the halves, so one bad lane
   costs O(log N) extra runs and the others still land.
5. **Receipts.** Every candidate leaves one receipt: each command's cell,
   host, duration, peak RSS and result. Gate ordering reads it: heavy gates
   start cheapest first by their newest recorded duration (`cost_order`; an
   unseen gate counts as 0 s), so a cheap failure stops the landing before
   expensive gates start. The first failure starts no further gate, cancels
   every running one through its guard, and the log names each gate that did
   not pass (`not run after the first failure`).
6. **Main health receipts.** Postsubmit records green, red, cancelled or
   inconclusive in the existing integration evidence store. Failure records order later presubmits;
   no verdict reuse or action-record store is implemented here.
7. **Integration custody.** The existing integration lock, source fences and
   exact-commit push confirmation remain authoritative. The one pre-push hook
   refuses a main update without a landing receipt; `integrate` and
   `land --fast` (section 9) are the two paths that write one.

### Farm priority

The inventory declares eligible execution purposes. The planner supplies
effects before [placement](host_capacity.md#farm-placement-and-admission).
A precheck and its same-cell replay take their tickets on the selected
executor even when a product holds its slots. Placement prefers available
capacity. Only the executor grants a slot and a resource lease. Waiting
locally for a free slot would give later workers the first ticket.
Landing and precheck have rank zero, postsubmit one, worker proofs two
and measurements three. Tickets sort by arrival plus one minute per
rank, then actual arrival. Numbered worker slots charge estimated work
seconds except for prechecks. A short product must not split a queued
comparison pair by overtaking the second arm. Use the sum of the latest passing
durations on that host, from the same keys that order the gates. For
unmeasured work, `trunk_landing.py exec` and `trunk_loop.py run` accept
`--expected-seconds`. A producer sends a duration only when known. The worker charges zero for an absent estimate.
A pytest comparison needs the candidate's
actual grant before it can start. The execution unit carries the worker
count and declared bytes. Bind the replay to that count and the same
total memory grant, including any spare bytes. Admit the full group or wait for its share.
A different grant cannot establish a comparison, even on the same host.
A replay also runs a gate that its parts need, such as the backend build, on
its own host. That run is no observation of the cell where the candidate ran
the gate. The verdict compares each gate in the candidate's cell only, and it
requires a base run there. A refusal names the gate and both hosts.
Before starting an independent base comparison, project both arms at
the largest one-worker phase, including live grants and reserved memory.
Changed native comparisons use the same compiler demand as a corpus shard.
If both arms cannot fit, the verdict owner replays the uncovered base gates
on the same host after the candidate closes. Each batch still needs its own grant.

A try has one place on each host, from its first admission there to the end of
its last arm: the candidate, then the base replay when the two are serial. Its
landing's process owns the place (`TryPlace`, `tools/molt_dev_try_run.py`). It
ends with the comparison's decision, before publication, or when that process
dies. Development work then takes its turn. The place has three parts:

| Between | What keeps the place |
| --- | --- |
| Two batches of one arm | `host_capacity.QueuePlace`. The next batch queues with the first one's arrival time, before the preceding batch releases its grant. The arm's executor owns this part. |
| Two arms on a Linux farm host | The landing holds a session there (`FarmHold`). On a host whose kernel holds each grant it holds the try's place: development work enters if the try's full demand still fits ([Kernel-held grants](host_capacity.md#kernel-held-grants-slice-5)). On a `guard` host it shares the lock of a live precheck service, and worker admission refuses development work under that lock. Both admit another try. |
| Two arms on this host | The candidate's last batch reserves the replay's ticket. That replay runs before a farm host's. If no replay runs here, the ticket ends first. |

Every run of a try records the arrival time of its first run, so the replay
is ahead of all work that came later. The farm session starts when an arm is
admitted. It ends while the next arm is queued, because the head of the queue
must be able to run. On a `guard` host, work that arrived a head start earlier
than the try is that head. It goes first, also between the arms, and the try
records that time as wait. On a `cgroup` host the try passes it. A second try can run beside the first, but it passes no head: behind
an older development run it waits for the first try and then for that run.

The place has the bound its try has: what is left of the run budget and of the
one wait bound, 19,800 s at most. Each part of it is stopped by its writer. The
landing's clock ends the arms and closes the place. After a `kill -9` of the
landing, the farm session ends with its input, and this host's ticket with its
lock. A farm run goes on alone. The controller sent the seconds that were
left, and the executor stops its gates there with
`CancelReason.PLACE_BOUND`: an infrastructure receipt, no verdict. Before, only
the service limit of 12 hours ended a fail-fast run. Until the end a waiter
on a `guard` host prints that it waits for `live service under
trunk-worker.precheck.lock`. On a `cgroup` host it names the waiting tries. Then
it is admitted in queue order.

An older controller's landing still has a place for one arm at most. If the
session is lost, development work can enter between the arms, and the landing
prints one line that says so.
On 2026-12-30 each batch still took a new ticket. A proof waited six minutes
behind one gate, so it was older than the new ticket's two-minute head start.
It held the host for 12 minutes, and the landing charged them to the try's run
budget. Postsubmit and worker proofs keep no place: they yield between batches.

A gate's result is final when the gate ends. The batch then reserves the next
ticket, inside its grant and only when a batch follows. If that fails, for
example on a full disk, the run stops as `GateHandoverFailed`. It is an
infrastructure stop, and its receipt lists the finished gates' passes and
failures.

No new arrival can pass an older job after its priority window. A running
job keeps its grant. The numbered lock budgets concurrent
builds. The [host capacity transition table](host_capacity.md#farm-placement-and-admission)
separates workspace admission, resource grants and publication. A separate
integration lock preserves publication order. A command-free collector
tries the host collector lock even while every numbered slot is occupied
and skips protected targets.

The priority check in `formal/quint/molt_farm_admission.qnt` covers the
late-arrival boundary. Its historical growth model assumes each writer
declares a bound. It cannot establish physical isolation for sparse images.
Storage authority owns the backing allocation and overrun proofs.

### Postsubmit mechanics

Postsubmit runs apart from the landings (`queue postsubmit`): under its own
lock (`postsubmit.lock`), in its own registered sandbox, the landing sandbox's
sibling (`custody_layout.postsubmit_sandbox_path`). Its Cargo target is keyed by
that checkout on the artifact root the storage authority selects, so a landing
never shares its build or waits for it. The landing runner starts it after
each publication and when the queue drains. It fetches
main and compares it with `refs/molt/last-green`. A missing baseline or one
outside main's history leaves the verdict inconclusive. Diff-based gates
require a verified base. Before using the sandbox, the runner checks the
existing process guard markers for readers left by a previous pass.

A queued landing starts the postsubmit runner, and since HF-937 a fast landing
does too, after its push is confirmed (`molt_dev_queue._start_postsubmit`): main
took hundreds of fast landings while postsubmit last ran on 2026-11-16.

A custody hold outlives its writer. A publication and `queue status`
both check whether the hold still blocks work. A farm hold requires a
cancelled, collected or vanished run and an observed release of the
collector lease. A guard hold requires a fresh check of sandbox readers.
Missing farm evidence keeps the hold. Two liveness probes can share a
read lock. Only an exclusive writer can clear the hold, after checking
again. If custody clears while a writer is finishing, the writer checks
for a missed publication after releasing the lock. Closure permits
another attempt and says nothing about its verdict.

Each postsubmit start also requests the instruction signal for main's head
(`_request_instruction_signal`, HF-222 F1): a detached, single-flight worker
counts the tip on the Intel Mac mini and writes its verdict to the
instruction store (tools/PERF_AUTHORITY.md). Postsubmit never waits for,
reads or fails on it; `queue status` prints its newest verdict line.

`_run_postsubmit_gates` uses the ordinary gate preparation and executor with
`keep_going`: every selected gate runs, read-only checks one at a time, and one
`CandidateFailure` names each failed gate. A first-failure stop let a red static
check hide every later gate; no run from 2026-11-01 to 2026-11-16 reached a
Cargo gate (HF-937). A gate whose tests do not collect is reported and skipped.
When the farm is enabled, the selected host's share runs concurrently with
gates tied to Primary. The controller keeps the farm collector on its main
thread to preserve remote cancellation custody. Work refused by the farm runs
once through Primary's ordinary admission in `postsubmit-fallback`. The
controller reads that share and the two initial shares before publishing one
verdict for the exact head.
Runner, custody and cancellation faults still stop at once. Heavy
continuations retain completed gates and use numbered `postsubmit-rest-N`
namespaces for cancelled or skipped work. Each continuation keeps its own
executor receipts, streams, whole retries and test isolation, preserving earlier
evidence. Failure collection reads only these known attempt namespaces, and
passing pytest admission requires JUnit beside that gate's exact successful
stream, including the executor's numbered launch attempts. Failure isolation
reads the latest attempt's evidence and retains the original gate identity.
An unclean failure never enters a continuation and records inconclusive main
health without suspect commits or restoration advice. A gate's declared share admits it and sizes its workers; its kill limit is
its block's grant, fixed for the block (`memory_limits.BlockMemoryLedger`). A
gate over its own share runs on and its record gains `share_overrun` (peak,
share, block budget, three largest trees), which `tools/gate_yield.py`
counts. The guard stops a gate only when the block's trees together exceed
the block grant, and then only the gate furthest over its share; that gate
reruns alone, in any round, with the whole grant. Until 2026-12-11 the share
was also the kill limit: 27 of 33 recorded memory refusals were a gate over
its own share with at least 4x host headroom, and 0 of 13 retries passed. Memory pressure
that also stops the rerun alone stops postsubmit as inconclusive without
replaying independent gates.
Cancelled work can still
repeat; independent-collection scheduling remains a separate optimization.
Postsubmit shares the development class in batches of consecutive heavy gates
with the same declared memory demand. That class and a landing's integration
class never wait for each other. Reserve half the CPUs and one Cargo tree
(8 GiB, at most half the usable memory) for a landing beside post-submit.
The host reserve and live free-memory check still apply. Release the grant
at each batch boundary so a waiting build can acquire capacity that later
gates do not need.

**Gates that share a batch (2026-12-30, HF-1094).** Two things change for a
landing's try. One batch may take 7 of the 12 CPUs of `molt-linux`: 346 s less
in the model below. And light pytest gates can run beside a comparison. **The
second is correct but seldom happens today**, because few gates have a record of
their work (HF-1603, below). Count on the first only.

Heavy batches run one after another, and each held gates of one demand only. A
comparison is bound by memory: at 14 GiB per job it leaves CPUs idle. The light
pytest gates can use
them. So a changed-program comparison can share its batch with pytest gates.
Two facts of the run must hold. The host's definition states the CPUs of one
batch for this work (below), and the run collects its failures. A Mac try and a
host without that statement keep the old batches: a shared batch asks for an
exact width, and there it would ask for the whole host. Every pytest gate that
meets three conditions can join:

1. *It states its demand.* It declares its worker memory
   (`--molt-worker-memory-gb`).
2. *It has no dependency.* It belongs to no ordered rule, and it is no exact
   replay.
3. *It is light, and it fits at full width.* The comparison takes half of the
   batch's CPUs, or fewer if it has fewer programs. A light gate needs less
   memory at all the CPUs of the batch than comparison jobs would need on the
   CPUs that the comparison leaves. The jobs' memory plus the sessions' memory
   at full width leaves one Cargo tree (8 GiB) of the host free, as a
   post-submit does. The place of the try (`widest_batch`) states the most
   CPUs and the most memory that one batch gets on that host. It counts the
   shared batch, which both sides form with one function (`shared_batch`).

The third condition picks the partner. **A pytest session keeps its launch
width for life:** xdist takes its worker count at the start, and nothing adds a
worker later. A long session that starts beside a comparison stays narrow after
the comparison ends. So a session joins only where it could have all the CPUs,
and its low memory per worker marks it as light. With 7 CPUs on `molt-linux`
the comparison runs 3 jobs (42 GiB), and gates of up to 2.5 GiB per worker join
(17.5 GiB, less than 4 jobs or 56 GiB). The native bootstrap file (8 GiB per worker, 56 GiB) and the gates
of 18 GiB per worker do not. The bootstrap file then runs alone on all 7 CPUs.
The memory test is a proxy: a long gate with a small worker joins too, and it
starts narrow if the comparison still runs.

*The light gates must be worth the CPUs that the comparison loses.* The
comparison also keeps its width for life. One light gate of 3 s would hold 93
programs at 3 jobs: about 599 s, against 384 s alone at 5 jobs. So the join
needs the recorded work of both sides. `W` is the work of the comparison in
job-seconds, and `L` is the work of the joined gates in CPU-seconds. The batch
has `N` CPUs. The comparison gets `j` jobs in the batch and `a` jobs alone (the
CPUs of the batch, or fewer where the host's memory holds fewer jobs).

- One after another: `W/a + L/N`.
- Together, if the light gates end first: `W/j`.
- Together, if the comparison ends first: `(W + L)/N`. This is never more than
  the time one after another, because `a` is at most `N`.

So the gates join if `W/j < W/a + L/N`. The rule counts all of `W` as work that
more jobs make faster. The shared stdlib build is not, so the rule asks for a
little too much light work, never for too little. For 93 programs at 17.4 s, 3
jobs, 5 jobs alone and 7 CPUs, `L` must be above 1,510 CPU-seconds. Landing 212
had 2,563.

The records are the receipts of the newest 50 runs with more than one heavy
batch on that host (`recorded_gate_work`). A pytest gate's work is its newest
passing `child_cpu_seconds`. A comparison names other programs each time, so its
work is the newest passing comparison's job-seconds for one program, times its
programs. A receipt states how many programs a comparison ran, without the
skipped ones (`compared_programs`). Only a comparison has that field, so no
other differential command can give the cost.
**No record, no join**, for a gate and for the comparison. So nothing joins
before the first comparison that passes with this change.

After that, a join stays rare. The record's key is the exact command, and test
selection changes the command from landing to landing. A review of 2026-12-30
counted the light work that has a record in seven candidate runs:

| Run | Light gates known | CPU-seconds known |
| --- | --- | --- |
| `57a6985ba1` | 3 of 17 | 59 of 522 |
| `01b88db8da` | 11 of 19 | 202 of 552 |
| `8b2961377e` | 1 of 14 | 51 of 838 |
| `8d51f0f7b6` (has a comparison) | 4 of 28 | 87 of 3,626 |
| `aa685bf314` (has a comparison) | 26 of 28 | 3,778 of 3,952 |
| `b78e8bb03a` | 8 of 31 | 310 of 2,545 |
| `8fcdb46c3e` (landing 212) | 22 of 32 | 1,187 of 2,563 |

Landing 212 would not join: 1,187 is below 1,510. Mainly a run that repeats an
earlier selection joins. HF-1603 owns the repair: one reader of the history,
keyed on the identity of a gate.

A model from the receipts of 2026-12-30 compares the partners. Its inputs are
the 32 light gates of landing 212 (2,563 CPU-seconds), 93 programs at 17.4 s
each with 60 s for the shared stdlib, and the bootstrap file at 12,000
worker-seconds. It is no measured landing. The third row assumes that all the
light gates join, and today's records do not allow that.

| Plan, 7 CPUs | Seconds |
| --- | --- |
| One after another | 2,664 (3,010 with 6 CPUs) |
| Comparison (1 job) beside the bootstrap file (6 workers) | 2,485 |
| Comparison (3 jobs) beside the light gates, then the bootstrap file | 2,392 |
| All work divided by 7 CPUs | 2,320 |

A session that can add workers while it runs would change the answer. The
bootstrap file could then start beside anything and widen. That is the next
lever, and it is not built.

`molt-gate` has 24 GiB. A shared batch does not fit there, so nothing changes.

The batch asks for its exact size, and **it never waits for it**. That size is
also its declared floor: its members run at once, so the floor of one member
says nothing about the batch. A lease keeps its width for life, so a narrow
start is no choice, and a wait can cost more than the join saves (272 s in the
model). Behind the base arm the wait on paper is up to 330 s. Behind the bootstrap file of a second try it is about 1,700 s
(12,000 worker-seconds on 7 CPUs). So the admission decides at the batch's turn.
If the full width is free, the batch starts. If its first attempt gets no lease,
the joined gates run in the serial order, which can start narrower. That attempt
fails in three cases: too little of the host is free, another job is ahead in the
queue, or another process holds the class lock for that instant. The third can
give up a join on a free host. The answer comes from the admission itself. No
other job can take the host between a check and the lease, and there is no timer.
The try queues for its first serial batch before it leaves the queue, and it
keeps its arrival time. The serial batches have the old widths but are not
exactly the old batches: gates that did not join have already run apart. So a
refused join can cost one more batch.

*A landing on a green main gains nothing from the join.* That run stops at its
first failure. In a shared batch the failure would cancel its peers, so it keeps
the serial order, cheapest gates first. The 7 CPUs of one batch do apply there:
346 s less in the model (3,010 s to 2,664 s).

*Disk.* Each writer of a farm run has its own target, so the slot reserves for
all gates that can write at once: the comparison and as many pytest sessions as
the plan runs together (`FarmDemand`). It was the largest single growth. With no
records that is 4.05 GB instead of 1.35 GB. The sum is a bound, not a sum of
per-gate facts: each record is the change of the whole slot, so it can count a
peer twice. It also applies where nothing joins, because the reservation comes
before the batches. The floor is the same. So a try on a nearly full host can
now reclaim space first, and it is refused if that does not free enough.

The comparison starts first. While it runs, its CPUs are
reserved, and the sessions share the rest. When it ends, later sessions get its
CPUs. Each compiler of the comparison sizes itself to its part:
`MOLT_HOST_SHARED_JOBS` is the shares of the batch times the jobs of the
harness. The pytest sessions do not get the variable. Their worker count already
is their part, and a test that reads the CPU count of the host must read the
real one. The second run of a mismatch is still at one job of its gate, but
sessions can run beside it.

Only one comparison shares a batch: a second one would take CPUs from the
sessions while it runs. These gates stay alone:

- A pytest gate that declares no worker memory. The split WASM bootstrap test is
  one. It used 8.3 CPUs, and its 900 s bound has about 9 % left.
- A Cargo gate. It declares one envelope for its tree, not a demand per worker.
- The backend prebuild, and every gate of a run that stops at its first failure.

A pytest gate with shared Cargo access waits for the shared builds ordered
before it. A comparison is no longer such a build. It makes no product that a
test declares as its input. The backend prebuild keeps its own edge. The old
edge dates from the time when all gates wrote one Cargo target (`d3cf8e3133`).
That is still so outside the farm's run workspace. There a second build can
replace a file between the first one's exit and its read (HF-1051), so the edge
stays. The rule reads the target of each gate (`shared_cargo_target`): a session
waits for a comparison when both write one target. Two sessions that share one
target still overlap there, as before.

*The CPUs of one batch are a fact of the host* (owner, 2026-12-30: 7 of the 12
farm CPUs for one batch of a landing try). `batch_cpus` in
[the inventory](../../tools/cross_hosts.toml) states them for `molt-linux`. A
host that states none keeps half (`farm_worker_limit`), and so does work that is
not a landing try. The run's record carries the value beside the host's
snapshot, so placement and the worker read one fact.

**A gate that its class can never hold (2026-12-30, HF-1602).** A class is a
fixed part of the host. A gate's declared least demand can be more than the
whole class. No wait helps such a gate. Until HF-1602 the first one ended the run: at
b59fcaec93 the x86 run stopped after 8,853 s, and no gate got a verdict.

The executor compares every heavy batch with the class once, before the first
heavy gate. It compares the totals of the class, never the live free memory.
What happens next depends on the run:

| Run | A gate that cannot fit |
| --- | --- |
| Post-submit | does not run. Every other gate runs and gets its verdict. |
| Try, or any other run that takes a share | stops the run before its first heavy gate. The landing is refused. |
| Landing on the integration slot | takes no share, so no class bounds it |

Later gates read the backend prebuild. If it cannot fit and a selected gate
reads it, a post-submit run stops too, with the same message. No other build has
declared readers. The order of a rule's gates, and the order on a shared target,
are orders between writers, so they stop nothing. One rule has a reader that is
not declared: the second gate of `runtime-wasm-signatures` compares the pair that
its first gate builds. If the first gate does not run, the second fails by name.

**A measured peak never bars a gate (slice 2).** A recorded peak is a fact of the
gate and of the grant that it ran with. The backend sizes its work to its grant,
so a peak from a larger grant does not say what the gate needs in the class. It
also kept the gate out of the class, so no run could ever correct it. One
function (`_gate_work_demand`) therefore caps the measured floor (peak and 25 %)
at the class: such a gate asks for the whole class and runs alone with it. A
declared floor is not capped, so `NeverFits` means only a declared size above
the class. No other admission value changes: only a floor above the class moves,
and no such gate could start before. Dropping the larger record instead would
lower floors that the class can meet: the changed-crate gate peaked at 10.5 GB
with 22.0 GB, and its floor would fall from 13.1 GB to the declared 8.6 GB. The
peak of a run that failed by itself counts as before. A killed run counts for
nothing.

The same cap holds for a try on the whole host. Total memory less the reserve is
never all free on an idle host (molt-gate: 23.7 GB, and no grant above 22.4 GB).
So a demand for the whole class waits for every peer and then starts with what
the live sample leaves (`host_capacity.admit`, HF-1455). It never starts below
its declared floor, which the demand carries (`Demand.declared_floor_bytes`):

| Gate | Declared floor |
| --- | --- |
| Cargo | 8 GiB for the whole tree, whatever its CPU count |
| Differential | 14 GiB, one compiler tree |
| Pytest | one worker at its declared size (at least 1 GiB), 8 GiB if it builds, or the grant of an exact replay |
| Any other | 1 GiB |

Owner, 2026-12-30: "Yes" to "May a gate whose measured floor is above its class
start with the whole class instead?" The bound of that question: never below its
declared floor (14 GiB differential, 8 GiB Cargo). The memory caps, the guard
values, the 8 GiB reserve and the 25 % margin do not change. The answer covers
that rule only.

**A peak counts each address space once (HF-1478).** A process that spawns a
child shares its memory with that child until `exec`, and `/proc` shows the same
resident set for both. On 2026-12-30 a sum over processes read 14,025 MiB for a
build that held at most 9,184 MiB. On Linux, both samplers
(`molt.process_model` and `molt-host-process`) ask the kernel (`kcmp`) whether a
process that has not called `exec` runs in its parent's memory. If it does, its
row says 0. A plain fork has its own address space, so it still counts in full.
If the kernel gives no answer, the row counts as it did before, and no receipt
says so. The Rust sampler asks on every Linux target. The Python sampler knows
the call's number on aarch64 and x86_64 only, and has no answer elsewhere.

A receipt records the corrected sum as `peak_rss_bytes`, and the guard compares
its caps with it. A fixed cap does not change. A live cap does: a guard with a
dynamic limit and no kernel-held grant adds the sum to the available memory, so
its cap follows the corrected sum. The old sum added memory that the host had
not lost. No margin, reserve or declared floor changes.

Older receipts keep the larger number. The demand history keeps the largest
peak, so a floor falls only when newer runs replace the old ones. The pass
history (`passed_peaks`) keeps the least peak of a gate's passes, so one new pass
lowers it at once. A later memory stop is then red more often.

The placement and the worker's entry check use the same two sizes, but compare
them with the whole host, also for post-submit. So entry asks for all that the
largest gate asks for (15,096,456,971 bytes for the regex gate), and only the
gate's own lease uses the lower start. That is on purpose. The class already has
the part of a landing taken out, and a landing's lease would count against it once
more. With the class at entry, a post-submit would wait for a landing that it can
run beside. A demand that names no declared floor starts with nothing less than it
asks for.

**A memory stop measures the class.** After a stop, the gate runs once more, alone
with one worker and the whole class. A first stop is final only if the gate
already ran that way: a pytest session alone with 12 workers can still pass with
one. A gate that has only one job has no narrower run. At b59fcaec93 the LLVM
differential (gate 130) was alone both times, and it was stopped at
15,188,602,880 and at 15,119,917,056 bytes.

| Run | The final memory stop of a gate that is alone |
| --- | --- |
| Post-submit, and the gate has a recorded pass on this host whose peak is within the grant | red. The gate fitted before, so the product grew. |
| Post-submit, and it has none | not run, with the bytes at the stop, the grant and the class. The run is `unproven`. |
| Try | refuses the landing |

A try has the whole host, so its stop speaks about the candidate. The post-submit
class is the host less a reserve that the owner holds. Whether a gate that never
passed there fits in that part is a fact about the reserve. After one measured
stop it goes to the owner with the number. HF-1602 owns that state and its
closing test.

A pass is a fact about one command on one host (`passed_peaks`). It is the least
whole-tree peak of every kept receipt, the later batches of a run included. It
sizes nothing. The farm run gets it in its request (`gate_passes`), and the
controller's own share reads its own receipts. If the last receipt with a pass is
retired, a stop is `unproven` again. The key is the gate's declared command.
Post-submit adds options to some pytest commands to record their inputs, and their
context differs in each run, so the key leaves them out (`without_observation`). A
gate whose command names a commit does different work for each commit, so it
matches only a run of that same command. A receipt that cannot be read is named in
the output of the run.

The red verdict names the whole gate (`GateMemoryStop`), even when another gate
has failing tests. Only a pass of the same gate on the same cell repairs it, and a
pytest or differential gate needs at least one passing case.

A differential has a guard of its own inside the grant, with a slightly lower
limit. Post-submit reads its stop as the same memory stop only if each backend
result of each failed program that is no pass is that guard's typed stop
(`rss_limit_exceeded`). A wrong answer on native beside a memory stop on WASM, a
failed allocation, and a program that prints the guard's words all stay red.

A landing that runs the gate still refuses on a stop. Two cases do not refuse a
landing. A gate can grow and still fit the whole host but not the class. A
landing can also not select the gate. Post-submit then goes red if the gate ever
passed in the class.

**Expected first run of the regex differential in the class.** Its only x86 peak
is 15,519,776,768 bytes with a grant of 22,032,249,856. The class is
15,096,456,971, so the same peak is 423,319,797 bytes too high. The backend does
not shrink enough to rely on. It admits a batch worker while the expected peaks
fit in the grant less the backend's own memory. The first expected peak is
512 MiB. A grant of 22.0 GB has room for 41 such workers and one of 15.1 GB for
28, less two for each GiB that the build itself holds. Both can be above the 24
CPUs, so the number of workers can be the same. The main backend process does not
shrink. The expected result is a memory stop. If the gate is not stopped, it is
red: in the measured run three of its four programs failed by themselves
(a build timeout after 602 s and two mismatches; HF-1350 and HF-1336 are open).

The gate is recorded as not run (`NotRun`: the gate, its floor or its grant, its
class and its stop in bytes, and the farm host). Not run is never a pass:

| Record | Every gate that ran passed | A gate failed |
| --- | --- | --- |
| Farm receipt and terminal (`TerminalStatus`) | `unproven`, with `not_run` | `failure`, with `not_run` |
| Post-submit verdict (`PostsubmitStatus`) | `inconclusive`, with the gate in `not_run`, `deferred` and `error` | `red`, with `failures_complete` false and the gate in `deferred` |

Neither verdict moves `refs/molt/last-green`. An inconclusive verdict also
leaves an earlier red one in force. A gate with a refused toolchain is a
different case: the Mac share runs it. A gate that is not run has no second
host, so no share takes it over. The collector accepts `not_run` from a
post-submit run only. A landing prints the gate, its floor and its class.

The same tip gets the same answer, so it does not run again. The verdict in the
evidence store is the key: its commit, its `last_green` (which selects the
gates) and, for each gate of `not_run`, the class and the floor or the measured
stop. Before a run, the queue reads each floor from the demand history and each
class from one host probe (`trunk_landing.postsubmit_fit`). If one of them
changed, or cannot be read, main runs again. A stop with less than the whole
class free is not final, so main runs again after it too. A lost farm or any other stop leaves `not_run` empty and
keeps its retry. On 2026-12-30 the tip 2a48f9991e ran twice.

**Native corpus (2026-12-16).** The full corpus is a separate keyed action.
The trunk verdict keeps changed-program comparisons and the selected smoke
tests. Split out the full run before scheduling their backend producers.
Its command still fails on any resolved failure. Compare published program
outcomes with the previous measured commit. A newly lost pass stops the line
and identifies the intervening commits. Existing failures stay red in the
ledger. A partial result cannot replace a completed measurement.

Give the batch its own grant. The existing
process pool distributes the files across at most the granted CPUs. Each
worker closes its compiler before exit. The differential scheduler may
reduce concurrency for memory or disk pressure. A replay alone requests
one worker. Keep the single keyed result stream and item deadline.
Size the grant from an individual compiler tree. In 7e3be5c2 one worker
reached 11.12 GiB against 11.03 GiB. The prior estimate divided a peak of
21,222,116 KiB across four concurrent workers (e45f34e3). Their peaks need
not coincide. The resulting 7 GiB share admitted two workers in 230778ff
that together reached 16.12 GiB against 14.06 GiB after 731 programs.
With the existing 25% margin and rounding up, reserve 14 GiB per worker.
The 15,096,453,120-byte postsubmit budget admits one. A grant of 28 GiB
admits two. The scheduler and the differential receive the same unit.
The guard and item deadlines stay unchanged. The interrupted measurement
is a lower bound. A complete guarded run is still required.

**Changed-program comparison (2026-12-30, HF-1596).** The gate asks for one
job per program. The host grants the jobs, by the same 14 GiB unit as the
corpus. The verdict of a program must not depend on load. A parallel run
could change it in these ways:

| Cause | Before | Now |
| --- | --- | --- |
| A wall-time bound expires while the program waits for a CPU | a failed program | the bound runs on admitted time |
| Two workers' result rows interleave in the one file | an unreadable row, no verdict | one write per program |
| A lock wait reaches its bound | a compiler failure | infrastructure, no verdict |
| A program's own wall-time bound expires under load | a different text in one of the two runs | a mismatched program runs once more, at one job, and that comparison decides (HF-1599); the gate turns this on with `MOLT_DIFF_RERUN_WITHIN_S` |
| The guard stops a tree for memory | a typed resource stop | the grant holds the sum of the declared shares, and each compiler sizes its workers to its part of the memory and the CPUs |

The grant is the budget pool. Its owner is the gate, and it ends with the
batch. A gate waits for its grant in the existing admission state. The part of
one job (`MOLT_HOST_SHARED_JOBS`) sizes its compiler. It is not a kill limit:
the guard stops the tree at the whole grant, so one job may exceed its part
while the others leave room.

*Admitted time.* A bound exists to stop a hung program. Linux keeps the
run-queue delay of each thread in `/proc/<pid>/task/<tid>/schedstat`. The
worker reads it over its own tree at most four times a second. It subtracts
from each interval the longest delay of any one thread. It charges at least the
tree's CPU time divided by the CPUs of the host. So a blocked program is
charged in full, and a guest with too many spinning threads still ends.
The bounds keep their values. A `--deadline-s` suite deadline stays on wall
time. A host that does not report the delay (macOS, Windows) runs a named
comparison with one job.

Admitted time does not remove two costs of sharing. Neighbours compete for
memory bandwidth and caches while each thread runs. A job also waits for a
shared product that another job builds, and that wait is charged to it. Alone,
the program would build the same product inside the same bound.

*One run at one job (owner, 2026-12-30).* No clock of the harness can see a
bound inside a program. So a mismatch at more than one job is not yet a
verdict. A mismatch means that CPython and Molt both ended by themselves and
their text or exit status differs. After the parallel jobs end, the same harness runs that program again,
once, at one job inside the same lease. "One job" counts the jobs of this gate
only. Nothing else gets a second run: not a pass, a timeout (HF-1600), a memory
stop, an infrastructure stop, a failed build, two backends that disagree, a
pinned outcome that did not hold, or a program that already ran at one job.

A crash gets no second run either. A crash is a Molt program that a signal, an
abort or a fatal fault ended, when CPython did not end that way. The return
code decides that, never the text. Load does not crash a correct program. A
crash at five jobs that passes at one job is a race or a use after free, and it
must stay red. An exception that only Molt raises ends with exit 1. That is a
mismatch, and it gets the second run.

The return code cannot show three crashes. Each can end with a plain exit 1,
so each counts as a mismatch and gets the second run:

- A Rust panic in the runtime. The gate builds the guest runtime with the
  `dev-fast` Cargo profile, which unwinds. The entry macro
  (`with_gil_entry_body!`) then turns the panic into a Python exception. The
  shipped runtime (`release-output`) aborts instead.
- A WASM trap that the host reports as exit 1.
- A crash in a child process of the program.

If such a program passes at one job, the gate passes. The receipt still names
the program.

Only a second `pass` or `fail` replaces the first result. A second run that
ends as a timeout, a memory stop or an infrastructure stop compared nothing,
so the first `fail` stands.

`MOLT_DIFF_RERUN_WITHIN_S` is the switch and the bound. The presubmit
differential gate sets it to its own deadline, or to `inf` where it has none.
The deadline includes the try's: a farm run receives the seconds of run that
its try has left (`try_run_seconds_left`), and its host counts them down from
the admission. A wait for the host does not spend them. Zero means that no
second run fits.
Unset, no program runs again and the row reader hides nothing. The honesty
calibration, the nightly shards and the postsubmit corpus never set it. A
second run starts only if its whole reservation fits before the deadline, on
wall time, because the gate's guard kills on wall time. A program that cannot
start in time keeps its first verdict.

The second row holds its own jobs and the status, reason and jobs of the first
run. The gate prints each program that failed at first and then passed, adds
it to `flakes.json`, and the landing receipt and commit message name it.

`--jobs 1` stays the parity authority. The registry line in
`tools/REGISTRY.md` changes only after one host runs one program list at one
job and at N jobs and gives the same verdict for each program.

Subsequent batches use the same numbered receipt namespaces as retries and
retain the original gate ordinals. Pytest
writes JUnit beside each gate's logs, using its built-in `--junitxml` and xunit1
file attributes. The aggregate `<head>.<run>.postsubmit-result.json` receipt records
the outcome, test node IDs, prior green, suspect commits, exact restoration
commands, gate-output directory and any infrastructure error. A failed receipt
orders later work; a new invocation can requalify the head after a repair. `queue status`
includes these receipts; there is no additional registry.

A verdict qualifies a tree. The runner selects the union of gates triggered by
the net diff from the last green tree to the newest published tip. A green
verdict advances last green to the tested tip and covers every publication
through it. A Rust change reverted before that tip leaves no test obligation
for the intermediate tree. A red, cancelled or inconclusive run leaves the
green baseline in place. On 2026-12-09, `3b2c0d1801..1565dedce2` changed
1,108 paths and selected 136 gates.

Completed farm and local gates share one receipt even if main advances during
local admission. An interrupted receipt cannot authorize publication. On
replay, the same dependency check as for a completed run decides which gates
must run again. Deferred work needs its own completion before it counts.

After each run the runner fetches main and repins to its current controller.
A sweep finishes on the commit it admitted. The upstream tracking ref holds
the newest pending tip, so later publications replace earlier pending tips
without interrupting local or farm gates. The writer holds the postsubmit lock
through closure and receipt publication. After releasing it the writer fetches
again. A publisher that missed the lock is covered by that fetch. A publisher
arriving later can launch the next writer. A green ancestor advances last green
by compare-and-swap. A red ancestor retains its evidence. Culprit search and
revert require the tested tip to remain current. A rewrite that removes the
tested commit from main invalidates its verdict.
Under that lock each writer advances the publication sequence of the newest
retained receipt. Readers order numbered receipts ahead of earlier unnumbered
ones. The guest clock can step backwards, so `finished_at` measures age only
for numbered receipts.
`refs/molt/last-green` is the newest commit of main's history with a green
verdict. A passing run
durably publishes the exact-commit verdict before updating the ref. It then advances the ref to its tested commit when main's tracking
ref still contains that commit. One transaction verifies the observed tracking
ref and swaps the ref from the old baseline, an ancestor of the tested commit,
so the ref never moves backward or off main's history. A failed final ref
transaction preserves the durable verdict and existing baseline. The next pass
applies the newest decisive verdict when it is green, past the ref and still
in main's history, before it selects its diff. On 2026-12-10 the
verifier required main's tip: green `b744c26b72` arrived after 7.8 h and 8
landings, and the ref stayed at `3b2c0d1801`. A RED
verdict is visible before culprit isolation begins on the first-parent range.
An automatic revert requires main still to point to that tested tip.

`PostsubmitStatus` is the verdict authority. RED requires a
`CandidateFailure`: a gate failed for its own reason, this run's own JUnit lists
a failing test (even when its gate's command passed), or main's own gate policy
is invalid. Any other driver, guard or storage stop, with no evidence of a
candidate failure, is INCONCLUSIVE, with its error in the receipt; so is a
failed pre-publication ref check. CANCELLED
means the run's head was not main's to qualify. Only RED lists suspects and restoration
commands, and only RED orders later presubmits. An inconclusive run exits unsuccessfully if the tip stayed in place. A new
publication triggers a fresh attempt. LUCI Buildbucket makes
the same split: FAILURE for the input, INFRA_FAILURE for the infrastructure
(https://chromium.googlesource.com/infra/luci/luci-go/+/ad07866c5533/buildbucket/proto/common.proto).

A RED receipt (`molt.postsubmit-result.v2`) names each failure as one typed
`molt_dev_policy.MainFailure`: a TEST is a failing pytest node; a GATE is a
gate that failed without naming a failing test (a Cargo test or Clippy cell, a
scanner, or a pytest gate that crashed before any report), recorded with the
bound command and toolchains postsubmit ran. A receipt of an older schema
is no result. Readers skip it. `refs/molt/last-green` bounds tip selection.
Before 2026-12-07 a failed non-pytest
gate left `failing_tests: []`: 3 of 11 RED runs (two Cargo cells) stopped no
landing and gave the culprit search nothing to probe.

### Admission for fast landings (HF-1030)

On 2026-12-19 the pinned controller at `551220213b` planned a repair of
the one recorded retirement failure. Its dry run deferred the stdlib
audit. Its actual run on `5e37e16043` admitted all 44 gates, including
22 in the timed trial. Changing the health flag had promoted every
postsubmit gate. A repair that passes its entire presubmit and fixes
the recorded failure could be refused by an unrelated deferred gate.

On 2026-12-23 the owner authorized a complete same-cell comparison
to land on red main when no test gets worse. The receipt records both
failure identity lists and `red.change` as `unchanged` or `reduced`.
A full repair has an empty candidate list. Compiler lanes still require
fresh review. Static failures refuse admission. Incomplete evidence leaves
the comparison undecided.

The comparator checks recorded passes, including pytest cases and
differential programs. For direct `cargo test` gates the closed libtest summaries
and case rows identify passes and failures by command, cell and test path.
Removing or ignoring a passing case loses that pass, unless a retired-test
row proves the removal as described below. A failed case can
remain red or pass. Timings and Cargo build output do not identify it.
An incomplete binary or a duplicate path across binaries makes the
comparison undecided. Target labels on stderr cannot order stdout rows.
A cache entry without test identities requires replay.

While main is
red or awaiting a verdict since its last green commit, fast landing and
the queue select the candidate's affected work once. Static checks must
pass on the candidate. Run the trials on the candidate and on a detached
checkout of its exact upstream commit on one try clock (see "Wait and run"
below).
The same worker controller writes both sides' observations. During pinned
landing the worker runs the admitted driver's commit. The candidate tip
supplies the Git bundle containing both revisions. The request explicitly
marks a base replay, including when the base is the controller itself.
Replay keeps local gates local and admits remote gates only on the candidate's
farm host. A busy host is a wait, outside the run budget. An absent host stops
the comparison. The verdict still checks the recorded target triple, Python
version, backend profile and gate cells independently. A cached pass
can serve a comparison only with its closed observation for the exact
commit, gate and execution cell. A missing observation requires execution.

#### Wait and run

On 2026-12-30 the owner approved this rule: a landing's wait for a busy
farm host does not count against its run budget. The value stayed at 5,400 s.

Later on 2026-12-30 the owner approved a run budget of 9,000 s. The question:
"May a landing try run up to 9,000 seconds instead of 5,400?" The answer: "Yes
but it still shouldn't take that long and some things can be landed directly
and proactively". A compiler batch of nine lanes was modelled at 5,300 to
6,600 s, and its first part was refused at 5,400 s. The value is room, not a
target. A try over 5,400 s is a defect: its report names the gates that took
the time. No memory cap, guard value, floor, margin or class changed.
`TryRunClock` (`tools/molt_dev_try_run.py`) owns the whole try, its base
replay included. A try is in one phase.

| Phase | Entered when | Bound |
| --- | --- | --- |
| waiting | The try is placed, or its host reports the holder it waits for. | 10,800 s in all, the worker queue's own limit |
| admitted | The worker holds its slot. It prepares the environment. | the run budget |
| running | The gates run. A later wait for a gate lease returns to waiting. | the run budget |

The host writes the phase and the holder to `try-phase.json` in the stage.
The collector's read ends when that file changes, so the clock follows a
transition within about a second plus one SSH round trip. An unreachable
host keeps its last phase. The two arms of a comparison can overlap.
Time counts as wait only while every open arm waits, so one arm's queue
hides no work of the other. Between arms the last phase holds.

The first bound reached ends the try and stays. The receipt's `admission`
block names the phase at the end, whether a bound was reached, the seconds
waited and run, both limits, and each wait with its run, holder and seconds.
A try that a bound ends writes a failed receipt. Only a spent run budget
sets `comparison_refusal: budget`. The first refusal that an approval can
cite stays in its own `.refusal.json` for that tree and base. A later try
on the same merge writes `.failed.json` beside it. Main moves when the
approval is used or withdrawn, so nothing cites the file again, and the
receipt store's 30-day limit removes it.

One attempt can last 10,800 s of wait plus 9,000 s of run, 19,800 s in all,
and the static gates before them. Only an attempt that holds the lock for its
whole try keeps other landings out that long (see "Parallel tries"). The
10,800 s is the worker queue's existing limit (`WORKER_SLOT_WAIT_S`), not a
new number.

A try that waited 7,200 s and then ran 5,401 s is refused. One that waited
the same and ran 5,399 s is not.

#### Parallel tries

On 2026-12-30 the owner approved this rule: two landings may run their tries
at the same time, and the integration lock covers the push. A landing that
loses the race merges the new main and tries again. Its third attempt holds
the lock for the whole try, so it cannot lose to a local landing forever.

`land --fast` is the only client. The queue runner lands one batch at a time
and keeps the lock from base selection through publication, so to a fast
landing it looks like a third attempt. Speculative chains (section 5) stay the
queue's own next slice. Both paths publish under the one integration lock.

**A queue batch still holds the lock while it waits for the farm.** The lock
fixes the base for the whole batch. A failed batch splits, a passing half
lands, and the rest retest on that new tip. The batch has no attempt count and
no last attempt that holds the lock, so without the lock each fast landing
could make it start again. The candidate chain of section 5 is what can remove
the lock from its tests. Until then the batch's wait is shorter than the
10,800 s of the landings behind it: 3,600 s (`LOCK_HOLDER_WAIT_S`), the bound
it had before the wait split. On a green main it bounds the wait for a held
host and for the Lima build volume, and the batch stops with the holder's
refusal. On a red main it is the wait bound of the batch's clock, candidate and
base replay together, and a failed receipt names the holder. The green batch's
run then waits for a worker slot on its host under the worker queue's own
10,800 s, as before the split. That wait can outlast a landing that waits for
the lock, which then stops as `lock_held`.

| State | Owner | Ends when |
| --- | --- | --- |
| trying, lease `publication` | The attempt. It holds no integration lock. | The try passes, stops the landing, or main moves. |
| publishing | The attempt, under the integration lock. | The push is confirmed, refused, or main has moved. |
| published (`Landed`) | The landing. It holds no integration lock. | The primary checkout follows main, postsubmit is started and the lane is retired. |
| lost the race (`LostRace`) | The landing. The value names the tested base, the new main, the stage and the finished receipt, if any. | The next attempt starts, or the landing stops after its third. |
| trying, lease `whole-try` | The attempt, under the integration lock from before it reads main until it ends. | As the first two states. Only a push from outside this repository can move main. |

The third attempt takes `whole-try`. So does every attempt under
`--owner-approval`, because its refusal proof names one base.

**A lost try stops at once.** The base watch ends the gates or the base replay
within its 30 s interval. The loser then restarts when a landing that waited
for the lock would have started. Its lost work costs farm time, not latency.
Publication reads main before it waits for the lock and again under it. So no
tree is pushed on a main it was not tried on, and a comparison on a red main
is always against the base it lands on.

**The lock covers the publication check and the push.** Three steps follow the
push. They run after the lock's release, a third attempt's too. Each needs
only the lease of the state it moves:

| Step | What it needs | Ends when |
| --- | --- | --- |
| The primary checkout follows main (`follow_main`) | `primary-checkout.lock`. Its holder is the process that moves the checkout: a landing, the queue or postsubmit. The older of two landings finds the newer main there and moves nothing back. | The checkout is at main, or one line says why it stays. |
| Postsubmit starts | Nothing. Two starters can each launch a runner. The runner's own lock admits one, and that one reads main again before it ends. | The runner exits. |
| The lane retires | The lane's slug lock, its checkout lease and, for the fetch, `tracking-ref.lock`. The landing gives up its checkout lease first. | The branch, the checkout and the record are closed, or one line says what stays. |

**The wait for the lock has an end.** The lock's waiters poll, and no order
binds them. A third attempt cannot lose a race under the lock, but it could
wait for the lock without end. So each wait of a fast landing ends at 10,800 s,
the bound of a try's farm wait. The stop is recorded as `lock_held` and names
the holder. A finished try keeps its receipt. On a green main the next
`land --fast` on that same main reuses it and publishes without a new run. On
a red main nothing is reused: the next landing tries again. A third attempt
that stops here has no finished try. The queue runner has no other work and
waits on.

**Network calls.** An attempt on an unmoved main makes 8: two to read main,
one before it waits for the lock, one under it, the push, and three to confirm
the push. A `whole-try` attempt makes 7. The base watch adds one each 30 s. A
check asks the remote for main's commit and fetches only when that differs.

**Two leases say what the global lock used to imply.** Both are OS file locks.
The writer is the landing process, and the OS ends them when it exits. No
record can go stale.

- `<git-common-dir>/molt/landing-tries.lock`: every live try holds it shared,
  a queue batch included. `disk_guard.py` and the storage migration take it
  exclusively before they move gate evidence, so a live try refuses them. A
  try that must wait for one of them prints one line with the holder.
- `<worktree admin dir>/molt-landing.lock`: a landing holds it exclusively
  until it retires the lane. This is the workspace lease of section 4a. A
  second landing from the same checkout is refused before it changes anything.
  Whatever removes a checkout takes the same lease from its first check until
  the checkout has left its path: `cleanup`, `lane retire`, the sweep after a
  landing and `drift_harvest.py --prune`, which also takes it to release a
  slot. So a landing that carries another lane's tip keeps the checkout of
  that lane's live try. Three removals need no lease, because no landing can
  try there: a base worktree and the queue's sandbox are detached, and a
  stopped `lane start` has no lane record yet.

The receipt's `attempt` block records the number, the lease and each lost race
with its base, new main and stage.

**A try reads main without a shared write.** Git refuses the second of two
fetches that move one remote-tracking ref. On 2026-12-30, 40 of 40 paired
fetches in a scratch repository lost one side. So a try, its publication check
and the pinned controller's launch call `Git.fetch_commit`. The remote names
the commit, and a fetch with no destination brings its objects. It writes no
ref and no `FETCH_HEAD`. `Git.fetch` still moves the shared ref for the queue
and the lane commands. It holds `tracking-ref.lock` for that one Git command.
A push also updates the ref. If that update fails, the push still succeeds.

A lock-free try writes this state in the shared repository:

| State | Owner and why two tries cannot collide | Ends when |
| --- | --- | --- |
| Git objects | Git. An object's name is its content. | Git's own collection finds them unreachable. |
| The lane's branch, index and `HEAD` | The landing that holds the checkout lease. | The lane retires. |
| Base worktree `...-base-N` and its record | The comparison that holds the slot's lock. The Git command that makes or removes the worktree inherits the lock, so a killed comparison's Git still holds the slot. | The comparison ends. The next holder of the slot retires an abandoned one. A record in state `adding` or `removing` says that nothing reads the worktree, so the next holder removes whatever part is left. |
| `landing-receipts/<tree>.<base>*.json` | Each write holds the lock of that tree and base (`landing-receipt-locks/`, a fixed set of stripes). A publication holds it from its receipt's write until its push ends, so a landing of an equal tree cannot replace the receipt before the hook reads it. A push that hangs stops no other tree. | 30 days, by the next receipt's writer. |
| `gate-results/` | Atomic files under the gate's key. Two writers of one key each store a pass. The base slot checks its logs' digests, so a mixed write is a miss. | Not built for passes: HF-1310. A base slot is replaced in place. |
| `landing-queue/results/` | One new file for each stop, never replaced. | 30 days, by the queue runner. |
| `controllers/`, `checkout-provisioning/` | Published by rename, or under the input's own lock. | Their own retirement, which a user's shared lock refuses. |

The evidence root is outside Git. Each farm run and each gate log has its own
directory. Each precheck's executor record has its own name, because two
landings can replay one base at once and the executor reads its record back.
`disk_guard.py` retires them.

**What it gains.** In the seven days to 2026-12-30, fast tries on record ran
37.3 h. Failed tries took 15.5 h of it and pushed tries 19.6 h. Another landing
no longer waits behind a try that lands nothing. Behind a try that lands, it
gains nothing.

**A second try can wait for the farm.** Two tries can need one worker. The
second then waits in the farm queue under the rule above, for at most 10,800 s.
That wait does not spend its run budget, and it holds no integration lock. The
wait for the Lima build volume is part of it: one clock, one bound, one end in
the receipt. A queue batch on a red main uses one clock for its candidate and
its base replay, with the lock holder's shorter wait bound.

**What stays open.** A landing carries its finished gates to a new main only
when that main needs no comparison. `needs_comparison` is true for each main
that is not itself last green, so the winner of a race always leaves the loser
a full comparison, on a green main too. To carry the gates that the move
cannot affect onto a main without a verdict would change admission. The owner
has not decided it.

A carry is a proof only if the gate's key (`gate_result_cache`) is equal on
both merged trees and that key names every input the gate reads.
Root-tree keys (static and unknown gates) are complete for the tree, but any move changes them.
Pytest and changed-crate keys are narrower. They are not proofs yet: a child
process can read an undeclared file, and nothing refuses it (HF-1310).
Today's carry judges by shared test files and Cargo reach. It compares no keys.
A red main also needs the new main's own result for each failed gate. An equal
key on both mains could carry that result too. Otherwise the base runs again.

The owner alone may authorize one fundamental compiler fix after an ordinary
comparison meets the stated refusal condition. Use `land --fast --owner-approval HF-ID`
with the pinned controller. The owner ruling in the named ledger row must
already be on main and remain byte-identical. It contains the literal
`Owner forced landing (fundamental compiler fix)` followed by a backtick
quoted JSON object. Record the owner's verbatim `quote`, ISO `date`, named
`change`, full pre-approval `source` SHA, `reason` and explicit pytest node IDs in `tests`,
including the `defect` node ID. An integrator or worker cannot grant this.
Only `budget` qualifies. The ordinary farm comparison must have reached
its 9,000-second run budget. A try that ended while it waited does not
qualify. The forced receipt cites the digest of that
failed receipt for this tree and base. Publish the ruling before the attempt.
The tested commit must be the exact clean merge of that source and this
base. An ancestor of main has spent its approval, even after a revert.

Run all static checks and compare the declared tests through the ordinary
same-cell comparator. Each ID must close on each side. The named failure
must pass and no base pass may fail. A missing or timed-out observation
inside this set refuses admission. Record all unpaired gates, including
unfinished base results outside this set, as not compared. The resulting
`forced` receipt binds the tested commit and tree, base, ruling, cell,
failed IDs on both sides and unpaired work. The hook rechecks the row
and ancestry before the ordinary lease push. This status never advances
last-green. Start postsubmit immediately. If it attributes a new failure
to the change, the integrator reverts it through normal landing within
one hour.

Base replay retains the latest closed result per gate and cell in the gate
cache, separate from ordinary passes. Its key binds the exact upstream and
worker controller commits, toolchain fingerprints and the base collection.
A failure remains a failure. Interrupted attempts, partial reports and
mutable product producers cannot supply a cached observation.

The base runs only the tests that can change the verdict (2026-12-30). The
verdict reads the base for two sets: the failures that excuse a candidate
failure, and the passes the candidate lost. So a test that the candidate
passed is settled, in a green gate and in a red one. Every other test that
the base collects is open. An open test runs on the base; a settled one does
not. There is one answer to "open", and one process gives it: the base's own
collection.

1. Each base replay carries the nodes its candidate gate passed
   (`SelectedGate.settled`) and all the nodes that gate reported in files the
   base holds (`SelectedGate.known`). They are no part of the gate's identity.
2. The base's collection writes the whole collection, and the open nodes: those
   that are neither settled nor stopped by a `skip` mark.
3. The replay runs the open nodes of its stride under the candidate's worker
   and memory grant (`--molt-run-nodes`). Its digest names exactly these nodes,
   so a session that selects another set fails its collection. A stride with
   no open node does not start.
4. The observation reports each settled node that the base collected as not
   run. A candidate pass of such a node is then no gain, so a partial replay
   cannot answer a pass that another gate lost in the same file.
5. The stored observation binds the nodes that ran and the nodes it reports as
   not run, beside the collection. A part never answers for a whole gate, or
   for another part.

These nodes stay open:

- A test the candidate failed. The base must show the same failure.
- A test the candidate skipped. The change can turn a pass into a skip, and
  only a run shows it. A `skipif` condition closes nothing: each process
  computes it again, and a host probe can answer one way in the collection
  and another in the run. A skip decided in a test body closes nothing either.
- A test that main's verdict names red. The receipt then records its repair.
- A test the base collects and the candidate did not report.

The gate runs whole when the candidate settled nothing: an owner-approved
comparison, an incomplete red verdict, a red verdict that names a pytest gate
without its tests, and a candidate failure that names no test. It also runs
whole when the candidate reported a node that the base did not collect and
that the candidate did not pass. A module can skip itself on a probe of the
host, so such a node may exist on the base. A new node that the candidate
passed is no lost pass, and it holds nothing open. Last, a gate with an open
node runs whole when it has one stride and at most one worker. Such a session
runs its tests in a fixed order, and it keeps that order.

A base that hides a node from its collection by a probe, and would pass it in
its run, stays unseen if the candidate passed that node. That is no loss. It is
a loss if the change deleted the test. The partial replay checks the digest of
the nodes it runs, not of the whole collection. So a base collection that
changes between the inventory and the run can hide a deleted test. A whole
replay ends such a landing undecided, because it checks the whole digest. The
fix is a plugin option that carries the inventory digest. The base's own
plugin reads it, so it takes two landings (HF-1442).

Until 2026-12-30 one open node ran its whole gate. The reason was that every
result then came from a whole session. A test that passes only after an
earlier test of its worker can hide a lost pass when it runs without that
test. There are two paths:

- By a failure. The candidate fails the test. The base fails it alone too, and
  that excuses the candidate. In its whole session the base passed it.
- By a skip. The candidate skips the test, because the state that it needs is
  absent. The base skips it alone for the same reason. Nothing is refused, and
  the receipt says nothing. In its whole session the base passed it.

A base that fails a test which the candidate skipped is not a third path: no
candidate result covers that failure, and the landing is undecided.

A session of two or more workers keeps a part of its order. The gates run
xdist's `load` distribution. The plugin caps a chunk at two tests, so a worker
gets neighbours in collection order, two at a time, and the next pair goes to
the worker that asks first. On the base runs of landings 211 and 212 (28,933
tests in 35 gates of 3 or 6 workers) the test directly before a test in its
file ran before it on the same worker in 62 % of the cases. Any one earlier
test of the file did so in 24 %. For the open tests of those gates the numbers
are 66 % and 28 %. So a whole session of several workers finds such a loss by
chance, and a partial replay does not find it. The eight strides below lose
the order in the same way.

Landing 211 replayed 36 gates in 512.9 s. Seventeen closed without a run.
Thirteen ran whole, 456.6 s, for 76 tests that the candidate skipped; the base
skipped each of them too. Four ran whole, 53.4 s, because the candidate had new
tests. Landing 212 had the same shape: 514.5 s for 77 open tests. In both, one
of the open tests carried a `skip` mark (the slow policy) beside a condition.
The others were skipped by a condition or in the body: a platform, a parser
version, an absent tool. So the marks had settled all they could, and running
the open tests alone is what removes the cost. Every gate that ran whole there
had 3 or 6 workers, so the rule for a fixed order costs those landings nothing.

A test that is red on main and that no verdict names can settle: its repair is
then missing from the receipt, and admission is the same. A verdict that
deferred a gate is incomplete. An item with a `skipif` condition is open
whatever its other marks, because pytest reads each `skipif` before `skip` and
a condition that raises fails the setup. The base's own plugin reads these
options, so a controller with this rule cannot judge a base that lacks them:
that collection fails and the landing is undecided. Only a fixed requirement
of a proof cell can replace a platform condition.

Use `@pytest.mark.host(name, reason)` or the same mark on a parameter.
The [collection plugin](../../src/molt/pytest_capacity_plugin.py) resolves the
fixed host facts once. A match adds no restriction. A mismatch adds an
unconditional skip with the original reason. The literal pytest mark
also keeps isolated edits selectable by the test graph. Non-Windows and POSIX are separate requirements. Retain
`skipif` for host probes, compound conditions and any stack where changing
the order of evaluation could change an error or reason. A skip on one
cell discharges no obligation on another.

The Linux ARM64 comparison for `d4d8bc0788` spent 78.86 of 124.4 base gate
seconds rerunning all 722 cases of `test_molt_dev.py`. The only open case
had both a POSIX condition and the fast plan's slow exclusion. Replaying
the same settled IDs through collection on macOS left zero open instead
of one, with identical node IDs. This is a decision check. The saving
requires the base to contain the declarations.

ARM replay 72e6b0f5 used roughly 17 minutes per build and reached only the
fifth build before the shared deadline. Base pytest cohorts with at least
eight observed candidate cases and a worker larger than a Cargo gate use
eight strides of the sorted base node IDs. Seven known build cases then
fall into groups of at most two. The strides divide the open nodes. Each
stride closes under its own guard. Every attempt recollects the base, and
every executed stride checks the digest of what it runs. All strides must
report before comparison. The 9,000 second run budget applies to each attempt.
Build one selection for both sides. The base replays the candidate's
commands. An edited test file stands whole unless the dependency graph
names single tests of it. The graph does so only when the change is the
bodies of that file's own tests and nothing else the file reads changed.
Every other statement is then equal, both revisions collect the same IDs
and no case can leave the file unseen. A test under a decorator that is not
a pytest mark keeps the file whole, because such a decorator may hand the
body to other code. Only the base runs deleted files. A case still
collected without a matching execution is NOT COMPARED and blocks
admission. Only an absent ID can enter the retirement proof. Farm run
`20261223T233655Z-384386cb` replayed 154 native-build test functions for 4
edited bodies and could not close both sides inside the deadline.
An unrelated postsubmit failure does not expand the selection. Main moving
invalidates the comparison.

`tools/landing_verdicts.py` pairs commands and execution cells. Each
claimed repair needs a failure on that base and a pass on that candidate.
If the base selection is green the candidate must also be green. Otherwise
every candidate failure must have the same identity on the base. Pytest
identity includes the full node ID on the matched command and cell.
Only identities decide. The diagnostic of a pytest call is its message:
a traceback prints values of one run (a temporary path, a worker number),
so two runs of one failure differ there. Record “red on both, diagnostic
changed” in the receipt for a remaining call whose message changed, with
equal sets as with a proper subset. It refuses nothing: a digest cannot
tell a worse failure from a better one. Gate failures require the
original observation.
A new failure, missing result, skip in place of a pass or unresolved process
cannot prove a fix. An inconclusive background run supplies no evidence
for either side.

The owner may retire an exact test ID after its mechanism has been deleted
and its observable signals preserved. The ledger must name each permitted
ID as retired-test followed by the full backtick-quoted node ID. The same
row must already exist on the base and remain unchanged. The deleting
commit must cite its finding with a Git trailer such as `Retires: HF-1166`.
Collection establishes absence. A changed file alone, a related test,
a self-granted ruling or an uncited deletion leaves the obligation open.
A Rust test of a direct `cargo test` gate leaves by the same row and the same
citing commit. A libtest identity names no file, so the row's node is the
source file, then the whole identity:
`runtime/x/src/a.rs::a::tests::name`. Source and the paired run establish
absence in place of collection. The paired candidate run reports the identity
under no status; an ignored case is reported. The gate selects its packages by
name with `-p`, and the row's file is in one of them, so the same path in
another crate answers nothing and a gate that names no package retires
nothing. The row's file holds `fn name` on the base. At the head no file in
the tree, of any kind and in any package, defines `fn name`, and no Rust file
the change touched has the name as a word. So a test that a `cfg`, a feature,
a filter, a move, an `include!` or a macro call kept from running is still a
loss. A `renamed to` row that keeps the name exempts its own file, which must
then define the name exactly once, written as plain `fn name`; that file must
be in a selected package and the new identity must pass. The search is by
name, on the safe side: any other function of the same name in the tree, or
any other use of the name in a Rust file the change touched, refuses the
retirement. It reads text and knows no Rust string, so four rewrites pass it,
each open on HF-1505: a macro call in an included file that is not Rust; in a
same-name rename, the original left as a macro call in the row's own file; a
macro that builds the test's name from parts; and a string that holds `fn /*`
before the definition, closed by a later string that holds `*/`. The owner's
row for that exact test is the only control there.
Inline tests share a file with their code:
the citing commit deletes the code and its tests together, and no other
commit of the lane changes that file. The count rule below does not apply to
Rust: its file is the text before the first `::`, which for a libtest
identity is a module. A deleted Rust test that is red on the base stays
undecided. A gate that runs Cargo through a wrapper records no test names,
so this proof does not see its tests (HF-1505).
The receipt records the ruling, test path and deleting commit for a red test.
A renamed or replaced passing case needs no row (owner, 2026-12-23). The
rule is a count. A test file answers its lost passes when, on the same cell,
the candidate gained at least as many passing tests of that file. A gain is a
pass whose test the base run did not report at all, as passed, failed or
skipped. A command that runs with `--skip-slow` reports a slow case as
skipped. A rule cohort that deselects with `-m "not slow"` does not report
it, so on that cell a test that lost its slow mark counts as a gain; the
cell of a command that skips still holds the loss open. No code reads the
commit message. When it decides, the comparison prints the lost and the
gained IDs of each answered file, and the reviewer checks that the gained
tests replace the lost ones: the count cannot tell a replacement from a
deletion beside an unrelated new test. A lost pass that a row with a reason
retires is not counted, and a new test that such a row names answers that
row only. A row that retires nothing (it changed, it is ambiguous, or it
lacks its citing commit or its reason) leaves its loss open, so a gain can
answer it. When the open losses of a file exceed its gains, rows must retire
enough of them that the gains answer the rest.

A renamed test file is half built. Git's rename detection gives the file its
base path: a pass under the new path is a gain when it is one of the lost
passes, or when the base did not report it under the base path. The base
replays a deleted path in its own command, so the gains come from every
candidate command of that cell. That command has no plan cell and no
`--skip-slow`. A command that the dependency graph selects for the new path
has both, so its cell differs and the rename is undecided. A `renamed to`
row does not help: its replacement is looked up in the paired units, and
the deleted path has none. Today a renamed file lands without rows only
when a rule's `pytest` list runs the new path and the file has no slow
case. The open slice (HF-1439) replays a renamed file through the
candidate's own command with the new path mapped to the base path, so
command, options and cell match. No commit renamed a test file on main in
the 30 days to 2026-12-23 (4,824 commits), so the slice waits for its first
client.
A previously passing pytest case that no gain answers requires the same
evidence as a red test and an explicit
reason approved by the integrator (owner, 2026-12-21). Follow its quoted ID
with `deleted with` and the backtick-quoted retired mechanism, or `renamed to`
and the backtick-quoted new ID followed by `with the same assertions`.
The replacement must pass on the original command and execution cell.
The comparison prints each accepted absence. A renamed pass never counts
as a repaired failure.

A gate that runs to its end and fails leaves an identity that both arms can
state, or a typed reason why it cannot (`Unobserved`, 2026-12-30). The
undecided message prints each such gate with its reason. A gate that a guard
stops, or that is cancelled, leaves neither. The message then says "no reason
recorded", and the landing stays undecided. Landing 215 was undecided because one file did
not collect on main or on the candidate, and neither arm recorded anything.

The identity of a collection failure is the file that did not collect, or the
class of one. pytest's own JUnit record names it; nothing reads its text.

- Both arms run with `--continue-on-collection-errors`. So one broken file
  does not hide the results of the other files of its gate. The two arms compare
  those files as before.
- The candidate may keep the failure of a file only if the base has it too. A
  candidate that adds one is refused.
- The tests of that file neither passed nor were lost, because none ran.
- The failure ends when the candidate reports a result of the file, or when the
  file is gone from the candidate's tree. The receipt records a deletion.
  A file that does not collect has no passing test on the base, so no pass
  leaves main when it is deleted. A deletion therefore needs no `Retires:` row.
  A single red test still needs its row, because it could pass elsewhere in its
  history. If the file collects but one of its tests fails, that failure is new and refuses.
- A command that names one test of a broken file (`F::test`) makes pytest stop
  before every other test. The collection finds that file first, and both the
  second collection and the run then name the file whole.

A base with such a file runs its replay even when no test is open, because
only a run states the failure. Post-submit keeps its earlier behaviour: a gate
whose tests do not collect is reported and skipped.

A closed base differential run names each program that did not match
(2026-12-23). The record holds one failure per red program and the
programs that passed, as a `cargo test` record does. A candidate lands when
it passes each red program and loses no pass. Before this a base mismatch
recorded nothing: land92 passed 31 gates and was undecided. A candidate
mismatch still records nothing and is undecided: a presubmit gate holds only
changed programs, and changed source can be red for a new reason. A base
program that passes against an expected failure is no observation. A base
program on which CPython itself exits 1, where the test compares no error
text, is a red program too (2026-12-24): land107 passed 46 gates and was
undecided, because its base held one and recorded nothing. A CPython timeout
stays no observation. Open: a base gate that holds a timeout records no
passes, so a pass lost beside it is not seen (HF-1467). Open: an
expected-failure mark counts as a pass, so marking a red program repairs it.
A closed differential with a recorded program timeout creates
a base obligation for that gate on its actual execution cell. A repeat
timeout is undecided. The same gate must pass there and report a pass
for each failed program, including any other failures in a mixed run.
A killed worker, incomplete report or unavailable cell supplies no evidence.
The distinction matters because [timeout flakiness](https://arxiv.org/abs/2402.05223)
makes equal time limits ambiguous. The [Bazel test contract](https://bazel.build/reference/test-encyclopedia)
also treats an exceeded deadline as a failed test. Molt uses its own
differential records and imports no external code.

A postsubmit gate that exceeds its own process or process-tree RSS grant
beside other gates runs alone once, with the whole class. A stop there, with
clean closure, is no failure of main: the gate is recorded as not run ("A memory
stop measures the class", HF-1602), and the other gates continue. An exit code
alone, a cancelled run or an unresolved cleanup supplies no such measurement and
stops the run. A candidate memory stop never qualifies.

The pre-push check validates the exact base, both failure lists and their
recorded relation in a `passed-on-red` receipt. Even a full repair of this selection cannot
advance last green or discharge unrelated obligations. Postsubmit runs
behind main. Identify and revert a culprit within an hour of a red result.

Once the failed landing receipt is durable and gate custody is closed,
unproved obligations stop the selected requests. Use the same terminal
result as a closed farm refusal. Record `red_main` for missing red replay
evidence and `incomplete` for other missing evidence. Do not publish,
bisect or blame a lane for that outcome. Serve the next request. An
unresolved child or receipt write failure still interrupts the runner.

On 12 December candidates 67806c1470 and 00310a262f had the same tree.
A failed replay previously left both requests pending. Enrolling their
repair ran the same pair again while the repair waited behind it.

Red receipts list every commit since the previous green as suspect. Restoration
commands walk first parents newest first, using `git revert --no-edit -m 1` for
merges, so lane commits are not reverted twice. Before the first green exists,
there is no proven restoration target and the receipt states that fact. The
integrator owns any restoration; the runner executes none of these commands.

## Landing engineering (HF-373)

Measured on 2026-10-20, one landing costs an agent a manual loop. The agent
rebases, rewrites the ledger's commit ids by hand, and starts a private
wrapper that polls the host lease every 60 s. A move of main stops the
wrapper, and the agent must repeat the loop. Each lane pays the
always-run gates alone (26 policy gates, 56 s; HF-35). The candidate's own
`tools/molt_dev.py` drives its landing: on 2026-10-20 the cleanup change
crashed with `ImportError` after a confirmed push, because the driver
imported a module from the worktree it had just removed. Five mechanisms
remove this loop.

### 1. A pinned controller

The publishing controller writes the landing request. The candidate decodes
it on the farm. The optional backend profile overrides the run mode. An
absent override uses that mode, including when trunk predates the override.
All other gate fields remain required. Admission hashes the exact request.
A rejected gate record produces an infrastructure receipt with no passes.
If the executor exits before publishing, the worker preserves the child
log and reports infrastructure failure without asserting cell completion.

The code that decides whether a change lands is never the change.

- **Prior art.** rustc builds stage 1 with the compiler that `src/stage0`
  pins. Go's `cmd/dist` builds with `GOROOT_BOOTSTRAP`. Zuul tests job
  changes from untrusted projects speculatively, but a change to a trusted
  config project takes effect only after it merges. bors and the GitHub merge
  queue run as services, not from the pull request.
- **Design.** `integrate`, `land`, the queue runner, `queue withdraw`,
  `lane start` and `lane retire` fetch first. For retirement into a local
  `lane/` successor, the controller still comes from remote main. Only the
  locked retirement check reads the local successor as evidence of ancestry.
  These commands run the driver from
  main's tip: `git archive <tip>` of `tools`, `src/molt`, `src/sitecustomize.py`,
  `config` (the data
  the driver reads, such as tool release pins), `pyproject.toml`, `uv.lock`
  and `.python-version` extracts into
  `<artifact-root>/molt-state/controllers/<repository>/<key>`, where the key is the digest of
  those tree and blob ids. `uv sync --frozen --no-dev --group controller`
  builds the controller's environment from main's lock. The `controller`
  group holds pytest and pytest-xdist: gate selection reads pytest arguments
  with pytest's own parser and installed plugin options (HF-179, HF-655). A
  source from before that group syncs without it. The driver runs there as
  `python -I`, so no module, dependency version or `PYTHON*` setting comes
  from the candidate. The candidate still supplies its declared data: gate
  selection from its `tools/proof_plan.toml`, and its tests. A change to the
  driver takes effect after it lands, as a stage0 bump does.
- **Adoption.** `--candidate-controller` runs the candidate's driver for a
  reviewed controller repair or controller-owned input-contract transition
  that main cannot prepare. The complete selected gates remain mandatory;
  this is an explicit bootstrap, never a post-failure retry policy. Follow the
  [canonical integration contract](../ops/INTEGRATION.md#the-driver-lifecycle-integrate).
  The adopted queue runner and supervisor execute from the exact clean committed
  candidate's immutable controller source and its canonically synchronized
  dependency environment. Isolated startup keeps editable caller hooks out of
  the adopted driver. Source use overlaps acknowledged
  startup and terminal publication, so retiring the lane cannot remove their
  code. An older in-lane runner leaves retirement pending, releases its queue
  lock and hands already-published requests to the surviving main controller;
  exact enrolled custody closes there without repeating gates.
  Once landed, the next default invocation uses main's newly pinned controller.
  A landing's progress stream and
  receipt record which controller ran; a lane command prints it
  (`==> pinned controller <key>`). Each command refuses a pinned claim that
  does not name the controller it runs from
  (`molt_dev_controller.integration_controller`).
- **Cost.** Two `git rev-parse` calls and one no-op `uv sync` per landing. A
  new controller tree costs one extraction (1.5 s, 33 MB) and one environment
  build from the warm uv cache (0.8 s, 35 MB). Retention keeps the four most
  recently used controllers. Shared source use protects controller startup and
  execution; retention requires an exclusive lock and a fresh age check.
  Automatic checkout maintenance reuses this same source publisher and detached
  supervisor, with its own retained terminal result.
- **Status.** Implemented 2026-10-20. A first stdlib-only design ran the
  driver as `python -I -S`; the end-to-end landing test found that worktree
  cleanup imports `msgspec`, so the controller pins main's dependencies as
  rustc's stage0 brings its own libraries.

### 2. Declarative checkout provisioning

A checkout's inputs come from its lock files, on demand, as `uv run` does.
Managed Python freshness, including the landing sandbox, follows the
[managed image contract](foundation/56_dx_buildspeed_tooling.md#managed-python-images).
Gate preparation and generated-merge regeneration both call canonical `ensure`,
including explicit `UV_PROJECT_ENVIRONMENT` selections. Neither a valid recipe
nor a stored selection can call an interpreter current after its patch changes.
The runner clears inherited environment selectors before selecting its own
sandbox, so ensure can delete an idle drifted generation in place and rebuild
it with an exact patch request. An explicit caller selection instead refuses
replacement, and live reader locks preserve the old image. The pinned
controller owns the implementation of ensure; existing immutable controllers
are refreshed from landed main, never patched in place.

- **Prior art.** `uv run` syncs the environment from `uv.lock` before each
  run. rustup installs the toolchain that `rust-toolchain.toml` names on first
  use. `npm ci` installs exactly the lock file. Nix and devcontainers declare
  a checkout's whole environment.
- **Design.** `molt.checkout_provisioning` owns one table of checkout inputs:
  the uv environment (`uv.lock`) and the Acorn parser tree
  (`tools/browser_asset_graph/package-lock.json`). Each input keeps a stamp of
  its lock digest and tool version. A consumer calls `ensure(<input>)`: a
  matching stamp costs one `stat` and one small read; a mismatch runs
  `npm ci --ignore-scripts --prefer-offline` or `uv sync --frozen`, which read
  from the shared caches. `gen_browser_asset_graph.py` stops asking a person
  to run a bootstrap script. `lane start` provisions the default prerequisites. Optional registered inputs,
  such as the Edgebox TypeScript tree, are provisioned only when explicitly
  selected. Status and lane start share the default selection. Queue gate
  preparation follows the selected proof toolchain closures instead: only an
  environment-role prerequisite requests a source development image, and
  non-Python inputs are provisioned only when selected. Preparation binds tool
  identity to the selected interpreter before execution; every launch still
  checks the image. Explicit selectors remain fail-closed even for generic
  shell gates. Retirement recognizes all registered inputs so an explicitly
  provisioned tree keeps its custody.
- **Editable-source custody.** The uv stamp also binds its resolved checkout.
  A current editable environment rechecks its exact PEP 610 metadata path; a
  foreign checkout is refused, even with identical lock bytes. Cold
  unstamped admission uses the existing isolated no-site Python probe. Explicit
  `MOLT_VENV` borrowing remains read-only; manual noneditable environments keep
  their existing contract. The existing Git-scoped provisioning lock is unchanged.
  This does not exclude simultaneous first writers from different checkouts,
  arbitrary external `uv` writers, or same-checkout sync during reads: shared use
  protects retirement, not content mutation.
- **Cost.** 2.2 s for a new worktree (uv 1.5 s, npm 0.7 s, both from warm
  caches); about 1 ms per consumer afterwards.
- **Landed (slice 3).** `src/molt/checkout_provisioning.py` holds the uv
  environment, the Acorn tree and the managed Git hooks. Admission and gate
  environment selection ensure them; `tools/bootstrap_browser_asset_graph.py`
  is deleted. Measured on a fresh clone: uv 1.0 s, npm 0.8 s, hooks 0.4 s;
  a current stamp costs under 0.3 ms. See the
  [integration contract](../ops/INTEGRATION.md).

### 3. Stable change ids

A commit keeps one identity across rebases, and the ledger cites it.

- **Prior art.** Gerrit's `commit-msg` hook adds a `Change-Id:` trailer that
  survives rebase and amend. Jujutsu gives every change a stable change id
  apart from its commit id.
- **Design.** The `commit-msg` hook adds `Change-Id: I<40 hex>` when it is
  absent. A ledger row cites a commit of the same lane as `change:I<8+ hex>`.
  After the rebase and the patch-id check, `integrate` maps each token to the
  rebased commit that carries that trailer. It rewrites the token to the
  9-character commit id and amends the lane's ledger commit, so gates and the
  push see the final text. A token that no candidate commit carries fails
  before any gate. A row cites a landed commit by its commit id, as now.
- **Cost.** One `git log` over the candidate range, and only when a touched
  document under `docs/` holds a citation.
- **Status.** Implemented 2026-10-20 (`.githooks/commit-msg`,
  `tools/molt_dev_change_ids.py`). Code and tests may hold citation-shaped
  data, so only Markdown under `docs/` resolves.

### 4. Orchestrator-owned lanes

The driver creates, provisions and retires each lane.

- **Prior art.** Zuul's Nodepool and GitHub's ephemeral runners create a
  fresh node for each job and delete it after. Bazel runs each action in a
  sandbox it owns.
- **Design.** `molt_dev.py lane start <slug>` creates the `lane/<slug>`
  branch from the policy-selected base in a slot worktree, writes the coordination record, and
  provisions it. The checkout selected by `--repo` is preferred only when its
  Git registration is a clean, detached, unlocked, non-prunable slot under the
  selected root; otherwise selection keeps path order. Protected registrations
  reserve their numbers. This preserves a selected checkout's artifact namespace
  without weakening provisioning or build identity checks, and starting a lane
  still consumes an active WIP position.
  An active coordination record reserves its path through retirement. Reuse
  of a detached checkout requires evidence that no process works inside it.
  Start reports independent admission failures together.
  `lane retire <slug>` requires landing or supersession evidence (§4a).
  It removes the clean worktree and its checkout state (HF-313), deletes
  the branches and closes the record. A dirty checkout or a caller inside
  it blocks retirement. A recorded path that Git now registers for another
  lane, or as a clean detached slot, has left the lane: retirement closes the
  record and leaves that checkout alone (HF-630). `lane list` shows each
  lane's state. The queue automatically retires each managed lane it lands,
  including requests already represented on main. Enrollment transfers a clean,
  exact tip/path under its existing coordination record; the owner stops editing.
  Primary and ordinary source checkouts are retained. Locked, advanced, dirty,
  mismatched or unharvested lanes are held, not force-removed. Ignored content is
  disposable only within current provisioning-owned trees, verified through the
  existing lock-stamp/sentinel authority (`land` first makes the trees a lane
  owns current, as `uv run` syncs before it runs; a stale input is held, whatever
  its writer tagged), or, outside the declared trees, when it holds no signal:
  bytecode in a PEP 3147 `__pycache__` (the import system reads it only beside
  its source, so it is cache even after its source is gone; this releases the
  one trace of a module that was never committed and then deleted; a `.pyc`
  outside `__pycache__` imports without its source and is held), a directory
  tagged by the
  [Cache Directory Tagging Specification](https://bford.info/cachedir/) (Cargo,
  Ruff, pytest, mypy), a setuptools `*.egg-info` that holds only the files
  `egg_info` writes, an empty checkout-state lock (`molt.checkout_state`, which
  leaves only with its checkout), and a plain directory that holds only these.
  `lane start` leaves bytecode and the editable build's egg-info behind; tool
  runs add tagged caches. Git names an untracked directory beside each ignored
  path inside it, and those paths are judged, not the directory's name.
  Unknown ignored signal requires harvest.
  Persistent publication locks are classified by their canonical owner and leave
  only with the whole checkout, never by a lock-deletion cleanup step. Multiple
  Git registrations of one lane branch are shared custody and block retirement.
  Checkout-state/process custody still protects owned work, without claiming a
  global lease over arbitrary writers. Exact-tip/path retirement intent is
  durable in the existing coordination record before deletion; a failed terminal
  record write can resume only after all owned resources are confirmed absent.
  Bulk idle retention and cache policy belong to the
  [DX tooling design](foundation/56_dx_buildspeed_tooling.md); the
  per-worker WIP cap belongs to §4a; this boundary
  closes the already-published managed lane and adds no TTL or retention registry.

  Publication and retirement are separate outcomes. A request reports `landed`
  only after its managed retirement completes; `landed_retirement_failed`
  retains the published SHA and instructs the integration owner to finish the
  existing retirement command, without retesting publication. A `land --fast`
  landing that stops writes one `stopped` result with its stage and reason
  class; batch health skips it. Failed receipts
  remain evidence even after the lane record records a later completion. V2
  requests remove the old opt-in; deployment drains old requests before the
  controller update, and any late v1 record is preserved and refused explicitly.

  This adapts the owner-driven completion principle in Google's
  [Deprecation chapter](https://abseil.io/resources/swe-book/html/ch15.html):
  migration includes consumer closure and removal, not only an announcement.
  For old WIP, two source/history passes (an independent pass when available)
  establish whether an idea is useful now, already satisfied, or superseded for
  a verified reason. Harvest useful work into current owners and land it first;
  preserve unresolved evidence with an indexed path and an explicit owner or
  question. Archiving alone does not close reconciliation.
- **Cost.** The same Git and provisioning work an agent does by hand now,
  without the forgotten steps.
- **Landed (slice 3).** `tools/molt_dev_lanes.py` implements `lane start`,
  `lane retire` and `lane list`. A lane is landed when every commit is on
  main by ancestry, or (for ordinary commits only) Change-Id or patch-id.
  Historical ordinary replay/amend landings remain represented. Merge commits
  require ancestry because manual resolution changes have no equivalent parent
  patch; matching a merge trailer cannot authorize retirement.

### 4a. Change custody: branches, workspaces and archives (HF-1129)

Status: owner decisions recorded 2026-12-12 (below). Built 2026-12-13, the
writer-enforced form of slices 1 and 2: `lane start` requires an owner
(`--owner` or `MOLT_AGENT_ID`) and writes it into the record; it refuses a
second lane for an owner unless `--separate` (small fixes land together in
one batch), and a third ordinary lane for any worker. Landing repairs and
inherited lanes consume no ordinary slots. After a handoff, `lane dispatch
<slug> --adopt OWNER` binds the exact unlanded commit in its unique clean
checkout. The same slug and slot locks protect adoption and creation.
Adoption requires a missing record or a moved branch containing the
previously recorded commit. An existing live claim in the same checkout
cannot be replaced. The dispatch still checks ledger ownership.
For each start the controller reads one coordination snapshot after
reconciliation. Owner limits, ledger dispatch and physical slot selection
use that snapshot. Losing a branch does not release its active claim.
A second claim on the same ledger row names the other owner. The DAG
decides whether disjoint work can proceed. Each landing's sweep still
retires merged `lane/` branches carrying their own commits.

With the managed hooks installed, Git checks new local branches at
`reference-transaction prepared` while holding the ref locks. Before
calling Git, the controller exclusively publishes a durable intent in
`$GIT_COMMON_DIR/molt/lane-start/<slug>.creating` under both locks.
Only the Git child receives its token. The token, base and full ref
must match. An initial commit to the unborn HEAD of an empty repository
needs no lane. A forced update to an existing branch, ref deletion, tags,
fetches and detached HEADs do not consume claims. The adjacent
`creation.log` records admission decisions. A prepared ref can still
abort, so count completed starts from coordination records.

An intent lasts until publication of the owner record or verified removal
of the failed start's ref. `lane list --json` reports outstanding paths
in `pending_creations`. A later admission under the slot lock removes a
duplicate intent whose creation ID, branch, base, slot and owner match
the published record, even if that record has since closed. An
interrupted start without that evidence reserves its worker capacity,
dispatch and slot. Inspect the named claim, ref, checkout and running
processes before recovery. A malformed intent stops admission. The
controller never discards an unmatched claim by age. The filename
`slots.lock` belongs to the pool lock, so `slots` is reserved.

This is a guard for cooperating local Git installations. Detached
worktrees and alternative hooks paths need separate inventory. The
`probe/` lifecycle and the creation-rate comparison are outstanding.
Ledger row: HF-1129 (family R, owner integrator).
Research notes with sources:
`logs/agents/flagship-20261206/handoff-20261208/git-custody-research-20261212.md`
in the primary checkout.

#### Problem, measured on 2026-12-12

- At 06:00 the repository had 343 local branches, 325 not on main. By
  08:00, 168 had moved to `refs/archive/20261212`, and 180 remained.
- 118 registered worktrees at the start of the day and 80 at 08:00.
- 20 different first words in branch names. Names carry agents, runs,
  slots and dates (`app1-run5-…`, `slot-02`, `…-20261211`).
- 74 branches sat inside other unmerged branches. A heuristic labelled 28
  of them superseded when they were stacks waiting to land.
- 14 hidden ref namespaces hold about 2,770 refs with no record, term or
  owner. `refs/preserved/dangling-20261208` alone holds 1,816. No tool in
  `tools/` or `src/` writes these namespaces.
- 5 agent worktrees kept app locks after their process ended. A Git
  worktree lock has no owner process and no expiry.
- The queue retested stale pending requests for 100 minutes.
- 808 lane coordination records exist. A glob over them takes 0.24 s, so
  a cap check cannot read them all.

Sprawl has one cause: Git lets anyone create a ref or a worktree, and no
step binds that ref to an owner, a purpose and an exit.

#### Prior art

Each line names the invariant this design keeps. Sources and licenses are
in the research notes.

- Jujutsu: a change id survives rewrites; abandoned work is hidden, not
  lost; every mutation enters an operation log.
- Sapling: work needs no name to stay visible; removal is reversible.
- Gerrit: review units are commits with a stable `Change-Id`, stored in a
  server-owned namespace (`refs/changes/…`), never user branches.
- Google trunk-based development (Potvin and Levenberg, CACM 2016;
  *Software Engineering at Google*, ch. 16): a branch is a short-lived
  exception, and a workspace is cheap and disposable.
- git-town: a stack records each parent explicitly
  (`git-town-branch.<name>.parent`).
- GitHub merge queue, Zuul, Rust bors and Uber SubmitQueue: a failed or
  stale candidate leaves the queue and needs a new request (Rust: the
  culprit loses its approval).
- Gerrit ships age-based auto-abandon off (`changeCleanup.abandonAfter`
  defaults to 0), and an abandoned change can be restored.
- Branch studies: in Windows, removing high-cost branches would save 8.9
  days of delay per change for 0.04 added conflicts (Bird and
  Zimmermann, FSE 2012). DORA associates higher delivery performance
  with three or fewer active branches and daily merges to trunk.
- Git worktree locks are pins, not leases. Deleting a branch deletes its
  reflog, so the reflog is not an archive.
- Papers on concurrent coding agents use one worktree per agent
  (arXiv:2603.21489). Agent pull requests conflict in 27.67% of simulated
  merges (arXiv:2604.03551), against 10 to 20% for human merges (Ghiotto
  et al., TSE 2020). Parallel agents that share helpers interfere in 97%
  of constructed runs, and a message describing the finished concurrent
  change recovers 82% (arXiv:2609.25396). None studies lifecycle or
  cleanup.

#### What already exists and stays

- Per-commit `Change-Id` trailers (§3). Retirement matches by ancestry,
  Change-Id or patch-id. This design adds no second identity.
- `lane start / retire / list` (§4) with `lane/<slug>` branches and slot
  worktrees kept warm by path (HF-491).
- The coordination record `logs/agents/lane-<slug>/coordination.json`.
- `tools/molt_dev_retire.py` as the only path that removes a worktree.
- The landing request state machine (`docs/design/state_machines.md`) as
  the only authority for queued and landed requests.

#### Primitives

One owner and one lifetime each.

| Primitive | Git object | Owner | Lifetime ends when |
|---|---|---|---|
| Change | one branch in `refs/heads` | the coordination record | it lands, or is abandoned or superseded with evidence |
| Workspace | a slot worktree | the process that holds its lease | that process exits; the slot directory stays warm |
| Record | a ledger or design row | the row's owner | never; it is the durable result |

A result that will never land is a Record, not a ref. Twenty-one
branches kept only as witnesses become rows that cite a bundled commit
until the row holds the fact itself.

#### Archive is debt, not a primitive

DECIDED 2026-12-12 (owner): in an ideal repository no archived, preserved
or hidden ref exists. We land early, so the only unlanded work is work in
progress. Unlanded work decays: main moves under it, and its signal
becomes hard to tell from noise.

- **Target.** Primary owns only branches, remote tracking refs, tags and
  the queue's `refs/molt/last-green`. Count other refs as debt, including
  stashes. A receiving Linux VM also holds [transport tips](linux_vm_apparatus.md)
  at `refs/molt/linux-vm/<name>`. Each transfer label owns one fast-forward
  tip for the transfer's lifetime. A refused checkout must remain recoverable.
  Retire a label against the verified tip when its transfer ends. This
  keeps unpublished commits visible to the attribution check and creates
  no guest development branch. Review any old `host/` branch independently.
- **No archive namespace.** `tools/check_ref_namespaces.py` rejects
  unowned namespaces in tracked tools. Never use a transfer tip for archival
  storage. A bundle cannot authorize deletion. `lane retire` requires
  evidence of integration or an admitted successor (HF-769).
- **Exit.** LAND, DISTILL (restate the idea on today's main), RECORD (write
  the fact into its design or ledger row) or DROP (nothing unique). The ref
  goes when its exit lands. Measured staleness ranks the order:
  `logs/agents/flagship-20261206/handoff-20261208/HARVEST-PLAN-20261212.md`.

#### Identity and names

- **Identity.** A Change is its coordination record. A commit is its
  `Change-Id`. The branch name is a handle and carries no facts.
- **Name.** `<kind>/<slug>`. Kind is closed: `lane` (lands) or `probe`
  (will not land; ends as a Record). DECIDED 2026-12-12 (owner): the
  prefix stays `lane/`, plus `probe/`. A slug is 1 to 64 lower-case
  letters, digits, `.`, `_` or `-`; it is short and stable. This section
  owns branch naming; other documents link here.
- **Not in a name:** dates, slots, agents, run numbers, ledger ids. The
  record holds the ledger rows, because rows split and merge and one
  Change can serve two rows.

#### Hierarchy

- One branch per landing unit. A stack that lands as one unit is one
  branch; its inner commits need no names.
- A stack that must land in parts is several Changes. Each record names
  its `parent` Change explicitly. Ancestry never decides parentage.
- Landing a Change retires it in the same queue transaction that
  publishes it. Children rebase onto main and keep their own records.

#### The Change state machine

One closed enum. Several tools read it, so it is generated from one table
(`docs/design/foundation/typed_identity_state_machines.md`, rule for
implicit state machines). The transition table lives with the existing
catalog in `docs/design/state_machines.md`. The protocol model is a
Quint model, `formal/quint/molt_change_custody.qnt`, checked by
`tools/check_formal_methods.py`.

| State | Meaning | Exits |
|---|---|---|
| `open` | the owner may write | `enrolled`, `abandoned`, `superseded` |
| `enrolled` | a landing request holds the exact tip; the owner stops writing | `landed`, `open` (request failed or went stale) |
| `landed` | the tip is on main by ancestry, Change-Id or patch-id | terminal |
| `abandoned` | the owner closed it; the record cites the Record row | terminal |
| `superseded` | another Change or main commit carries the intent; the record names it and why | terminal |

- `ready` and `queued` are not Change states. The landing request owns
  them. Copying them would make a second authority.
- A failed or stale request returns the Change to `open`, as GitHub and
  Zuul drop failed candidates. The queue never retests it unasked.
- Every terminal exit names its evidence: a main commit, a Record row, or
  the replacing Change.
- A terminal Change holds no branch, no workspace lease and no hidden ref.
- Quint invariants: every terminal state has evidence; no terminal Change
  holds a lease; each workspace has at most one writer; no Change enters
  `enrolled` while its owner holds a write lease.

#### Workspace lease

- A lease is an exclusive file lock in the worktree's Git admin directory,
  held by the owning process. The operating system releases it when the
  process dies. No timeout guess.
- A slot directory outlives leases. Release means: detach at main, keep
  the Cargo and checkout state (HF-491).
- `git worktree lock` stays only for owner-pinned trees on removable
  storage. An agent never uses it as a lease.

#### Limits and creation gate

- **Gate.** The `reference-transaction` hook (Git 2.28 and later) refuses
  a new local branch unless the managed creation intent names it,
  apart from the initial branch of an empty repository. Git runs the hook for every ref update, once per state, so
  each commit and fetch starts it several times. The hook acts only in
  the `prepared` state, after Git locks refs. It exits at once for
  every other state, for names outside `refs/heads/`, and for lines with
  a nonzero old id. An all-zero old id means a new ref or a forced
  update (githooks(5)), so the hook reads that one ref to confirm it is
  absent before it checks the record.
- **Cap.** DECIDED 2026-12-12 (owner, confirming the 2026-12-08 rule):
  a worker holds at most two `open` or `enrolled` Changes; the integrator
  is exempt. On 2026-12-15 the integrator exempted `landing_repair`
  admission from both this limit and the live worktree limit after they
  blocked a red-main repair. Dispatch requires a reason and open rows.
  Repairs still require a safe physical slot. The live worktree limit
  (`LIVE_WORKTREE_LIMIT`, 12, design 56 §2.9 item 5) is a separate,
  host-wide bound. Admission and reconciliation count the same registrations.
  They exclude absent checkouts, the queue’s instruction, landing and postsubmit
  sandboxes, and clean detached slots in any managed pool. Dirty slots count.
  Adoption checks the same live limit before claiming an existing checkout.
  A recent commit settles activity without reading the index. For older tips
  the newest dirty file can extend activity. Inactive lanes and dirty checkouts
  are IDLE and require an owner to recover them. Only clean, superseded work
  outside managed lanes is eligible for drift pruning. When a registered
  successor branch reuses a lane's slot, retirement closes the old refs and
  record without removing the successor's checkout.
- **No scan.** An open-record index holds one entry per open Change,
  keyed by owner. `lane start` adds the entry; every terminal transition
  removes it. The hook reads one owner directory: a few entries, not 808
  records.
- **Staleness.** `lane list` and the next `lane start` by the same owner
  report any of that owner's Changes without a new commit for 7 days, as
  a question for the owner. No daemon and no automatic deletion.
- **Overlap notice.** Coordination records already carry `owned_paths`.
  `lane start` names every open Change whose owned paths overlap the new
  one. When a Change lands, its owner's record names the overlapping
  open Changes, and their next `lane list` shows the landed commit. The
  notice is advice, never a gate: cheap Git features predict conflicts
  poorly (F1 0.57 to 0.68, arXiv:1907.06274).
- **Duplicate notice (built 2026-12-13).** `land` and `land --fast` name
  every other unlanded local branch that carries one of the landing's
  Change-Ids (the same change, cherry-picked) or one of its subjects under
  another id (the same work done twice). One `git log --branches --not
  <upstream> <head> --source` walk answers it: 0.06 s for 71 branches and
  1,011 unlanded commits. On 2026-12-13 it named 16 of 70 unlanded
  branches. A lane is still empty at `lane start`, so the creation-time
  check there is the dispatch family claim and the owner's open lane.

#### Migration in landable slices

Slice 1 is the smallest change that stops new sprawl. Its measure is
branches and worktrees created per day, before and after. Baseline,
read on 2026-12-12 at 08:30 CST: first reflog entries of surviving
branches show 28 creations on 2026-12-11 and 31 by 08:30 on 2026-12-12;
worktree admin directories show 22 and 18 births on the same days.
Deleted branches lose their reflogs, so these counts are lower bounds.
Slice 1 adds a creation log (one line per admitted or refused creation)
so the after count is exact.

Each slice names its line budget (non-test lines changed) and the one
consumer that proves it.

| Slice | Change | Budget | Proving consumer | Deletes |
|---|---|---|---|---|
| 0 | This design and HF-1129 | prose | the ledger row | nothing |
| 1 | Creation gate: the `reference-transaction` hook (shell fast exit) refuses a new `refs/heads/*` without a coordination record naming it; `lane start` writes `kind`, `owner` and `state: open` and accepts `--kind probe`; the hook appends to the creation log | 150 | the next real `lane start` admits; a hand `git switch -c` in a slot is refused; creations per day fall | hand branch creation |
| 2 | Cap and open-record index (one file per open Change, keyed by owner); `lane start` and the hook refuse a third open or enrolled Change for a worker | 120 | `lane start` by a worker holding two open Changes | none |
| 3 | Queue: a failed or stale request returns its Change to `open` (with harvest-queue-stop) | 80 | the queue runner on a stale pending request | stale pending retests |
| 4 | Adopt the current branches into records from `branch-verdicts-20261212.tsv` (pass 2); `cleanup` retires strict verdicts; the 21 witness branches become Record rows citing bundled commits | 150 | one `cleanup` run; local branch count | branches with strict verdicts |
| 5b | Harvest the older hidden namespaces by the exits above (LAND, DISTILL, RECORD, DROP), then delete them | 80 | `cleanup` dry run listing them | `refs/preserved`, `refs/molt/orphan`, `refs/w3-custody`, `refs/integrator-recovery`, `refs/harvest`, `refs/codex/*` and other ad-hoc namespaces; needs a separate owner approval |
| 6 | Staleness question and overlap notice in `lane list` and `lane start` | 100 | `lane list` | none |
| 7 | Fold the remaining `drift_harvest.py` verdicts and bundles into `cleanup`; move the live worktree limit check into `lane start`; check consumers of `claim_lane.py` and `docs/agent/CLAIMS.md` | negative | `lane start` refusing at the worktree limit | `tools/drift_harvest.py`, then `tools/claim_lane.py` if it has no consumer |
| 8 | Quint model `molt_change_custody.qnt` and the generated state table | 150 | `tools/check_formal_methods.py` | the free-string lane status |

Slice 1 does not see `git worktree add --detach`, which creates no
branch; whether Git reports that worktree's new `HEAD` to the hook is
unverified, and slice 1 checks it before it claims worktree creation.
Slice 5b deletes refs and waits for its own owner approval.

#### Measured costs

- Listing branches: 0.02 s for 180 refs. Listing worktrees: 0.05 s for 80.
- Globbing all coordination records: 0.24 s for 808. The gate must not
  do this; the index reads one owner directory.
- The hook starts on every ref transaction, several times per commit.
  One Python start costs tens of milliseconds, too much for every
  commit. The fast exit must be a shell check of the state argument and
  the stdin lines; only a real branch creation reads the index. Slice 1
  measures the per-commit cost and keeps it under 5 ms.
- The pack holds 608 MB in 388,644 objects. Hidden refs keep objects
  alive; a bundle lets `git gc` drop them from the pack.

#### Alternatives rejected

- **Changes outside `refs/heads`** (Gerrit style). A worktree checks out
  a branch, and `git cherry`, retirement and lanes read heads. Hiding
  live work also hides sprawl: today's 2,770 hidden refs prove it.
- **A branch-level change id.** The per-commit `Change-Id` already
  survives rebase. A second id would be a second identity authority.
- **Ledger ids in names.** Rows split and merge; names would then lie.
- **One branch per stack element** (Graphite, git-town). It produced the
  74 contained branches and the 28 false verdicts. Explicit parents on
  separate Changes cover partial landing.
- **Reflog as archive.** Branch deletion deletes the reflog, and entries
  expire.
- **An archive ref term** (30 days under `refs/archive/<term-end>/`,
  approved 2026-12-12 and withdrawn the same day). A term is a resting
  place, and the hidden refs it would keep are the sprawl this section
  removes. Bundles only.
- **Git notes or `branch.<name>.description` for the record.** Notes
  travel with commits, not with a Change; config is per clone and lost
  on rename or deletion. Both would be a second registry beside the
  coordination record.
- **Age-based pruning** (`drift_harvest` FRESH 24 h). Age is not
  liveness. The lease decides liveness.
- **A new tool.** `lane`, `land`, `cleanup` and the coordination record
  already own these facts.
- **Anonymous heads with optional names** (Jujutsu, Sapling). Those tools
  replace names with a smartlog and an operation log. Plain Git has
  neither: an unnamed tip survives only in a reflog that expires and dies
  with branch deletion. This would mean adopting Jujutsu or Sapling.
- **Auto-abandon by age** (Gerrit `changeCleanup`). Gerrit ships it off.
  Age is not liveness.
- **reftable now.** It wins at hundreds of thousands of refs (Android,
  866k refs: cold lookup 409,660 µs to 33.9 µs). This repository has
  about 3,000. Revisit past 100,000.

#### Owner decisions (2026-12-12)

The owner approved all three recommendations ("Your recommendations are
approved."):

1. Branch prefix stays `lane/`, plus `probe/` (Identity and names).
2. Archive: superseded the same day by "Archive is debt" (above). No
   archive namespace and no term; the target count is zero. Deleting the
   older hidden refs (slice 5b) needs a separate approval.
3. Apply the WIP cap and exemptions in Limits and creation gate.

### 5. A queue with speculative batches and bisection

One runner owns main. Agents enqueue and continue.

- **Prior art.** Zuul's dependent pipelines test each queued change on top of
  the changes ahead of it, in parallel. The GitHub merge queue tests merge
  groups up to a size limit with a build concurrency. bors-ng tests a batch
  and bisects a failed batch. Uber's SubmitQueue ("Keeping Master Green at
  Scale", EuroSys 2019) ranks speculative builds by their chance to land.
- **Design.** `molt_dev.py land` checks the lane, runs its precheck, and
  writes one request under `<git-common-dir>/molt/landing-queue/`, then
  returns. It first applies the lane plan's `repair` steps and commits what
  they change. Queue admission checks the static gates. The consumer gate
  gives early feedback on changed tests, direct readers and reached Cargo
  cells. The batch owns the remaining tests and checks on the merged tree.
  A failure first visible there costs a failed batch and bisection for a
  multi-lane batch. A failing singleton needs a repair and a fresh request.

  On 8ee20c6f the consumer executed 22 gates, precheck reused 22, the try
  run executed one (1.3 gate-seconds), and the batch executed two. Removing
  that speculative execution would take 25 executions to 24. On 8389857fe6
  the consumer executed 38 plus 17 for relocking, precheck executed 27,
  and the batch executed 82. The try run selected 33 gates and was stopped
  after 600 seconds. Its completed count is unknown. Neither run blocked
  submission or exposed a failure. The second had at least 164 executions
  outside the try run. These are historical counts, not timing forecasts.

  The repair commit runs the installed hooks, takes only the lane's own diff
  and declared generator outputs, and is refused for a branch that a pending
  request pins. `--no-precheck` skips repairs and precheck.
  `--precheck-only` adds the try run for a worker handoff. Its budget
  starts after static checks. A capacity refusal or cancellation stops
  the handoff. It queues nothing and starts no runner.
  `--static-only` repairs and runs only the static gates, the cheap
  deterministic tier (rustc's `x.py test tidy`, Chromium's upload
  presubmit). `--fast` is the integrator's push (section 9). `land`
  starts the runner if none holds the runner lock. `land` and the runner run from the pinned
  controller: a lane branched before a driver fix once queued itself with
  its own old driver, which started a runner that could not import `tools`.
  It builds a candidate in a repository-keyed external sandbox worktree,
  selected by `molt.custody_layout.landing_sandbox_path`. The Git common
  directory still owns queue metadata and locks. Keeping candidate source
  outside every other checkout prevents ancestor Cargo configuration from
  changing the selected build inputs. Registration must prove the sandbox
  belongs to the same repository before reuse; source aliases into another
  checkout are refused. When the first enrolled
  tip already contains captured main, it checks out that tip directly and adds
  a dedicated candidate commit. Otherwise it starts at main. Remaining tips
  merge with `--no-ff` in queue order, preserving source DAGs
  and resolution-only changes through the final citation amendment. A conflicting
  merge is aborted and the preceding candidate verified before proceeding;
  a failed restoration stops the runner. The conflicting lane leaves with a report. The runner resolves change ids, takes the repository integration
  lock, runs the union of the batch's selected gates once, pushes and
  confirms. A failed batch splits into halves: a passing first half lands,
  and the rest retest on the new tip. A single failing lane leaves the queue
  with its log. The local queue observes main during gates and cancels the
  candidate through its process guards when main advances. Once the guards
  prove closure and complete any required Cargo recovery, the runner records
  completed gates in an interrupted receipt and rebuilds automatically. If
  Cargo recovery has an incomplete process-birth inventory, the runner stops
  with the upstream interruption and guard refusal recorded. It keeps the
  requests queued and withholds the interrupted receipt. Moving an observed
  incremental profile can preserve evidence while other profiles' custody
  remains unresolved. The pre-push hook requires a passing receipt. Rebuilds rerun
  static gates, incomplete gates and gates the move can affect, using the same
  compatibility rule as `land --fast`. The push and fetched ancestry check
  cover moves after the last observation. Speculation is a candidate chain (main + L1, main + L1 + L2, ...)
  that runs as far as the admitted capacity allows: one chain on this Mac,
  wider on the farm.
  Direct materialization uses Git's
  [`merge-base --is-ancestor`](https://git-scm.com/docs/git-merge-base) predicate
  and ordinary [`commit --allow-empty`](https://git-scm.com/docs/git-commit),
  including its hooks. The candidate's tree and parent must remain exactly the
  enrolled tree and tip; a hook that changes either stops admission. This keeps
  citation amendment off the source commit without the old main-then-lane
  checkout, which rewrote byte-identical Rust inputs on every failed retry.
  Unchanged inputs and ignored build products stay in place; their timestamps
  never establish compiler-artifact admission. No gate result is reused.
- **Cost.** N small lanes pay the fixed gate cost once, not N times. A bad
  lane costs O(log N) extra runs. The runner is one process per batch; it
  waits for the integration lock with the lock authority's 2 s retry and
  checks main after the queue drains, and exits after that health run. `land`
  starts the next runner; a pending request interrupts the health run.
- **Status.** Batches, bisection, conflict exclusion and the main-moved
  rebuild are implemented and tested on real repositories (2026-10-20). The
  candidate chain runs one batch at a time on this Mac; parallel speculation
  needs the farm's cells (Migration item 3).

### 6. Ledger rows merge by ID

- **Problem.** Most lanes end with a ledger commit, and two lanes that each
  add a row at the top of one section conflict as lines. On 2026-10-21 the
  queue left two of three lanes out of a batch for exactly that, and each
  needed a manual rebase.
- **Prior art.** Git's merge drivers (`gitattributes(5)`): Debian's
  `dpkg-mergechangelogs` merges changelog entries by version, and lock-file
  drivers merge packages by name rather than by line.
- **Design.** `.gitattributes` names `merge=molt-ledger` for
  `docs/agent/V1_HANDOFF_FINDINGS.md`. `tools/install_git_hooks.py` registers
  the driver in the common Git config, so checkout provisioning installs it
  for every worktree and the queue's sandbox. `tools/ledger_merge.py` keys
  each findings row by its first cell: a row one side changed or moved takes
  that side's version, a row one side added goes after its predecessor there,
  a row one side deleted stays deleted, and a row both sides changed is a
  conflict. A family row of the dependency order is keyed by its letter:
  since every lane that opens or closes a row edits one, its name and cause
  merge cell by cell and its key list merges as a set; on 2026-10-29 one such
  edit on each side rejected the graph-selection lane. Generated projections
  (`tests/findings/finding_ids.py`, `docs/agent/PROOF_PLAN.generated.md`) are
  not merged here: the driver stays stdlib-only, and the generated-merge
  resolver below regenerates them after source paths merge. Prose
  that both sides changed falls back to `git merge-file`, as does a checkout
  without the driver.
- **Cost.** One parse of the three 1.1 MB versions per merged ledger: 70 to
  80 ms through `uv run --no-project --offline`, measured 2026-10-21.

### 7. Generated projections merge after sources (HF-654)

`tools/generator_manifest.toml` owns generated paths and reproducibility.
`tools/generated_merge.py` generates `.gitattributes` from its fixed `outputs`:
rows with `ci_checkable = true` (the default) and `idempotent = true` use
Git's built-in `merge=binary`. Both-sided changes keep our bytes and an
unmerged index entry; no custom driver or hook can silently turn them into
a textual merge. The other rows retain textual merging.

The landing runner calls `resolve_generated_merge` only when Git fails.
Workers use the same resolver through their selected image:

```sh
python -B tools/generated_merge.py merge origin/main
```

When every unmerged path has an eligible manifest owner, the resolver runs
the affected producers in dependency order over the merged source tree,
including declared downstream consumers. It uses the checkout's selected
development image; the generator runner refuses a different interpreter or
project Python pin. Each producer renders once. Publication uses the same
byte comparison as `--check` against that retained render, then the resolver
stages the complete produced families and commits with Git's merge message.
The ordinary generated check gate still qualifies the resulting candidate.

For the performance methodology lock, the resolver first merges the authored
TOML scope with Git. The hash is recomputed after the affected generators run,
so it locks the exact merged sources and their regenerated projections. If both
parents independently changed compatibility and recorded different hashes, the
merged methodology receives a new version. A parent that restores an older
version also changes compatibility. Choose one above the base and both
parents so a rollback cannot reuse a historical comparison class. On
1f52b8dad1 the base was v231 and the two parents recorded v230 and v231.
The former refusal left a second 17-gate run (37 seconds) to record v232.
An unresolved authored conflict still leaves the merge pending.

The generated-object ABI fingerprint is not a committed line (HF-712).
`molt-codegen-abi` computes it from the layout facts and names both link
witnesses. `runtime/molt-runtime/build.rs` passes the name to the runtime's
export, because `export_name` takes a literal. Two lanes that change different
layout facts therefore merge with no fingerprint conflict, and no merge can
carry a stale value. A derived value that a build can compute belongs in the
build, not in a tracked file.

Any source conflict leaves the merge and its index unchanged. An excluded
generator conflict names its producer and manifest reason. Generator errors
leave the merge pending with the original error; workers may fix sources and
rerun the resolver, or abort the merge. Unstaged edits outside the conflict
set are refused before regeneration, so they cannot enter a projection.

A clean Git merge invokes no resolver, generator or added Git process.
A generated conflict pays one generator-runner process for all selected
producers, plus bounded Git inspection, staging and commit. The worker command
itself is the explicit coordinator; no background process or installed hook is
involved. Git's [binary merge contract](https://git-scm.com/docs/gitattributes#_performing_a_three_way_merge)
defines the deferral boundary. Tests in `tests/tools/test_ledger_merge.py`
exercise real temporary repositories and the committed generated bytes.

### 8. Ledger lanes first, one ledger writer in flight (HF-711)

- **Problem.** Ledger-only lanes are cheap but waited behind code lanes in one
  FIFO queue. On 2026-11-02 `ledger-cut-20261102` landed in 13 min and
  `dag-current-20261102` in 16 min of gate time, while `ledger-20261102` sat
  behind code lanes whose attempts take 47 to 268 min. Concurrent ledger
  writers also caused 4 ledger conflicts that day.
- **Prior art.** bors-ng takes a priority with each approval (`r+ p=N`) and
  tests higher priorities first; Zuul gives each pipeline a `precedence` for
  its resource requests. Both keep one queue and change its order.
- **Design.** The class of a lane head is computed from Git, never stored:
  `head_class` (`tools/molt_dev_queue.py`) diffs the head against its merge
  base with main (`git_identity.merge_base`, `changed_paths`), and
  `landing_class` (`tools/molt_dev_policy.py`) returns `LEDGER` when every
  changed path is in `LEDGER_PATHS` and there is at least one, else `CODE`.
  `head_closes_rows` is true when a row open at the merge base is not open at
  the head (`finding_status.project`); a missing ledger at either revision
  raises `DriverError`. Before each batch the runner classifies the ready
  requests (`classify_ready`). Queue order: `LEDGER` requests that close no
  row first, then every other request (`CODE` and closing `LEDGER`), each in
  enqueue order. Producers hold `enqueue.lock` through atomic publication.
  The ID stamp advances past the last pending stamp even if UTC repeats or
  moves backwards. A retry cannot reuse an ID with a retained result.
  `enqueued_at` records the observed UTC time for age reporting.
  A closing request keeps its place, so it cannot overtake a
  code request that still cites the row, and no citation scan is needed. A
  fresh batch takes every ready request in order. The queue holds the
  repository lease from base selection through publication. A fast landing
  holds it for publication (see "Parallel tries").
  Postsubmit investigates without it, then takes it and rechecks the red
  head before publishing a confirmed revert.
  Only failure splits a batch. Before fresh selection or replay, Git
  `merge-base --independent` identifies tips containing all ready changes.
  An ancestor stays pending until publication proves containment. If the
  descendant fails or conflicts, the ancestor becomes eligible again.
- **One writer.** Only the integrator writes ledger-only lanes; a code lane
  that fixes a finding still closes its own row in the same change. `land`
  refuses, immediately before it queues (also with `--no-precheck`), a
  `LEDGER` head without the ledger (`ledger-missing`), then a `LEDGER` head
  while a `LEDGER` request is pending (`ledger-pending`). The check and the
  enqueue take no lock: two concurrent `land` runs could both pass, which the
  one-integrator rule accepts. The ledger merge driver stays for code lanes
  that close rows.
- **Failure handling.** Only a `DriverError` from classification is caught:
  that request records `failed` with Git's error and leaves the queue, and
  the rest still run; if none remain, the runner returns without building a
  candidate. Any other error propagates as before. A host-wide Git failure
  records every ready request `failed`; they are landed again after the host
  is fixed.
- **Checks.** A ledger lane runs the always gates (among them `python
  tools/finding_coverage.py --check`) plus the rule `finding-ids-static`
  (`python -m ty check src tests/findings`), so a closed row fails every
  finding test that still cites it.
- **Cost.** One `merge-base` and one `diff` per ready request per batch, plus
  two ledger reads and projections for each `LEDGER` request (about 14 ms per
  projection of the 1.7 MB ledger, measured 2026-11-02).

## 9. The fast landing (`land --fast`, HF-701)

The integrator's only push to main. It tests the exact merged tree on a
mechanically computed affected set, pushes it with a lease, and leaves a
receipt that the commit message and the pre-push hook read.

### 1. Problem, measured on 2026-11-04

- **Main went red.** The integrator landed HF-205 by hand: lane tests, a
  merge of `origin/main`, `land --static-only`, grep-selected Python readers,
  then `git push`. Nobody ran the touched Rust crates' tests on the merged
  tree. Two `molt-backend-native` lib tests then failed on main. The repair is
  `469dda571e`; its message records "failed under the dev and dev-fast
  profiles and passed under release-fast".
- **Local selection runs fewer Rust cells than CI.** The `backend-native`
  rule (a queue-batch gate, `tools/proof_plan.toml` "Native (Cranelift)
  backend Rust") tests `molt-backend-native` only under `release-fast`. CI's
  `rust.test.compiler-authorities` tests it under `dev-fast`. Debug assertions
  select `HardenedPlain` refcount storage, so the two HF-205 tests fail only
  under `dev`/`dev-fast`. Even the full queue batch would have missed it.
- **Features.** `cargo test -p <deleted-wasm-crate> --lib` runs 0 tests: the
  crate's default features are empty, and its tests need `test-util`
  (`086fbc6f2f`'s message: "`<deleted-wasm-crate>` with --features test-util 357
  passed").
- **Hand-picked tests.** HF-764's worker ran 56 focused `molt-runtime` tests,
  not the crate. Two `molt-runtime` lib regressions surfaced at a later merge.
- **The precheck is waived.** 11 of 27 landings since 11-01 waived the try run
  (integrator's count; landing subjects such as `5145540938` "with the try run
  waived" and `db54a2f968` "with the precheck waived" show the pattern). One
  retained receipt shows why:
  `/Volumes/VertigoDataTier/Molt/evidence/integration/9746bff8a580e4ac/03ffde220d54dcc906d763cbfb06f0157a7ce54e.try-run.heavy.json`:
  changed-crate Clippy 510.6 s, one `tests/cli` pytest cohort 599.1 s until
  the 900 s budget cancelled it, 12 gates never started.
- **The landing commit text is hand-written.** `086fbc6f2f`'s body lists what
  the integrator ran from memory. Nothing checks it.

Root cause: the push to main is a manual act with no mechanical link to a
tested tree, and the local Rust test selection is not derived from the cells
the plan declares for CI.

### 2. Prior art

- **The "not rocket science rule"** (Graydon Hoare): automatically maintain a
  repository of code that always passes all the tests. bors and homu (Rust)
  test the exact merge of an approved change onto main and push exactly that
  commit. Zuul gates the speculative merge. GitHub merge queues and Chromium's
  commit queue require checks on the merge result, not the branch. bors pays
  for this with queue latency (one change at a time); this design keeps that
  serial shape for the integrator's own landings and bounds latency by testing
  only the affected set.
- **Affected-target selection.** Chromium's CQ and Google's TAP run the
  targets a change reaches. Bazel answers it with `rdeps(universe, set)`.
- **In-repo precedent.** `tools/check_changed_clippy.py` (HF-318) lints the
  Clippy cells the plan declares, for the Cargo packages a change reaches.
  This design gives lib tests the same shape.
- **Compare-and-swap publication.** `git push --force-with-lease=<ref>:<expect>`
  publishes only when the remote ref still holds the expected value.

### 3. What already exists

| Fact | Canonical owner | Use |
| --- | --- | --- |
| Changed paths since a base, reach, reverse deps | `check_changed_clippy.changed_paths`, `Workspace`, `dependency_reach(workspace, paths, read_base)` | reused; the workspace manifests give the same path-dependency edges `cargo metadata` reports |
| Cargo argv parsing | `command_admission.parse_cargo_invocation` | reused |
| Gate selection, static vs try run | `select_landing_gates`, `SelectedGate.static/.try_run` | reused |
| Python direct-reader cohorts | `tools/test_dependency_graph.py` presubmit mode | reused unchanged |
| Repairs before gates | `repair_landing` | reused |
| Change-id citations | `molt_dev_change_ids.resolve_change_references` | reused |
| Gate execution, guards, logs | `run_selected_gates`, `GateRuntime`, `gate-NNN.stdout.log` | reused |
| Lane precheck | `precheck_landing` | **modified**: `budget=None` means no deadline; it returns its run records |
| Generated-file merge conflicts | `resolve_generated_merge` | reused |
| Publication lock | `integrate`'s repository integration lock | reused |
| Push confirmation (fetch + ancestor) | `integrate` step 7 | reused |
| Managed hooks | `install_git_hooks.py`, `.githooks/`, `checkout_provisioning` | extended |

Retired: the hand `git push` fast path, and design item 7's sentence "No new
pre-push hook ... is added" (edited in this change).
Not touched: the queue runner, batching and bisection. `land` without
`--fast` still enqueues and remains the path for a lane whose affected set is
too large for the integrator to wait on.

### 4. Mechanism

#### 4.1 Command

```
molt_dev.py land --fast --repo <slot> --subject "<one line>" [--no-push] [--dry-run]
```

`--fast` joins the existing mutually exclusive group (`--no-precheck |
--precheck-only | --static-only | --fast`). It runs from main's pinned
controller like every `land`; this lane's own first landing uses the existing
`--candidate-controller` bootstrap.

Steps:

1. **Source.** A clean committed checkout on a branch
   (`_assert_integration_source`); a managed `lane/` branch also passes
   `validate_lane_handoff`, as `land` requires. A pending queue request for
   the lane refuses (the existing `EnrolledLaneRefusal`).
2. **Writer lease.** Acquire the queue's integration lease before selecting
   the base. Hold it through the gates and publication. Reports take no lease.
   Before the first attempt, one **first-launch probe** copies the running
   interpreter to a new path and times one `-I -S -V` launch. Over 10 s
   (`FIRST_LAUNCH_LIMIT_SECONDS`; clear hosts measure 0.25-0.5 s) refuses
   the landing with the measured time and the cause (HF-1059): on
   2026-12-06 stalled first launches (82-206 s) failed gates after 4,504 s.
   `FirstLaunchCheck` states the host's check: macOS syspolicyd, Windows
   Defender, or none (no probe). There is no retry.
3. **Base.** `git fetch origin main`; `B` = full SHA of `origin/main`.
4. **Merge.** When `B` is not an ancestor of `HEAD`: `git merge --no-ff
   --no-edit B`. The shared resolver checks generated outputs and the
   methodology lock. Any unresolved source conflict runs `git merge --abort` and
   stops with the paths. No rebase: lane commit ids stay, so integrate's
   patch-id survival check (a rebase hazard) does not apply, and every lane
   commit is an ancestor of the result by construction. Main already holds
   merge commits from hand landings (`e625c9e053`); the queue's candidates
   are merges too.
5. **Repair** (`repair_landing`, may add one commit), then **citations**:
   `resolve_change_references(..., amend=False)` rewrites `change:I…` tokens
   and records them as a **new** commit (hooks run), never an amend, so no
   existing lane commit id changes. Because the lane is merged, not rebased,
   a citation of the lane's last commit stays valid (`tip=None`). `H` = the
   resulting `HEAD`, `T` = its tree. Content markers stay `integrate`
   options; `--fast` has none.
6. **Select** with `select_landing_gates(H, base=B)`. The affected set is
   every selected gate with `gate.precheck`: the static gates, and the try run
   (direct-reader pytest cohorts and `precheck = true` rule gates, which now
   include `rust-test-changed` and `runtime-lib`, 4.2). Every other selected
   gate is **deferred to postsubmit**. The receipt and commit list those
   commands separately from portability deferrals and postsubmit-only data
   readers. A fast landing has no queue batch. Postsubmit makes its own
   selection, so only its result proves execution. Before
   HF-937 the commit message said "Waived to the queue batch", and
   `runtime-lib` was waived that way, so no molt-runtime lib test ran on any
   path to main. A rule with `modes = ["postsubmit"]` is not selected at
   presubmit at all; gate yield sets it (`presubmit_test_strategy.md`, E).
   The try run used to drop a direct reader that a matched rule's pytest list
   also ran, leaving it to the batch: a lane that changed `tools/molt_dev.py`
   never ran `tests/test_molt_dev.py` before the queue. In presubmit a rule
   cohort (`pytest` or `pytest_select`) now splits: the graph's direct
   readers form a try-run cohort with the rule's own envelope and selector,
   and the rest stays with the batch, which runs both.
7. **Run** through `precheck_landing(..., budget=FAST_LANDING_BUDGET)`, and
   fail unless the result is `complete`: static gates first, then the try run under a 150 min
   ceiling (`FAST_LANDING_BUDGET` in `molt_dev_policy`, beside
   `PRECHECK_BUDGET`; the default `budget=None` keeps meaning the policy's
   900 s). Any refusal (budget or disk capacity) or failure stops the landing;
   no receipt is written. Gate guards keep their per-command timeouts.
   While the gates run, the queue's upstream watch (`_watch_landing_base`,
   one `ls-remote` per 30 s) compares `origin/main` with `B`. A move stops
   the running gates through their guards (`GateCancellation`,
   `UPSTREAM_ADVANCED`) and the next attempt starts at step 3, so a run that
   the lease would refuse ends at once, not at the push (2026-12-06: a
   50-minute run learned of 12 new main commits only at the push). The
   attempt carries nothing it did not complete; an unresolved guard closure
   stops the landing.
8. **Check** `HEAD == H` and a clean status (the gate runtime already checks
   the source at every gate boundary).
9. **Receipt** (4.3) for `(T, B)` listing `H`. `--no-push` stops here and
   prints the receipt path.
10. **Landing commit.** Fetch. When `origin/main` is still `B`: `git commit
    --allow-empty -F <message>` (hooks run; `commit-msg` adds `Change-Id`).
    Check `L^{tree} == T` and `L^ == H`, then append `L` to the receipt.
11. **Push** `git push --force-with-lease=refs/heads/main:B origin
    L:refs/heads/main`; **confirm** by fetch + `merge-base --is-ancestor L
    origin/main` (the exit code is not trusted).
12. **Outcomes after the push** (the push exit code is never trusted):

    | Observation | Action |
    | --- | --- |
    | step 10 fetch: `origin/main != B` | no `L`; repeat from step 3 |
    | `ls-remote origin refs/heads/main` == `L` (confirm fetch failed or not) | landed; done |
    | `ls-remote` == `B` | lease or network refusal; stop with the evidence, `L` kept unpublished |
    | `ls-remote` is a third value | main moved: `git reset --keep H` (only when `HEAD == L`), repeat from step 3 |
    | `ls-remote` fails | stop; no reset, no retry |
    | the `L` commit fails or its tree or parent differs | `git reset --keep H` when `HEAD != H`, stop |

    At most 3 attempts. After a confirmed landing, `land --fast` ensures the
    `git-hooks` input in the lane checkout (now identical to main), which
    installs the pre-push hook for the repository (4.4 Bootstrap).

    A repeat after main moved from `B` to `B'` reruns the static gates and only
    the try-run gates the move can affect (owner, 2026-11-11; measured: one
    landing spent 6,056 s, about half of it re-running every gate after an
    unrelated landing): a pytest cohort that the move's own selection also
    picks; a Cargo gate when the reverse-dependency closures of the lane's
    paths and the move's paths share a package, or either reaches the whole
    workspace or the toolchain; every other try-run gate. A move that changes
    no path reruns none. The receipt for `(T', B')` carries each skipped
    gate's record from `B` with `carried_from_base`, and the landing commit
    says "Carried from base"; postsubmit still runs everything on main.
    Chromium's commit queue and TAP make the same trade.

Idempotence: a re-run whose `HEAD` is a commit listed by the receipt for
`(T, B)` with `B` still current goes straight to step 10. Same tree and same
base, so no result crosses inputs. `--dry-run` fetches, prints the merge it
would make and the affected and deferred sets, and changes nothing.

Lane retirement after a fast landing stays the integrator's `lane retire
<slug>` (the lane is landed by ancestry); `land --fast` prints the command.

Goal (not an acceptance gate): a tools-only lane in minutes and a runtime
or frontend lane well under the 150 min ceiling on a warm target. The proof
measures three recent lanes against their retained precheck receipts. The
receipt's evidence is censored (the budget cut the cohort at 599 s), so the
numbers come from the measurement, not from it. A miss is reported with its
dominant gate; there is no waiver flag (section 10).

#### Proposed Mac execution tier (2026-12-15, pending owner ruling)

The 18-CPU, 128 GiB Mac can take pressure off the Linux queue. Select by
the **executables the whole action can create and launch**, including child
processes and dynamically loaded host code. Preserve host, ABI, toolchain
and invocation in the action key. A Mac result cannot satisfy a Linux cell.

| Work | Proposed placement |
| --- | --- |
| Static checks, generator verification and pure Python tests using installed tools only | Mac when declared dependencies exclude fresh executable code. A test launching a compiler or writing and running a script leaves this class. |
| Cargo check | Already allowed on the Mac. A cold check executes build scripts and loads proc macros. Count their distinct new images. |
| Links, native differentials, Rust tests, backend processes, unknown child behaviour | Linux. Reconsider bounded batches after measuring first launches. Keep platform-specific tests on their required host. |

**Cost of first use.** On macOS 26.4 a tiny fresh image took 0.126, 0.126
and 0.131 s, a 60.5 MB image 0.536 s, and second launches 0.005 s.
16 concurrent fresh images took 2.024 s total and 4 scripts 0.454 s.
Budget serial work at 0.13 s per new image plus 7 ms/MB. At 1, 10 and
70 MB this predicts 0.137, 0.200 and 0.620 s. The 60.5 MB prediction is
0.554 s. The timing alone cannot separate signature validation from scans.

A partly warm check of runtime, itertools and collections (libraries and
tests) took 33.98 s at 13:37:10 CST. Of 20 system-wide syspolicyd scan
pairs matched by path hash, 3 proc macro filenames matched (0.488 s).
3 launchers and 3 build scripts matched by time and nonunique names
(0.705 s). Together these 9 candidates covered 16,900,576 bytes and
1.193 s of scan work. Attribution of the 6 is uncertain and overlapping
compilation prevents subtracting that sum from wall time.

**Decision requested.** Start with installed tools and existing compile
checks. Reuse exact content and toolchain identities, prefer one test
image per crate and an in-process driver, and bound simultaneous cold
launches before widening eligibility. See [shared runtime](dev_shared_runtime.md)
for the cost of smaller images. Retain FirstLaunchCheck given HF-780,
HF-1059 and the daemon bursts in HF-1006. No exemption is assumed.
[nextest](https://www.nexte.st/docs/installation/macos/) and
[Nethercote](https://nnethercote.github.io/2025/09/04/faster-rust-builds-on-mac.html)
describe signer and parent attribution. Which process macOS attributes
through the app's disclaimer helper remains unverified.

#### 4.2 Changed-crate lib tests: `tools/check_changed_crate_tests.py`

A sibling of `check_changed_clippy.py`, run by the `[[rule]]
rust-test-changed` (`commit = true`, every mode, the same globs as
`rust-clippy-changed`, gate `python tools/check_changed_crate_tests.py --base
{integration_upstream_commit} --mode {landing_mode}`). At postsubmit it runs over every reached crate
and cell for the diff from last green to the tested tip. The owner moved it to
postsubmit on 2026-12-07 after it caught no defects in 148 presubmit runs
(20.8 gate-hours, 506 s a run). Its five candidate failures were build capacity
refusals. On 2026-12-10 that let the typed-callee and typed-payload chains
(c841d407e9, 4cabf01713) land with 67 red lib tests, so it runs again before
each commit and at landing. As of 2026-12-15 the cell records the tree it
actually ran against. Postsubmit can reuse a landing execution at the same
tree even though it selects over a different range. It checks every cell
independently and runs missing cells. See “Gate keys” in
`presubmit_test_strategy.md` for the inputs and measurements.

**Runtime libtests (2026-12-15).** Landing 9546ea3085 spent 393.684 of
497.487 seconds compiling three test images on molt-gate. Share the build
across verified checkouts of the same tree. Each gate still discovers and runs
the tests. See “Build once per selection” in `presubmit_test_strategy.md`.

**Reach (2026-12-15).** Both changed-crate rules use `paths_from` for
the same manifest inputs that key a cell. A file may feed several crates.
Follow each input to its member consumers, through excluded dependencies,
then take the reverse closure. At `66a15a73e1`, `include/molt/Python.h`
and `LICENSE` each reached 0 crates. Their declared closures contain 9
and 2 respectively. The unrelated path `LICENSE.other` reaches 0.

`paths = check_changed_clippy.changed_paths(base)` supplies the paths to
`reach = dependency_reach(Workspace.load(ROOT), paths, read_base)` with
`read_base` reading `git show <merge-base>:<path>`, exactly as
`check_changed_clippy.main` does. `reach.packages` are the reached members
(touched plus reverse dependencies; all members for root Cargo inputs or a
toolchain change). `reach.projects` (separate Cargo projects such as
`deploy/browser/simd-ops-rs`) have no declared lib-test cell; the selector
prints each as unverified.

**Sources.** A source is a `cargo test` invocation in the plan: each gate
string of every `[[rule]]` (rules have no tiers: they are the local tier),
and each `[[command]]` argv whose `tiers` include `pre-push`, both parsed by
`parse_cargo_invocation`. Its packages are its
`-p` values; a pkgid `name@version` is matched by its name (members such as
`cranelift-object@0.137.4` and `zlib-rs@0.6.8` keep the spec as written in
the cell; registry crates never match a member). A source is not
runnable here when it has `--no-run`, or a `--target` that is not the host
triple; the selector prints each such (source, crate) pair as unverified.

**Cells.** For each reached member `C` with a lib target:

1. **Runner-owned:** `molt-runtime` only. `runtime_test_gate_plan.SEMANTIC_IMAGES`
   names it with no case list, so the runtime gate runs its whole libtest
   (the parallel remainder plus the fresh-process lifecycle witnesses that a
   plain `cargo test --lib` cannot isolate). The cell is the `[[rule]]` gate
   that runs `tools/run_runtime_test_gate.py` with the semantic policy (today
   `runtime-lib`, `--profile dev-fast`), run unchanged. Its own child
   accounting is the 0-test and per-test authority. `molt-runtime-core` and
   `molt-runtime-math` run only declared cases there, so they get ordinary
   cells below.
2. **Declared:** for each runnable source `S` naming `C`, one cell keyed by
   `S`'s build flags: every Cargo token except `-p` entries, target selectors
   (`--lib --bins --tests --test X --bin X --examples --benches --all-targets
   --doc`) and `--timings`. `--profile`, `--release`, `--config`, `--target`,
   `--locked`, `--no-default-features`, `--all-features` and `--features`
   stay. The libtest options kept are `--skip X`, `--include-ignored`,
   `--ignored`, `--test-threads N`, `--nocapture`; positional name filters
   are dropped, so the cell runs the whole lib.
3. **Undeclared:** when no source names `C`, one cell `cargo test --locked -p C
   --lib --no-fail-fast`: the `test` profile and default features, the same
   unit `rust.test.default-truth` runs for `C` through
   `run_cargo_test_truth.py` (`cargo test --locked --workspace --tests
   --no-fail-fast`). The wrapper itself is never invoked.

**Execution.** Per source, features are filtered first (rule below), the key
is computed from the filtered build flags, then cells with an equal key merge
their packages and libtest options (a `--skip` list is a union of exclusions
the plan declares). Each cell runs once:

```
cargo test <build flags'> -p <C...> --lib --no-fail-fast [-- <libtest options>]
```

The cell is lib-only by declaration: it is the whole-crate lib proof the
worker contract names, not a replay of the source. The source command stays
CI's (and for rules, the batch's). Features: a qualified feature `pkg/feat`
stays when `pkg` is selected in the cell; Cargo refuses a qualified feature of
an unselected member (probed: `cargo tree -p molt-backend-native --features
molt-backend/native-backend` → "does not contain this feature"). An
unqualified feature stays when the source names exactly one package. A
dropped feature never changes `C`'s own features, but it can change the
features of a dependency `C` shares, so the cell is **narrowed**: the selector
prints the dropped features, and the receipt and commit message list the
crate as narrowed in that cell. CI still runs the source verbatim. HF-205 is reproduced exactly: the `compiler-authorities` cell for
`molt-backend-native` keeps `--profile dev-fast`, its `--config`,
`--no-default-features` and the `molt-backend/...` features when
`molt-backend` (a reverse dependency) is reached.

The selector runs each cell as a child of its own process under the gate's
environment, guard and Cargo target, as `check_changed_clippy` does (it also
runs the registered `run_runtime_test_gate.py` wasi-clippy wrapper as a
child). Both changed-package selectors declare `shared-child`. A selection
at the checked-out tip uses the same Cargo reach as the selectors. With
no package or project reached, the commands still run and require no
target reservation. Other selections retain shared ordering and backing
protection, including replay against another base and synthetic triggers.
Landing result readers use the development tool cohort without Cargo. Cargo output admission belongs to the
actual writer after selection and reuse. The runtime gate cell (rule 1)
is invoked as its declared argv.

**Accounting.** Cargo runs with stderr joined into stdout on one pipe. Cargo
runs test binaries one at a time, so each `Running unittests <src> (<path>)`
line (regex `^\s*Running unittests \S+ \((?P<path>.+)\)$`) precedes its
binary's libtest output. The path's file stem `<lib_name>-<hash>` maps to the
package through each member manifest's `[lib] name` (default: the package
name with `-` → `_`). A `Running` line that maps to no selected package
fails the cell. A selected crate whose `[lib]` sets `test = false` or
`harness = false` has no libtest summary: it is printed unverified, never
counted. A golden Cargo log fixture pins the parser. Each binary's
`test result: (ok|FAILED). N passed; M failed; K ignored; …` line is bound to
that package. The selector prints one line per (cell, crate) and one final
JSON line (`molt.changed-crate-tests.v1`: cells, argv, exit, per-crate
counts, unverified, dropped features). It fails when:

- a cell exits non-zero (a compile failure prints Cargo's error and has no
  summary);
- a selected crate has no summary in its cell;
- a crate that a **declared** source names runs 0 tests across all its cells
  (the the deleted hand-written WASM code generator crate trap), unless it is in the typed
  `LIBS_WITHOUT_TESTS` list of members measured to have no lib unit tests
  (`molt-backend`: its tests live in its bins and integration targets); an
  entry that runs tests fails too, so the list only shrinks. An undeclared
  crate's 0 is printed, not failed: the plan names no tests for it.
- Each cell runs with the union of its sources' declared toolchains,
  projected through `tools/toolchain_env.py` (the LLVM cell needs
  `llvm-sdk`); a toolchain that is not provisioned stops the gate with its
  install command, as changed-crate Clippy does.

**Schedule and retry.** Cells run beside each other, up to three by host
memory (`cell_workers`), with the runtime gate as one more job. Cargo's build
lock serializes their builds on the shared target and releases it before tests
run, so one cell's test run (`host_diagnostics` and `daemon_server` take 90 to
230 s each at `--test-threads=1`) overlaps the next cell's build. Each cell's
output prints whole when it finishes. Libtest's last `failures:` block names
each failed test, also under `--nocapture`. When every failure is a named
test, the final JSON line lists each failed cell's rerun (`failed_tests`: the
cell's build and packages, only its failed targets, `--test-threads=1
--exact NAME...`), and the landing reruns those alone through
`--rerun-failed <stdout log>` instead of the whole gate: on 2026-11-15 a whole
rerun spent 808.2 s to fail the same two tests again. A build failure or a
missing summary still reruns the whole gate once.

A refused build has no test verdict. The changed-crate executor stops
admitting cells even under `--keep-going`, drains the active cells and
reports a disk or toolchain refusal on its terminal JSON line with exit 2.
The gate executor requires the selected command, that exit and the typed
stop together after checking guard closure. This goes through the existing
infrastructure stop path. A completed cell failure still fails the matrix,
and an incomplete matrix cannot narrow the retry to named tests.

**Cost by reach class.** A leaf crate change runs its own cells. A shared
crate (`molt-ir`: 9 members) runs about 8 cells. A root Cargo input or
toolchain change reaches all 56 members: every cell, including the runtime
gate. The selector prints the cell count first; such a lane should land
through the queue. The batch's per-crate rules (`backend-native`,
`runtime-lib`) stay; in the batch they duplicate part of this gate, a known
cost to measure before any removal.

#### 4.3 The landing receipt: `tools/landing_receipt.py`

One stdlib-only module owns the schema, the store, the message projection and
the push check.

- **Store:** `<git-common-dir>/molt/landing-receipts/<tree>.<base>.json`,
  beside the queue's `landing-queue/`. Every worktree, the queue sandbox (a
  registered worktree of the same repository) and the hook share the common
  directory. Writes are atomic (temporary file, then `os.replace`).
  Retention: receipts older than 30 days retire when a receipt is written
  (the queue's `RESULT_DAYS`); a pruned receipt makes the hook refuse with
  the `land --fast` command, which re-tests.
- **Schema** `molt.landing-receipt.v1`: `{schema, status: "passed", mode:
  "fast"|"queue", base, tree, tested_commit, commits, controller,
  started_at, finished_at, selection_sha256, gates: [{phase, command, backend_profile?, seconds,
  counts, log}], deferred_to_postsubmit: [command], deferred: [text], postsubmit_only: [file]}`.
  The pinned trunk writer and candidate hook share the push envelope. The hook
  requires a passed receipt naming the exact tree, base and commit. Reuse also
  requires a matching `selection_sha256` over command and backend Cargo profile
  pairs, deferred commands and postsubmit files. Earlier selections lack the
  deferred command field and cannot supply replay evidence. `counts` is `{passed, failed,
  ignored}` or null.
- **Counts** come from each gate's `gate-NNN.stdout.log`: libtest `test
  result:` lines summed, or the pytest terminal summary (`N passed, M skipped
  …`); null when neither appears (static gates) or when gates ran on the farm
  (no local logs).
- A passed receipt requires every gate in the executing selection to pass.
- **Writers:** `land --fast` (mode `fast`) and `integrate` (mode `queue`,
  `base` = its captured upstream, `commits` = its selected commit, written
  after gates and before its push; it runs every selected gate, so `deferred_to_postsubmit` is
  empty). `integrate` keeps its plain fast-forward push; the hook checks the
  remote value it replaces.
- **Trust:** a receipt is an unsigned local file. It guards against mistakes,
  not against an adversary.

**Commit message.** `landing_receipt.commit_message(subject, receipt)` is the
only producer:

```
<subject>

Landed by molt_dev.py land --fast: tree <T> passed on base <B> (tested commit <H>).
Static gates: <n> passed.
Python readers: <k> pytest cohorts, <p> passed, <s> skipped.        (omitted when k = 0)
Rust lib tests: <crate> [<cell>]: <p> passed; ...                   (omitted when none)
Deferred to postsubmit: <command>; ...                                ("none" when empty)
Unverified here: <text>; ...                                        (omitted when empty)
Receipt: landing-receipts/<T>.<B>.json
```

Lines wrap at 72 columns. The `commit-msg` hook then appends `Change-Id`.

#### 4.4 The pre-push hook

`.githooks/pre-push` is a new active managed hook (marker
`molt-landing-receipt-hook`; the retired drift-gate entry stays retired). For
every stdin line `<local ref> <local sha> <remote ref> <remote sha>` whose
remote ref is `refs/heads/main`, it runs `tools/landing_receipt.py check-push
--remote-ref ... --local-sha ... --remote-sha ...` through
`molt-hook-launch.sh`. A main update is refused unless:

- the local sha is not the zero id (deleting main is refused);
- the remote sha is not the zero id (main must already exist);
- `git rev-parse <local sha>^{tree}` succeeds (an unknown object refuses);
- the update adds no line under the frozen Python front end
  (`refuse_donor_growth` compares the remote sha with the local sha). The
  generated files excepted are the outputs that `tools/generator_manifest.toml`
  lists on main and in the pushed commit. Every main update the hook sees
  passes this check, whichever tool wrote its receipt. `land --fast` and
  `integrate` ask the same function before their gates, so a refusal costs
  no farm run and a queue batch bisects to the one request. The post-submit
  auto-revert pushes without the hook, so it can restore donor lines that
  its culprit deleted;
- `landing-receipts/<tree>.<remote sha>.json` exists, parses, has
  an admitting status and lists the local sha in `commits`. The hook checks
  the comparison for `passed-on-red` and the owner evidence for `forced`.
  A green run records `passed`.

A refusal exits 1 and prints, for example, `pre-push: refused main update to
<sha>: no landing receipt for tree <T> on base <B>; land through
\`molt_dev.py land --fast\``. `integrate` writes its receipt for exactly the
commit it pushes (its `selected_commit`).

Other refs (lane branches, tags) pass. Multi-ref pushes check each line. A
checkout whose `tools/` lacks the checker refuses a main push and names
`land --fast`.

**Scope (I1).** The hook guards managed checkouts. `git push --no-verify`, a
clone without the hooks, and a non-Molt client bypass it. Break-glass for a
red main stays the owner's explicit `--no-verify` push, recorded in the
ledger.

**Bootstrap.** `checkout_provisioning` installs hooks only from a checkout
whose `.githooks` matches `origin/main`, and `land` never provisions the
`git-hooks` input (`test_land_leaves_the_shared_hooks_to_lane_start`), so a
lane that changes `.githooks` lands without installing unpublished hooks; no
provisioning change is needed. The hook table (`install_git_hooks.HOOKS`)
keeps the retired drift-gate `pre-push` entry first, which removes only a
hook that carries its own marker, then the active landing-receipt entry
(tests prove both orders). A chained foreign `pre-push` hook gets its own
copy of stdin, so it cannot consume the refs the check reads. Rollout: this
lane lands `integrate`'s receipt writer, `land --fast` and the hook together.
I1 takes effect when the hook is installed: `land --fast` installs it after
a confirmed landing of a managed lane (step 12; the lane then equals main),
and `lane start` provisions it for every later lane.

### 5. Invariants

- **I1.** Once the hook is installed, a push from a managed checkout
  advances `main` only to a commit `L` whose tree has an admitting receipt for
  the main it replaces, listing `L`. It guards against mistakes; anything that
  can push can also write a receipt or pass `--no-verify`.
- **I2.** Only passed gates enter the reusable list. A red comparison
  records failures separately. Failed and interrupted receipts cannot
  authorize a push.
- **I3.** A crate's lib-test cells come from declared plan commands; Cargo
  defaults appear only as the declared truth unit for a crate no command names.
- **I4.** A crate named by a declared source that runs 0 tests fails.
- **I5.** `land --fast` pushes with `--force-with-lease=refs/heads/main:B`
  under the integration lock, and `B` is the main its try ran on; a moved main
  is re-merged and re-tested; a published `L` is never reset.
- **I6.** A landing commit's verification and deferral text is a projection of
  its receipt; only the `Change-Id` trailer follows it.

### 6. Consumers changed

| Path | Change |
| --- | --- |
| `tools/molt_dev_queue.py` | Modify: `--fast`, `--subject`, `--dry-run`, the fast landing flow |
| `tools/molt_dev_precheck.py` | Modify: `budget=None`, run records |
| `tools/molt_dev.py` | Modify: `integrate` writes a receipt before its push |
| `tools/proof_plan.toml` | Modify: rule `rust-test-changed` |
| `tools/check_changed_crate_tests.py` | Create |
| `tools/landing_receipt.py` | Create |
| `.githooks/pre-push` | Create |
| `tools/install_git_hooks.py` | Modify: active pre-push hook |
| `tools/check_subprocess_guard_coverage.py` | Modify: allow the hook checker's bounded raw `git` (stdlib-only, before any environment) |
| `tools/molt_dev_land_fast.py` | Create: the fast landing flow |
| `tools/molt_dev_change_ids.py` | Modify: `amend=False` records resolved citations as a new commit |
| `tools/check_changed_clippy.py` | Modify: `base_reader` shared with the crate-test gate |
| `tools/subagent_contract.py`, `tools/check_subagent_contract.py` | Modify |
| `docs/design/landing_queue.md`, `docs/ops/INTEGRATION.md` | Modify |
| `docs/agent/PROOF_PLAN.generated.md` and other plan projections | Regenerate (`tools/generators.py write`) |
| `tests/tools/test_check_changed_crate_tests.py`, `tests/tools/test_landing_receipt.py`, `tests/test_molt_dev.py`, `tests/tools/test_install_git_hooks.py`, `tests/tools/test_subagent_contract.py` | Create or modify |

### 7. Costs

- Hook: one Python start per push through `uv run --no-project --offline`
  (measured in the proof); a main push reads one JSON file and runs one `git
  rev-parse`.
- Selection: manifest and plan parsing; no Cargo process before the cells.
- Crate cells: one Cargo build per distinct cell key into the checkout's
  shared target; a warm target rebuilds only changed crates and dependents.
  `molt-backend-native` has 5 sources and up to 4 distinct keys
  (`native-callable-abi` and `compiler-authorities` at dev-fast;
  `backend-native` and `backend-llvm`/`llvm.test.lowering` at release-fast).
- `land --fast` versus the precheck: the same static and try-run gates plus
  one merge, without the budget; measured per 4.1's acceptance.

### 8. Test plan

`tests/tools/test_check_changed_crate_tests.py` (real plan and synthetic
plans): path → reach through `dependency_reach`; cell derivation for
`molt-backend-native` (dev-fast with `--config`, release-fast), for
the deleted hand-written WASM code generator crate (never the empty default), for `molt-runtime` (the
runtime gate), for `molt-runtime-core` (ordinary cells), for an undeclared
crate (truth unit), for a foreign `--target` source (unverified); a golden
argv; feature filtering; accounting binds summaries to crates through lib
names, fails a missing summary and a declared 0, prints an undeclared 0.

`tests/tools/test_landing_receipt.py` (real temporary Git repositories with
the real hook): no receipt refuses; a matching receipt admits; a base
mismatch refuses; a commit not listed refuses; non-main refs and tags pass;
a multi-ref push checks each line; deleting main refuses; the message
projection is golden, and `Change-Id` follows it.

`tests/test_molt_dev.py` (real-controller fixtures): `land --fast` on a lane
behind main merges, tests, pushes `L` with the lease (`origin/main == L`);
main moved after the receipt: retry re-merges and re-tests; a failing gate
pushes nothing and writes no receipt; `integrate` writes a receipt the hook
admits.

Real landing: `land --fast --no-push --candidate-controller` on this lane,
then the parent's `land --fast`. Measurement: `land --fast --no-push` on three
recent lanes against their retained precheck receipts.

### 9. Out of scope for this change

- Python reader over-selection for `src/molt` changes: measured in the proof;
  a fix belongs to the dependency graph's presubmit policy, with numbers.
- Removing the batch's per-crate Rust rules: they duplicate part of
  `rust-test-changed` in the batch; removal waits for measurements.

#### Review

Two Elephant Goldfish rounds (fresh-context reviewers given only the design
file): round 1, design, implementation-readiness and codebase-details
reviewers (8 blockers, 20 majors in total); round 2, design and
implementation-readiness reviewers (3 blockers, 10 majors). Every blocker and
major was resolved in the text above or recorded under "Out of scope".

### 10. Expected failures and slow cases in the landing presubmit (HF-623)

Owner, 2026-11-05: "Do not turn every bug into a new registry, receipt
schema, orchestrator, or policy gate." and "Before landing, complete the
affected consumer migration and run the focused checks required to trust
that change." The landing presubmit runs the static gates and the focused
readers of the changed authorities, within about 600 s; heavy suites run in
postsubmit and at release milestones.

**Expected failures.** The typed `flaky(OpenFindingId)` marker
(`tests/findings/__init__.py`) is the only expected-failure form, as LLVM lit
`XFAIL:` lines, rustc compiletest `//@ ignore-*` directives and Chromium
[TestExpectations](https://chromium.googlesource.com/chromium/src/+/HEAD/docs/testing/web_test_expectations.md)
keep theirs in the tree, reviewed like code and tied to a tracking issue.
Collection refuses a marker whose finding is not open, so the marker expires
with its row. Presubmit skips a marked test; postsubmit's `--run-flaky` runs
it with normal pass and fail. There is no per-landing waiver flag, no waiver
receipt field and no audit tool: the marker is in the tree, so
`git grep -n "flaky(" -- tests` is the audit. A per-landing `--waive` design
was reviewed twice and retired by the owner before any code landed.

**Slow cases.** The `slow` marker (pyproject.toml) already names the tests
that exercise long toolchain paths, and the CI fast cells deselect them.
Presubmit runs no `slow` case: every selected file's cohort passes
`--skip-slow`, and `tests/conftest.py` skips its `slow` cases, even in a test
file the lane edits. Owner, 2026-11-06: presubmit stays within minutes and
postsubmit on the farm owns the slow cases (revert on a new failure). Readers
and edited files used to run whole, and the linked WASM end-to-end cases (one
`molt-wasm-host` peaked at 9.8-11.0 GB on main and on the batch alike) failed
landings on the per-gate memory slice, not on the change. A skip, not
`-m "not slow"`, keeps a cohort whose cases are all slow from ending with
pytest's exit status 5. Postsubmit keeps each owner's selector and runs every
slow case. The provisioning cases that publish real Python images
(`PUBLISHES_IMAGES` in `tests/test_checkout_provisioning.py`, 22-214 s per
case in landing gate logs) are now `slow`; `repository.docs-tests` declares no
selector, so CI coverage is unchanged.

Measured on this host: over the last 36 first-parent commits on `main`, the
presubmit graph selected a median of 3.5 and a p90 of 101 test files (914 at
most, for `src/molt/cli/__init__.py`); 2.5 and 22 of them (89 at most) import
the change. A marshal change selects 90 files and runs one whole; the
image-publishing provisioning cases now skip there and still run when
`src/molt/checkout_provisioning.py` changes.

**Importers only (owner decision, 2026-11-06).** Presubmit runs the changed
tests and the tests that import or run a changed non-stdlib source
(`DirectReaders.importers`). A test that reads a changed path as data, through
a directory or by compiling a changed stdlib source is a data reader: presubmit
leaves it to postsubmit, which selects it through the whole graph. Over 36 main
commits this moves the p90 from 101 to 22 files (89 at most). Two exceptions
keep a data reader in presubmit: a recent postsubmit failure, and a reader that
a curated rule runs anyway. A data reader with no landing envelope (a build
cell, or no cell) keeps its `deferred` entry, because postsubmit cannot run it
either. The landing receipt names the readers left to postsubmit
(`postsubmit_only`, part of `selection_sha256`); the commit message counts them.
The trade-off is accepted: presubmit no longer runs data-authority readers (for
example the readers of `tools/proof_plan.toml`); `tools/generators.py check`
still runs as a static gate. Landing attempt 16 (a combined candidate) had
selected about 1,000 files and stopped twice on host memory pressure. Postsubmit
must prove the readers selected by the tip diff before last green advances.
Report readers without a landing envelope as deferred.

**Definitions, not files (2026-11-12, HF-623).** An importer is selected when
its first hop reaches a definition the change touches, not any part of a
touched file. The graph already holds one node per top-level definition and
one for module-level code (`path::name`, `path#init`); a changed module that
parses on both sides is refined to the definitions whose syntax differs, plus
those that name a changed module-level binding, closed over the module's own
callers (`changed_module_nodes`, `DependencyGraph.changed_nodes`). A change to
module-level code selects the tests that import the module themselves; tests
that reach it only through a conftest run it at import the same way, in
postsubmit. A test that holds the whole module (an attribute call the graph
cannot resolve), a new or deleted module, a module that does not parse, and a
module-level statement with an import-time effect beyond binding names stay
file-level. The consumer gate refines against `HEAD`; a landing against its
upstream (`GateConfig.change_base`). Measured on the venv_exec bootstrap change
(`dx.py`, `checkout_provisioning.py`, `molt_dev.py`, `venv_exec.py`): 992 test
files file-level, because the root conftest uses two `dx.py` functions, and 60
refined. Postsubmit still selects every dependent through the whole graph.

## Costs

Commit metadata comes from one typed, NUL-framed Git history read: original
identity, parents, subject, Change-Ids and optional patch equivalence. Integration
retains the selected range's immutable records for its subject display instead
of starting one Git process per commit. Representation checks obtain parent
counts and native patch-equivalence marks from a right-only symmetric-difference
walk, replacing separate merge enumeration and cherry processes. The chosen
merge-base window still bounds Change-Id matches, and merges still require
actual ancestry. This uses [Git's native history and cherry comparison](https://git-scm.com/docs/git-log)
with Python orchestration, following [Bazel's amortized worker execution](https://bazel.build/remote/persistent)
and [Ninja's minimum incremental work](https://ninja-build.org/manual.html).
The selected immutable records are reused only within that operation; mutable
ref and source fences remain fresh. Subject rendering changes from O(commits)
processes to one history read. Patch comparison now occurs during that walk even
when Change-Ids could suffice, an explicit trade whose graph cost must be
included in latency measurements.

Real-controller tests share one immutable committed driver history per pytest
session across xdist workers and the driver/claim families. The existing
`shared_session_tree` lock publishes it once, following
[pytest-xdist's session-fixture guidance](https://github.com/pytest-dev/pytest-xdist/blob/master/docs/how-to.rst#making-session-scoped-fixtures-execute-only-once).
Driver, generic integration and claim fixtures copy prepared repository pairs
through `copy_git_fixture` with an explicit `GitFixtureRole`. Seed publication
uses a sibling-relative remote so atomic staging renames preserve it. A
materialized subject binds its canonical absolute private origin, so linked
worktrees at another depth share a valid remote. This
keeps source, Git objects, indexes, refs and config private, without alternates
or cross-test hardlinks. Generic fixtures publish their tiny prepared pair once;
driver and claim families share the committed driver history. Actual
fetch/rebase/push, pinned-controller selection and retirement still execute in
the subject tests. Like
[LLVM lit's per-test output directories](https://github.com/llvm/llvm-project/blob/main/llvm/utils/lit/lit/TestRunner.py),
mutable test outputs remain separate from shared inputs. Tests of Git clone
itself and lane-provisioning fixtures retain their distinct setup contracts.

Copying an index also copies its donor stat records. The canonical copy now
refreshes that private index once through `git update-index --refresh`, before
read-only source fences. Those fences intentionally disable optional index
writes; an unrefreshed copy otherwise rehashes unchanged files on later reads.
Regular worktree files receive fresh mtimes, as Git checkout would give
them. Preserving old donor mtimes plus a refreshed index can hide an edit
inside a coarse ctime tick; fresh checkout mtimes preserve Git's racy-file
check. Git metadata keeps its copied times. The refresh retains Git's content
comparison and ctime checks. A real-Git
control changes a tracked file without changing size or mtime, then requires
the ordinary source observation to reject it. Config/ref and direct object-byte
mutations also prove isolation beyond Git's atomic ref replacement. Each
published seed's HEAD, tracking main and remote main agree before a subject
can repair stale state.

The cold cost remains one driver indexing/commit and tracking-ref preparation.
Each subject copies private metadata and shares blocks where supported,
otherwise copies bytes, rewrites one remote and refreshes one index. On macOS
arm64, three alternating comparisons including setup and two real source
observations measured medians of 1.019 s for cloning and 0.894 s for the
fresh-mtime prepared copy, including its one index refresh. Subsequent source
observations took 78–79 ms for clones and 79–91 ms for prepared copies; the
saving was in preparation. These three-pair fixture-cost observations do not
establish a whole-gate or compiler-throughput improvement. Other host
performance cells remain unmeasured. Git commands retain the existing executor,
state-use custody and mutation/transfer guards.

- A candidate that selects every family runs the whole pre-push tier. On
  this Mac the calibrated Python cells take 20 s to 601 s each (2026-10-17);
  the slowest, `python.unit.surface-contracts.macos`, now exceeds its 600 s
  budget (HF-263). The makespan is the slowest cell, not the sum, when the
  executor overlaps commands within the host's capacity.
- Enqueueing returns at once, transferring managed lane custody. Retirement
  adds Git identity/status checks and a metadata-only ignored-path census; it
  checks the finite provisioning inventory without spawning provisioners or
  reading artifact payloads. This work is cold and scales with checkout path
  metadata, not per-user executable work. A held lane remains recoverable and
  its terminal result identifies the remaining integration-owner action.
- Local presubmit and postsubmit qualification remain distinct from hosted
  release acceptance. Their wall time must be measured against real lanes.

## Hosted evidence handoff

The existing classifier publishes its canonical selection as
`molt.proof-selection.v1`, separately from executable receipts. The artifact
binds the exact tested commit/tree, proof authority, declared tier and GitHub
run/attempt. Its changed paths or full-plan mode reconstruct the complete
family selection; received receipt files never determine the required set.
The same `family_outputs` projection continues to feed CI job outputs and its
aggregate verdict. This adds transport for an existing fact, not a second
selection registry or scheduler.

`ci_triage.py --verify` joins that artifact with the existing receipt verifier
and strict ZIP reader. It pins a completed successful run, retrieves immutable
artifact IDs and digests, verifies source and coverage, then rechecks the run
and source before reporting success. Unique earlier-attempt receipts can
prove the same unchanged source; duplicates remain errors. A missing current
classifier is unavailable, including a partial rerun that retained its older
classifier. No timestamps, newest-artifact choice, automatic rerun or checkout
mutation substitute for evidence. CI lifecycle and coverage are separate
results, and neither grants installed-release acceptance.

This follows [Bazel's structured build-event contract](https://bazel.build/remote/bep):
announced work and its completion must be joined programmatically. It retains
Molt's existing proof plan and receipts rather than introducing Bazel or a
second execution system. [rustc's supported workflows](https://rustc-dev-guide.rust-lang.org/building/suggested.html)
likewise keep routine development behind maintained project commands.

Ordinary triage keeps its existing lazy startup and completed-log cache.
Explicit verification costs one paginated artifact inventory, one streamed
download per selected artifact, bounded archive validation/extraction and the
existing evidence hash checks, plus source/run fences. Time and storage scale
with downloaded evidence bytes; no compiler, environment publication or proof
execution occurs. Failed downloads and receipts remain recoverable. Guard
incidents/current-test evidence are exported by one shared CI action; no
additional profiler or per-test write is introduced by this handoff.

## Migration

### Implementation progress on 2026-12-15

A fresh batch takes every ready request. Only bisection persists a split.
Queue, synchronous landing and confirmed reverts share the repository
writer lease. The revert probes first and rechecks the exact failing tip
under the lease. Status and session start name the holder or missing runner
after 30 minutes without publication. Post-submit still needs a verdict
per published head. Selecting the newest pending head can skip a publication.
Only post-submit advances last green.

Section 4a is partial. Dispatch can adopt a committed lane without a record.
Lane start enforces two active Changes per owner except landing repairs.
The slug and slot locks serialize creation. They do not lease the workspace
for its lifetime.
There is no reference-transaction hook, owner index, probe creation path
or generated Change custody model. Enforce these at creation, release the
enrollment on failed and stale requests, and check overlap and staleness
from live records. Retiring an abandoned lane no longer creates a bundle.
Harvest and removal of obsolete claim tools remain open. Hidden
ref deletion still requires separate authority.

Four of 14 jobs reported on 14 December lost their result. Since
340b4c415b the starter hands collection to a detached owner on driver
exit. The collector checks the submitted commit, tree and request digest.
Moving a lane cannot invalidate that evidence. The publisher still checks
its candidate before advancing main. A stopped farm service and an
interrupted fetch still require a terminal record and acknowledgement
before the host can free the result.

For native comparisons both landing and post-submit check the complete
selected program set before using its keys. A complete result that loses
a required pass is red. An incomplete result cannot replace the base.
Post-submit keeps the previous passing witnesses on either failure.

HF-373 lands in this order, one slice per landing: the pinned controller;
stable change ids; checkout provisioning and lane commands; the queue with
batches and bisection, which replaces every private landing wrapper.

1. Local gate blocks and command receipts use the existing proof executor.
2. The queue on this host uses typed presubmit/postsubmit selection and health
   receipts; cross-host qualification remains separate.
3. Linux and Windows cells on the farm.
4. Rollups and bisection reuse passes by declared input identity.

## Executor-owned landing budget and stall evidence (HF-623, HF-779, HF-780)

The 2026-11-05 host sample found 15 stalled-child failures in 174 landing
try runs: nine managed-Python commands at 120 seconds, five fresh executable
launches at 10/60 seconds and one guardian acknowledgement at 30 seconds.
Four pytest gates each sizing against all 18 host CPUs could start 72 workers.
The operator cap of three avoided that oversubscription, but a capped try run
took 1423 seconds against its 900-second deadline. These are the motivating
measurements, not qualification of the changes below.

The proof executor owns one CPU budget for its batch, using the existing
`molt.host_capacity` authority: affinity/quota, without the efficiency cores
on macOS (until 2026-11-14 it took only `hw.perflevel0`, 6 of an M5 Max's 18
cores, so every batch ran its pytest gates at `-n 3`). It divides that budget among the possible concurrent pytest gates
within their resource limits. Every pytest gate reserves at least one CPU,
including serial `-n 0`; a one-CPU host serializes pytest sessions. The runner
bounds each share by its existing memory slice and declared per-worker memory,
then passes an explicit `-n`. Receipts retain declared and executed argv,
worker count, wall duration and child CPU usage from the guard's sole reaper.
No operator worker override or cross-process jobserver owns this allocation.
Non-pytest build commands retain their existing toolchain resource policies.

Local and CI gates draw from one memory budget after host headroom and any
parent allocation. Each command reserves a share at dispatch based on ready
work and outstanding reservations. The executor returns it after the guard's
verdict and records the assigned bytes. The next command can use the available
budget once its peers finish. The existing Cargo and pytest policies size
their own workers within the assigned memory.

Keep deadlines, not a progress-based hang detector: CPU silence cannot tell
blocked I/O from a hang. Managed-Python consumers reuse the existing 900-second
identity-probe bound, rather than imposing an outer 120-second deadline.
Fresh native launches and guardian handoffs use their owning named bounds,
with the measured scan/host-wait cause beside each definition. The try-run
budget follows the owner's 2026-11-05 19:50Z correction: a 600-second presubmit
p90 target, met by selecting actual readers rather than allowing longer runs.
Failure history prioritizes readers without admitting unrelated failures.
Consecutive try-run gates with the same declared memory demand share one
development grant. The grant ends with that group. A Cargo gate's envelope
therefore stops reserving memory when a later Python-only group starts.
Each pytest command can reserve its requested workers even in a group of
one. The host caps those workers by CPU and memory. Cargo shares one
memory envelope across its jobs. For each command and profile, request the
highest observed average CPU use rounded up (child CPU seconds divided by
wall seconds) within the existing host receipt history. A cold command asks
for the worker limit. Divide granted CPUs among simultaneous Cargo gates.
A pytest session uses its declared worker memory even when it builds.
Admission wait for each group is outside the execution budget. The passing
attempt's log retains its original gate ordinal in that group's evidence.
The enclosing cancellation still wins over a child deadline or retry. Diagnostic
and cleanup grace remain bounded. A reader that the change reaches only
through its pytest harness or its data runs its fast cases and leaves its
`slow` cases to postsubmit (section 10 of the fast landing). Such readers can
still number in the hundreds for a broad change, so the full presubmit wall
time is not yet qualified from receipts. It does not promise admission against
foreign processes or prove that Gatekeeper caused a particular wait.

D1's `flaky(OpenFindingId)` quarantine is distinct from strict expected failures:
collection validates the open identity, presubmit skips with its finding reason,
and postsubmit passes `--run-flaky` and executes normally. It is the only
expected-failure form (section 10 of the fast landing). A slow test is not a
flake; no current test is quarantined without evidence. `ci_triage` owns the
exhaustive infrastructure-retry classification. Only a typed launch resource
failure (EAGAIN or ENOMEM) before payload execution can receive one retry.
`Popen` may fork and reap a child whose exec failed, so this is not a claim
that no child was ever born; pre-exec CPU usage is unknown. Its controlled
pre-exec hook only sets limits and writes its startup pipe. See
[CPython's launch exception contract](https://docs.python.org/3/library/subprocess.html#exceptions).
Source drift, cancellation, product failures, timeout alone and unresolved
custody do not qualify. Both attempts retain separate streams and classified
records; they share the enclosing try-run bound. There is no retry ladder.

For a timed-out direct Python child, enable CPython's `-X faulthandler` and use
its fatal SIGABRT dump before the existing tree termination. This is a timeout
termination signal, not a harmless diagnostic request. Send only to the owned
root under the sole reaper's signal lock; do not signal arbitrary descendants.
The flag is part of the launch: as with `subprocess.run`, the result's `args`,
a timeout's or failure's `cmd` and every receipt's executed argv name the
launched argv, while a repro command names the request, because the guard adds
the flag again. An exec, disabled handler or interpreter not yet initialized can
leave the dump unavailable. Windows has no POSIX signal dump. Output tails stay attached to the
timeout exception and its diagnostic; incident profiles follow the run's durable
evidence directory, outside reclaimable scratch. Never let diagnostic collection
block the guard's independent deadline backstop.

`molt doctor` reports a fresh directly executed shebang script's first and warm
launch durations on macOS, along with the limited read-only Developer Tools
policy observation available on that host. Timing indicates first-exec overhead,
not proof of a native Gatekeeper scan; per-app permission may remain unknown.
It links the owner instructions and never changes security settings.

The implementation must migrate executor callbacks, both command runners,
receipt projections, timeout readers and test witnesses together. Unsupported
shell pytest programs refuse before spawn; recognized argv wrappers use the
one proof-command parser. Independent tests observe simultaneous allocations
on 1/2/6/18-CPU hosts, actual child argv, memory pressure, serial mode,
retry refusal/attempt retention, a real timeout's named blocked frame, and
flaky collection versus postsubmit execution. Native/WASM program semantics
are unaffected. Worker precheck is distinct from parent-owned landing under
worker load.

Design review, 2026-11-05: two sequential isolated read-only Goldfish reviews
(design and implementation readiness). The first identified seven gaps;
dispositions tightened diagnostic signal custody, launch retry eligibility,
enclosing-budget precedence, serial/memory floors, supported wrapper parsing,
probe interpretation and evidence required to quarantine a test. The second
identified a shell-budget escape; unsupported shell pytest now must refuse.
No design finding remains unresolved. Full design and review records belong
in the lane's external evidence, not tracked per-run logs. Primary precedents:
[pytest-xdist explicit workers](https://pytest-xdist.readthedocs.io/en/stable/distribution.html),
[Ninja job pools](https://cmake.org/cmake/help/latest/prop_gbl/JOB_POOLS.html), and
[CPython faulthandler](https://docs.python.org/3/library/faulthandler.html).
