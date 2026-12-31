# Host capacity and scheduling

Status: in progress, 2026-10-17. Owner: build, test and landing speed.
Owns HF-27, HF-68, HF-170 and HF-225 with HF-334.

Every machine that runs Molt tooling sizes its own work from what it has.
No tool fixes a worker count.

## Problem

Measured on macOS arm64 (18 CPUs, 128 GiB), 2026-10-17:

- Parallelism is a set of fixed constants that disagree. The proof executor
  runs `executor_max_workers = 4` commands; landing pytest runs on
  `local_pytest_workers = 4`; `tools/resource_pressure.py` assumes 4 Cargo jobs
  and 2 compile slots of 12 GB each; the hash-seed proof runs 3 builds at once;
  `tools/runtime_test_gate_plan.py` defaults to `min(8, cpu_count)` threads.
  About twenty host tools read `os.cpu_count()`, which ignores CPU affinity
  and cgroup quotas. Plan commands that pass `-n auto` get pytest-xdist's
  default, one worker per CPU with no memory bound: on an 8 GB, 8-core M1 that
  is eight workers of up to 1.4 GB each (HF-170) beside their builds.
- There are two schedulers. `tools/proof_executor.py` is a dependency DAG with
  resource classes, cancellation and receipts that record each command's
  duration and peak RSS. Landing gates (`tools/molt_dev.py integrate`) run in
  a second, sequential loop, so their times add up: one landing spent 404 s in
  clippy, 411 s in runtime tests and 190 s in pytest, 1,103 s in all. The
  always gates now run as one executor block (HF-35); the rule, pytest and
  Cargo gates still run in that loop.
- More workers do not shorten a suite whose slowest test is its floor.
  `tests/test_molt_dev.py` and `tests/test_proof_plan.py` take 67 s at
  `-n 4`, 65 s at `-n 8` and 62 s at `-n 12`; one test,
  `test_every_authority_input_mutation_invalidates_receipt`, takes 40 s.

## Prior art

- **Bazel** keeps one local resource model (`--local_resources`, default
  `HOST_CPUS` and a share of `HOST_RAM`). Each action declares a resource set
  (CPU and memory); the scheduler admits actions while the model has room.
  Test `size` sets a default resource set and timeout.
- **Buck2** schedules a DAG against a host resource model and re-estimates
  from observed action costs.
- **[Ninja](https://ninja-build.org/manual.html)** bounds heavy actions with
  pools as well as the global job ceiling; neither permits the other to be
  exceeded. Its generator moves policy decisions ahead of incremental execution.
- **GNU make and Cargo** share CPU across nested tools through the jobserver:
  one token pool, inherited by every child build.
- **[pytest-xdist](https://pytest-xdist.readthedocs.io/en/stable/distribution.html)**
  exposes `pytest_xdist_auto_num_workers` to size `-n auto` from project policy,
  and `--dist worksteal` rebalances
  uneven tests.
- **Rust's `available_parallelism`** honors CPU affinity and Linux cgroup
  quotas; **Python 3.13's `os.process_cpu_count`** honors affinity only.

An independent audit (2026-10-17) found more:

- `molt.dx` read the sysctl `vm.page_inactive_count`, which macOS 26 does not
  have, so every consumer of its probe sized from total memory and ignored
  load; a mock hid it. The guard's Mach `host_statistics64` probe worked.
- No code read a cgroup CPU quota. In a 4-CPU container on a 64-CPU host,
  Python set `RAYON_NUM_THREADS` to 32, the backend daemon opened 4 slots and
  xdist started 64 workers.
- Declared per-unit memory exceeds the measured peaks 4 to 7 times (rustc
  2.35 GB measured against 12 GB declared), and no scheduler reads the peak
  RSS every receipt records.
- `tools/compile_governor.py` has no production caller.

## Design

1. **One capacity authority.** `molt.host_capacity` samples CPUs (affinity,
   then the Linux cgroup CPU quota) and memory (total and live available,
   bounded by the cgroup limit, through the probes `molt.dx` already has). A
   consumer asks for a worker count for a declared unit,
   `workers(cpu=1, memory_bytes=..., headroom_bytes=...)`, never for a fixed
   number. The memory term uses live available memory, so a host already
   loaded by other builds or agents gets fewer workers.
2. **Declared units, not counts.** Configuration names what one unit of work
   needs. `local_pytest_workers` becomes a per-worker memory budget; Cargo jobs
   keep their per-job budget; the proof executor's global ceiling comes from
   the authority. `max_parallel` stays only where commands share mutable
   state (one Cargo target), which is a correctness bound, not capacity.
3. **pytest declares `-n auto`.** Molt's pytest plugin implements
   `pytest_xdist_auto_num_workers` from the authority, so checked-in commands
   stay identical on every machine. Before execution, the proof executor
   divides one CPU budget among concurrent pytest gates and the runner
   resolves each allocation to explicit `-n N`, bounded by its memory slice.
   Standalone invocations continue to use the plugin's auto sizing.
4. **One scheduler.** Landing gates become typed commands (id, argv, resource
   class, timeout) that the proof executor runs, so the pytest run and the
   Cargo gates overlap, a failure cancels the rest, and every landing leaves a
   receipt with each gate's duration and peak RSS.
5. **Longest first.** The executor orders ready commands by their last
   recorded duration, and a test that alone bounds its suite is split so
   workers can share it. Inside one pytest run, a test marked
   `@pytest.mark.long_pole` (measured 10 s or more in a warm `-n 4` run)
   starts before every unmarked test, and xdist's load scheduler sends at
   most two tests at a time (`molt.pytest_capacity_plugin`). This is
   Graham's longest-processing-time rule: a long test that starts last
   otherwise bounds the run, and xdist's default first step of a quarter of
   each worker's share would hand every pole to one worker. Unmarked tests
   keep their collection order, so a worker still sets up each module's
   fixtures once; an explicit `--maxschedchunk` still wins and a serial run
   keeps its order. The marks are declared, not recorded per run: a CI
   runner, a new lane and the proof queue start with empty pytest caches,
   and each must get the same order. On macOS arm64 at `-n 4`, two warm
   runs of the whole CLI suite (8,404 tests) each way, beside other agents'
   load: the busiest worker ran 11.5% and 13.6% more test time than the mean
   worker before, and 1.4% after; wall time over a quarter of the summed test
   time fell from 1.22 and 1.25 to 1.11 and 1.16 (577 s to 467 s wall in the
   first pair). A replay of xdist's scheduler over the measured durations,
   with the final marks, gives the busiest worker 474 s against 529 s in the
   first warm run and 763 s against 934 s in a new lane's cold first run.
6. **One executor CPU budget, per-peer memory slices.** The 2026-11-02
   host-wide jobserver attempt was rejected: leaked allotments and blocked
   I/O defeated its assumptions. The executor instead divides one observed
   CPU budget (every macOS core but the efficiency cores, affinity/quota
   bounded; an M5 Max has 6 Super and 12 Performance cores and no
   efficiency cores, so its budget is 18)
   among its pytest gates. It admits at most that many pytest sessions;
   serial sessions also reserve one CPU. Shares return when commands finish.
   This does not claim to budget other processes on the host. A parent
   divides its memory slice among admitted work, and each runner bounds its
   CPU share by live/sliced memory before passing an explicit worker count.
   Receipts preserve the share, worker count, executed argv, wall time and
   the sole child reaper's CPU observation. See the
   [landing contract](landing_queue.md#executor-owned-landing-budget-and-stall-evidence-hf-623-hf-779-hf-780).

### Landing test resource cohorts

One unfiltered pytest invocation previously inherited every selected owner's
toolchain requirements and the largest worker-memory envelope. In the retained
364427f6e landing, 5,517 tests used three workers under a 20.11 GiB tree cap;
the largest observed worker was 1.50 GiB. The declared 6.25 GiB envelope remains
necessary for its owning family. It must not restrict unrelated test families.
The aggregate Cargo requirement also left a 56.73-second serialized tail.
These observations identify an opportunity, not a demonstrated speedup.

The selection authority uses the existing memory-ownership trie and typed
test declarations. Overlapping requests form indivisible components. Each
component owns the union of its contributors' prerequisites. Independent
components with the same prerequisites share one cohort, which takes their
largest declared memory envelope. Separating every memory value repeated
startup and cleanup without a commensurate wall-time gain in the matched
workload; this coarser grouping trades worker concurrency for fewer starts.
The existing Ninja-pool and pytest-xdist precedents above motivate retaining
resource custody on the work that needs it. Literal targets, explicit
selectors and parameter IDs keep their meaning. Repository-entry spelling
and symlink refusal occur at admission; queries and grouping perform linear
trie work without filesystem access or test collection.

Filtered selectors inherit their rule's prerequisites unless they declare an
explicit `toolchains` list. The canonical local-command projection carries
that resolved list into selection and execution; identical commands union
their owners' requirements. A proven Python-only selector can therefore run
beside its rule's Cargo producer. This metadata does not change the session
ceiling, worker-memory envelope or serialization of actual Cargo writers.
This follows [LLVM lit's named parallelism groups](https://github.com/llvm/llvm-project/blob/main/llvm/utils/lit/lit/run.py):
apply a concurrency restriction to its actual resource users.

The existing executor still bounds pytest sessions and serializes all gates
that can mutate the shared Cargo target. This adds no scheduler or result
cache. Extra interpreter/collection cost, actual parallelism, memory peaks,
case-union equality and matched wall time must qualify the partition before
claiming an improvement. All costs and checks are development-side; emitted
programs are unaffected. Hierarchical CPU allocation, complete evidence reuse
and broader HF-334 release obligations remain separate work.

### Guard delegation

An inherited tree limit is an allocation ceiling, not a new machine. Keep the
host/cgroup total and live availability distinct from the parent's delegated
tree limit in one typed capacity snapshot. Scheduling uses the bounded view;
guard policy uses the raw host facts for the one host reserve and global
margin, then caps its tree by the inherited ceiling. A serial nested guard
does not allocate a new peer share merely by adding another process wrapper.
Applying the root reserve and tree fraction at every nesting level previously
reduced a 9.54 GiB admitted proof tree to a roughly 0.69 GiB optimizer process
limit on a 12 GiB VM, rejecting actual Binaryen work at about 0.8 GiB.

The invariant follows the [Linux cgroup v2 delegation model](https://www.kernel.org/doc/html/latest/admin-guide/cgroup-v2.html#model-of-delegation):
descendants remain inside their ancestor's restriction. Our inference for
serial tooling is that an unchanged allocation remains unchanged across
wrappers. Explicit smaller allocations and live host pressure may tighten it;
nesting depth alone may not. This does not implement the separate peer
allocation and host-wide jobserver work above.

One capacity sample replaces the guard's separate total/available probes.
The snapshot adds a small fixed-size Python value in development tooling; it
removes a repeated host probe and preserves the delegated-limit fact. Guard
exports carry the admitted backend process cap separately from raw availability:
the backend intersects that cap with any explicit availability minus reserve,
and never deducts a reserve from the already admitted cap. Loss of host
telemetry preserves an inherited tree allocation within the hard guard ceiling
and retains the conservative fallback process ceiling; zero available bytes
remain observed pressure. The guest runtime and its memory policy are
unaffected. Known-host nesting, pressure, explicit environment selection, RSS
accounting and scheduler consumers have focused Python coverage. The corrected
Linux/aarch64 Python 3.12 pipeline passes all nine host-boundary/final-TIR/finder
cases and the separate GPU retained-bytes and Falcon package-entry cases with
accepted source custody. The largest observed process tree is 4.14 GiB. These
are scoped correctness and resource observations; the Falcon fixture uses a
stub model. The owning Rust budget/cache controls, other matrix cells and
comparative performance acceptance remain separate obligations.

### Executable-image and lifetime memory

POSIX exit `ru_maxrss` is a process-lifetime high-water mark. On Linux it
survives exec, so a small child can carry a loaded parent's pre-exec image
peak. It is neither current RSS nor an allocation measurement of the new
executable. See [getrusage](https://man7.org/linux/man-pages/man2/getrusage.2.html)
and [Linux exec accounting](https://github.com/torvalds/linux/blob/master/fs/exec.c).
On Linux the guard uses an exit peak only when it exceeds the launcher's
address-space high-water mark. An ambiguous or unavailable peak leaves the
live samples and elapsed CPU accounting intact. The guard labels an attributable
exit peak `process_rusage` and keeps it distinct from a sampled tree peak.
The regression control runs a small and a larger child from the same loaded
parent with sampling disabled. It verifies that the borrowed peak leaves the
small child's success intact and that the larger child's own spike still trips
the cap. HF-334 and V1-07 own the remaining attribution and qualification work.

## Cross-job admission (2026-11-12, HF-623)

Each tool above sizes its workers from the memory free when it starts, so two
suite-sized jobs started near each other each claim the whole machine. On
2026-11-12 two consumer gates (`-n auto`, about 16,000 tests each), two
landings and benchmark builds shared this host: the C6 and HF-833 landings
both ran past `land --fast`'s 90-minute try-run budget (5,490 s), which
cancelled their crate-test gate, and no landing completed until the load was
cut.

Heavy work therefore takes a slot of its class first
(`host_capacity.host_work_slot`, `HostWorkClass`): an exclusive lock in the
install's shared control state (`host_work_dir`, `control_state_dir(...,
"host-work")`). A landing batch takes the integration slot (`heavy.lock`),
after a landing lock it holds from the moment it queues. Development work
shares the development slot (`development.lock`). It covers the consumer
gate's own tests and importers, lane try runs before their budget clocks
start, postsubmit and receipt reruns. The two classes never wait for each other: a lane's checks
never stop the landing queue (2026-11-13: a consumer gate held every landing
for 19 minutes), and a batch never stops a lane's try run (2026-11-14: try
runs waited 17 and 39 minutes for batches). A second job of a class waits and
names the holder instead of sharing the machine. Each lock admits its waiters
in arrival order through a ticket queue beside it (`<lock>.queue/*.ticket`):
a waiter tries the lock only when no live waiter queued earlier. A waiter is
live while it holds its ticket's lock, which the operating system drops when
it dies, so an abandoned ticket never blocks the queue; the first waiter to
find one unlocked removes it. A polling lock alone admitted whoever polled
first: on 2026-11-14 a try run that had waited 21 minutes longer lost the
slot to a newer one. A try run gets a finite head start over other work
(`HostWorkClass.TRY_RUN`): the same adjusted arrival orders each
[resource and build queue](landing_queue.md). Postsubmit and consumer
gates can yield between batches, never mid-gate. On a `guard` host a later try
run cannot pass postsubmit after one minute. On a `cgroup` host a try passes
all waiting development work ([Order](#kernel-held-grants-slice-5)). On
2026-12-07 a landing's try run waited 568 s for postsubmit and two consumer
gates, and one 27-file gate took 562.7 s beside them against 72.5 s in
postsubmit. The operating system releases every lock when its holder dies.

The development class shares by capacity, not by count. A job that declares
its demand (`Demand`: a range of pytest workers and each worker's declared
memory, `--molt-worker-memory-gb`) holds a lease instead of the class
(`<lock>.grants/*.grant`, locked for the body, with its record beside it in
`*.json`: `label`, `workers`, `memory_bytes`). The record is a protocol
between live processes: every checkout of the install shares the host-work
directory, so main's pinned controller during a landing and the consumer
gates of other checkouts read the leases this checkout publishes. Its keys
change only with every reader at once. The budget (`HostBudget`) is this
process's CPUs and physical memory less the reserve; `admit` caps the demand at the budget.
A demand whose least size exceeds the budget can never be admitted. `admit`
raises `NeverFits`, which carries that size and the class. A gate run asks the
same question before its first heavy gate
([Postsubmit mechanics](landing_queue.md#postsubmit-mechanics)). The first
waiter in line takes the class lock for an instant, reads the live leases and
publishes its own when it is admitted, so two admissions never read the same
free capacity. Pytest's `-n` then follows the lease's CPUs
(`allocated_pytest_argv`), and the lease's limit is exported as
`MOLT_HOST_MEMORY_SLICE_BYTES`. The consumer gate asks for one worker per
test file for both sessions and never less than half the host (one file can hold
thousands of tests): two gates of up to 9 files run together on this 18-CPU
host, a 13-file gate holds 13 CPUs, and a 942-file gate asks for all 18 and
waits for the class. Work that declares no
demand (a consumer gate given explicit pytest arguments) waits until no grant is live
and then holds the class lock for its body, as the one slot did. While it waits it
holds its ticket only: a try's next batch may be ahead of it. A dead holder's
grant is unlocked, and the first reader removes it. On 2026-11-15 the one
slot let a 13-file gate hold the class for 69 minutes while 110- and 191-file
gates waited 30-36 minutes per handoff; the same 13-file gate now holds 13 of
18 CPUs. Strict arrival order keeps a large job from starving behind a stream
of small ones (no backfill). On a `cgroup` host that does not hold against
tries: a stream of them can starve a large development job
([Not held by the kernel yet](#kernel-held-grants-slice-5)).

A job with several batches can keep one place (`QueuePlace`). A try keeps it
through its base replay; see
[Farm priority](landing_queue.md#farm-priority). It reserves its next ticket, with
the next batch's demand, before it drops its grant. If a ticket cannot be
written, the job keeps none and stops. An admission reads the grants first and the queue second,
under the class lock, so it always sees one of the two.

Whether a try and development work share a host depends on who holds a job to
its grant ([Kernel-held grants](#kernel-held-grants-slice-5)). On a `cgroup`
host the kernel does. Capacity alone admits there, and a waiting try's room is
kept. On a `guard` host a job's kill limit is all memory free at its admission,
so a second job can grow into what the first one was promised. A try and
development work never share that host, even with CPUs and memory free
(`HostWorkClass.conflicts_with`).

Work the holder starts belongs to the holder's job. The holder exports
`MOLT_HOST_WORK_SLOT_HELD` (the resolved slot directory) for its body, and a
descendant that asks for the same slot is admitted at once; otherwise a
landing's tests that run a consumer gate would wait for their own landing. The
tests that drive a landing or a gate directly (`tests/test_molt_dev.py`,
`tests/tools/test_consumer_gate.py`) take a slot directory of their own. Prior
art: Bazel's single server lock per output base, Cargo's build-directory lock,
GNU make's jobserver, which its sub-makes inherit through the environment.

## Host budget (2026-12-11, HF-1116)

Status: slices 1 (0bf47507d1), 2 (8f38a198ff) and 3 (93d36e6513) landed. The
type's disk part waits for its first producer (slice 6). Slice 5 is built
([Kernel-held grants](#kernel-held-grants-slice-5)). It works on the hosts
whose inventory row says `cgroup`.

### Problem, measured

On 2026-12-11 the integrator read 2,098 gate receipts. 33 were memory
refusals. 6 of them were real catches, from 3 commands. 27 were good runs
refused while the host had at least 4x their peak free. 0 of 13 retries
passed. One refusal: a tree at 1.57 GiB against a 1.50 GiB limit, with
39.5 GiB free on the host. The refusal text, "unsafe memory pressure"
(`tools/proof_plan.py:5656-5657`), reports a tree over its own share, not
host pressure.

Four mechanisms admit work, each from its own live sample (file:line at
1d9b0ee813):

1. **Cargo slots.** `_MAX_CONCURRENT_BUILDS = 2`
   (`src/molt/cli/cargo_execution.py:40`) with flock slots (:571-588).
   Cargo jobs: 2 GiB per job plus 2 GiB headroom
   (`src/molt/cargo_execution_policy.py:711-716`), and `cargo_job_groups_fit`
   (:731). Cargo gate demand uses the command’s recorded CPU use with
   one memory floor for the tree. In farm run `7c4689b9`, gate 38 used
   6,138.036499 child CPU seconds in 787.601 s, a request for 8 CPUs.
   The host-work
   grant (`HostWorkBudget`, `src/molt/host_capacity.py:722`) reads live
   available memory less the reserve at the queue head.
2. **Memory shares and the guard.** The executor gives each command
   `min(demand, available)`, else `available // slots`
   (`tools/proof_executor.py:431-450`), exported as
   `MOLT_HOST_MEMORY_SLICE_BYTES`. The guard caps the tree at
   `min(live global, slice)` (`tools/memory_guard_core/memory_limits.py:208-213`)
   and re-resolves that cap every 0.1 s (`tools/memory_guard.py:2289-2303`).
   The retry `_alone_memory_grant` (`tools/molt_dev_gates.py:1357`) waits up
   to 600 s on live free memory.
3. **Disk admission.** A 25 GiB build floor and a 40 GiB reclaim target
   (`src/molt/disk_capacity.py:37`, :48); a 1 GiB write reserve (:42); a
   4 GiB scratch budget (:51); a 20 % standing floor with 86,400 s idle
   (:1066-1067); kache's cap (`src/molt/custody_layout.py:406-413`) and
   recover point (`src/molt/cargo_execution_policy.py:339`); the farm raises
   the floor to `proof_build_gb` (`tools/trunk_loop.py:3183-3184`).
4. **pytest worker sizing.** `-n auto` takes
   `(min(total, available, slice) - headroom) // unit` workers, with headroom 0
   under a slice (`src/molt/pytest_capacity_plugin.py:172-184`,
   `src/molt/host_capacity.py:284-306`).

Eight collisions:

1. `-n auto` fills the share, and the share is the kill limit
   (`pytest_capacity_plugin.py:178`, `memory_limits.py:213`). A worker one
   byte over its declared unit stops the gate whatever the host has free.
2. Two reclaimers fire at 40 GiB: kache recovery
   (`cargo_execution_policy.py:339`) and the collector wake
   (`disk_capacity.py:404-411`).
3. Three disk floors: 25 GiB, 40 GiB and 20 % of the volume
   (`disk_capacity.py:1066`). On a 1 TB volume the last is about 200 GB.
4. Two functions named `admit_build_capacity` (`disk_capacity.py:656`,
   `tools/disk_guard.py:2842`), each with its own reclaimer.
5. Four memory reserves on one resource: the host reserve
   (`host_capacity.py:255` and again `memory_limits.py:154-163`), the Cargo
   headroom (`cargo_execution_policy.py:712`) and `usable x 0.50`
   (`memory_limits.py:168`).
6. A grant from one sample, a cap from another (`host_capacity.py:735-741`
   against `memory_limits.py:197-213`): memory another job takes after
   admission shrinks a running gate's cap.
7. One Cargo gate counted three ways: 8 GiB in the grant
   (`molt_dev_gates.py:76`), cpus/N jobs (:651), 2 GiB per job
   (`cargo_execution_policy.py:711`).
8. Two waits with no bound: build slots (`cargo_execution.py:587`) and the
   host-work queue (`host_capacity.py:991`).

### Rule

- **One `HostBudget` per host.** CPUs, memory bytes and disk bytes per
  volume, each the total less its reserve. `StorageSettings`
  (`src/molt/storage_settings.py`, storage_authority.md slice 1) is the disk
  part of this budget, not a second authority.
- **Each job declares a `Demand`.** A range of CPUs (`minimum_cpus` to
  `cpus`) and the memory of each; memory scales with the granted CPUs. Disk
  bytes on a named volume join with their first producer (slice 6).
- **One pure `admit(budget, demand, held)`.** It returns a `Lease` or a
  `Refusal`. It reads one live sample of available memory, at admission, on
  every platform, and none after. A refusal carries its numbers: the demand,
  the free budget and the leases that hold the rest.
- **One job state machine.** requested -> admitted -> running -> released.
- **The share admits and sizes; the grant is the limit, fixed for its
  life.** A lease's share (its CPUs and their memory) admits it and sizes its
  workers. Its kill limit is its grant, or a block's grant for the gates
  inside the block. On a `cgroup` host the grant is the larger of the share and
  the job's part of the CPUs. On a `guard` host it is the memory free beside
  the other leases at admission. A
  job or gate over its share is recorded (`share_overrun`), never stopped,
  while its grant holds; the record corrects the declaration. Inside one
  block, when the gates together exceed the grant, the gate furthest over its
  share stops (`BlockMemoryLedger`). The kernel enforces the grant on a
  `cgroup` host (`memory.max`), the guard's poll on a `guard` host.
- **A `guard` host does not arbitrate between jobs.** Each job's grant there
  counts only the shares of the leases held when it was admitted, so two
  concurrent leases' limits can sum past host memory less the reserve: a job
  admitted alone gets all free memory as its limit, and the next gets that
  memory less the first's share. The guard's per-poll live global read
  stops the host from running out: each guard caps its tree at the lesser of
  its grant and the host's live usable memory (`memory_limits.py`, collision
  6), so a tree that grows into memory another job holds is stopped. A tree
  inside a lease's cgroup has no such read.
- **No wait without a bound.** A wait names its holder and its deadline.
- **No decision re-derived from a live sample after admission.** Worker
  count, Cargo jobs and the kill limit come from the lease.

As built (`src/molt/host_capacity.py`; disk joins in slice 6):

```python
class Demand:
    cpus: int
    bytes_per_cpu: int
    minimum_cpus: int | None


class HostBudget:
    cpus: int
    memory_bytes: int | None
    available_bytes: int | None
    enforcement: MemoryEnforcement


class Lease:
    cpus: int
    memory_bytes: int
    limit_bytes: int | None
    holder: str
    work: HostWorkClass | None
    cgroup: str | None
    used_bytes: int
    arrival_ns: int | None


class Refusal:
    demand: Demand
    free_cpus: int
    free_memory_bytes: int | None
    held: tuple[Lease, ...]


def admit(budget, demand, held, *, holder, work, reserved) -> Lease | Refusal: ...
```

### Prior art (recalled, not re-surveyed)

- **Kubernetes requests and limits.** Take: the scheduler admits on
  requests, and the kernel enforces the limit (cgroup). Not taken: limits
  above requests (overcommit) and eviction by live node pressure.
- **Bazel's ResourceManager and local resources.** Take: each action
  declares a resource set, admitted against the host's declared total. Not
  taken: estimates with no enforcement. The current flag spelling
  (`--local_resources=memory=...` replacing `--local_ram_resources`) is
  unverified.
- **Ninja pools and the Make jobserver.** Take: a bounded pool per class,
  and a child inherits its parent's tokens (`MOLT_HOST_WORK_SLOT_HELD`
  already does). Not taken: CPU-only tokens with no memory.
- **Nix `min-free` / `max-free`.** Take: one hysteresis pair for disk, the
  build floor and the reclaim target. Not taken: collection only at build
  start.
- **Slurm and Nomad.** Take: the request is the limit, enforced with
  cgroups (Slurm). Not taken: backfill; arrival order stays (see "Cross-job
  admission"). Nomad's memory oversubscription (`memory_max`) is unverified.

### What it replaces and deletes

Replaced by the budget, the demand and the lease:

- `LOCAL_CARGO_GATE_BYTES`, `CONCURRENT_GATE_BYTES` (as declared demands);
- `_BYTES_PER_CARGO_JOB`, `_CARGO_JOB_MEMORY_HEADROOM`;
- `_MAX_CONCURRENT_BUILDS`;
- the 25 GiB floor, which becomes the disk reserve;
- `DEFAULT_TOTAL_FRACTION_OF_GLOBAL`, `DEFAULT_PROCESS_FRACTION_OF_TOTAL`;
- `MOLT_HOST_MEMORY_SLICE_BYTES` as a re-derived budget; it stays as the
  lease export.

Deleted (slice 1 deleted `_alone_memory_grant`; `host-budget-20261211`
replaced `HostWorkBudget`, `HostWorkDemand`, `HostWorkGrant` and the guard's
copy of the memory reserve):

- the build-slot locks (`cargo_execution.py:553-588`);
- `memory_bounded_cargo_jobs`, `cargo_job_groups_fit`;
- the adaptive per-poll budget in `memory_limits.py` (about 300 lines);
- one of the two `admit_build_capacity`;
- the executor's live `available // slots`.

### Slices, in order

1. **Memory share split** (landed, 0bf47507d1, +221/-78):
   the share admits and sizes, the block grant is the kill limit, an overrun
   is a `share_overrun` record, the block ledger stops the gate furthest over
   its share.
2. **Its unmigrated paths** (landed, 8f38a198ff): the CI executor
   (`proof_plan.py`) and the consumer gate export their grant, not the share,
   as the tree limit, and the repository sentinel takes a lease's limit.
   Nested guards pass on the limit they enforce, so they need no change, and
   `_run_serial_gate` exports no share.
3. **Typed `StorageSettings`** (landed, 93d36e6513, +320/-220, no behavior
   change).
4. **Its second commit** (about 250 lines): one `admit_build_capacity`; the
   requirement-6 budget, with kache's cap and recover point derived and
   recover above the floor by the headroom; profiles from one TOML table.
5. **CPU slots, Cargo jobs and `memory.max` from the lease**
   ([Kernel-held grants](#kernel-held-grants-slice-5)).
6. **Disk demand per build** (about 200 lines): a build's declared output
   bytes are its demand; the per-launch floor becomes a reservation.
7. **Delete the build-slot locks and the two unbounded waits** (about 150
   lines removed).

### Kernel-held grants (slice 5)

Built 2026-12-30 (`src/molt/lease_cgroup.py`, `src/molt/host_capacity.py`). On
a `cgroup` host it replaces the rule that a try and development work never
share a host.

**How large is a grant?** Admission can sum grants only if a grant is less
than the whole host. A grant was all the memory free at admission. A lone job
then left nothing, and a second job waited. The owner chose the last row of the
table on 2026-12-30.

I read the farm receipts of 25 to 30 December 2026: 2,366 Linux commands with
a peak, 2,101 of them passed. The peak is the guard's sum of RSS, which counts
a shared page once per process. The kernel charges it once.

| Grant | Effect |
|---|---|
| All free memory (a `guard` host) | No good run stops. No second job enters. |
| The declared share | 79 passing commands were over their share. The largest ratio was 14 (14.4 GiB against 1 GiB), the largest peak 51.2 GiB against 8 GiB. The guard's sum says that each would stop. |
| The larger of the share and the job's part of the CPUs (a `cgroup` host) | A job with 6 of the 12 CPUs of `molt-linux` gets half its budget, about 37 GiB, also when it is alone. 3 of 1,423 passing commands there peaked above 37 GiB. |

Only a direct plan cell can ask for all CPUs there, and alone it keeps the whole
host. Each batch of a landing executor (`precheck`, `exec` and `measurement`
runs of selected gates) asks for half of the CPUs at most
(`farm_worker_limit`), also with `-n 12` or a Cargo tree. Its limit is thus the
larger of its declared share and about 37 GiB. A batch of a landing try on
`molt-linux` may ask for 7 CPUs (`batch_cpus`, owner 2026-12-30), about 43 GiB. The recorded peak of an earlier
passing run raises that share. A gate that needs more and has no such record
stops, and its replay stops too: a replay never asks for more than the grant
before it.

The grant is `max(share, budget * cpus / host cpus)`, capped by what
the held grants leave. It adds no constant. Leased CPUs never sum past the
host, so the proportional parts never do. A share above its part shrinks the
next job or makes it wait. 46 of the 79 commands are differentials, and 41 of
those declared one 8 GiB Cargo tree. Their declaration is wrong, and
`share_overrun` already names it.

**What a lease owns.** One cgroup, from admission to release. The worker's unit
starts with `Delegate=memory`. The worker moves itself to the leaf `worker` and
makes one child cgroup per lease, because one unit holds many leases in turn
and a limit on the unit would also stop the worker. Each gate gets a leaf
inside the lease's cgroup, and its launcher enters the leaf before `exec`, so
every descendant is inside. The lease writes `memory.max` once, before its
first gate. Release writes `cgroup.kill` and removes the directory. Until then
the gate leaves stay, because a later gate of the lease can use a build daemon
that an earlier one started. If the
worker dies, `KillMode=control-group` ends the unit and systemd removes the
tree. The grant file and the cgroup have the same end.

**What the kernel does at the limit.** It first reclaims clean page cache,
which `memory.current` counts. It stops a job only when anonymous and shared
memory do not fit. `memory.oom.group=1` on the gate's leaf makes it stop that
gate whole. The other gates of the block and the other jobs run on. The unit
needs `OOMPolicy=continue`, or systemd stops the whole unit for one gate.
The worker reads `oom_kill` in the leaf's `memory.events` and `memory.peak`,
and reports the memory stop that the guard reports today. The single replay
with the whole class (landing_queue.md, HF-1602) then applies. No new status exists.

The kernel counts `oom_kill` for a host that runs out too. So the worker calls
it a memory stop only if the lease's own `memory.events` counts an `oom`.

**A direct plan command.** It has no landing executor. Its receipt writer
(`proof_plan.py`) runs in the leaf `writer` of the lease, with no
`memory.oom.group`. Each guard that the writer starts gives its command a gate
beside that leaf (`command_gate`). The kernel stops the command, and the
writer and the guard live on. The receipt then names the memory stop of that
command, as it does on a `guard` host. The rest is also the same: the
executor's global stop ends the run as infrastructure, later cells do not run,
and the worker's log names them. An older candidate brings its own guard, which
makes no gate. Its command runs in `writer`, where the kernel stops the largest
process alone, and the receipt can report a test failure. So the worker reads
the lease's own count after each cell. A memory stop there ends the run as
infrastructure, keeps the receipt, and logs the peak.

**What the slice does not set.**

- `memory.high`. It slows a job instead of stopping it. A slow build then
  looks like a timeout.
- `cpu.max` and `AllowedCPUs`. The lease sizes pytest workers and Cargo jobs.
  The kernel's equal shares divide the CPUs when a job starts too many threads.

`memory.swap.max=0` is needed with `memory.max`: with swap, a job over its
grant swaps and slows its neighbours. The owner approved it on 2026-12-30.

**Admission.** `admit` subtracts the grants of the held leases, not their
shares. The published grant record gains `limit_bytes`. The live sample alone
cannot see a held grant that is not used yet, so admission also subtracts, for
each held lease, the part of its grant that it does not use. Memory that no
job owns is then counted too. The used part is `memory.current` less clean file
cache and reclaimable slab: the live sample already counts those as free. A
grant without a cgroup on a `cgroup` host comes from an older controller or a
run by hand. Nothing holds that job, so it counts as the whole budget.

**Order.** A try's demand comes first. A development job that is ahead in the
queue enters only if the full demand of each waiting try still fits beside
it. Each ticket therefore carries its class and full demand. A development
job behind a try waits, as today: there is no backfill.

Beside development work a try gets its full demand or it waits. A lease holds
for a whole batch, and the try's run budget pays for the batch. If a try took
what development work left, 1 free CPU could size a batch that asked for 6. The
wait is bounded: no development work enters while the try waits, and each lease
that is held ends. Alone, or beside another try, a try still starts smaller.
"Full" is its CPUs and its whole grant, counted against the grants that are
held. Memory that no lease owns can still lower the grant a little, as it does
for a job alone. Otherwise two jobs of half the host would never fit: the live
host is always somewhat smaller than its budget.

A try has times with neither a ticket nor a lease: before its first batch and
between its runs. A locked file in `development.places` keeps its room then.
The try's worker writes it, and `FarmHold` writes it between two runs. It is
there before the executor forms its batches, so it states the bound of every
batch (`widest_batch`), which placement computes. A place
counts only while its try has no ticket and no lease.

Two rules stop a try and other work from waiting for each other. A try passes
tickets of work that leaves it room (`try_passes`). And a try takes its place
only while a worker slot is free, and other work never takes the last free slot
from a living try. Otherwise work in every slot could wait for the room of a
try that waits for a slot. The full reservation does not replace the slot rule.
It keeps CPUs and memory, not slots, and it makes work in a slot wait more often.

**What goes on a `cgroup` host.** The class rule goes from `admit`, the worker
slot and `placement_score`. `FarmDemand.needs_admission` keeps it: it only asks
whether a run must pass admission at all. `FarmHold` holds the try's place, not
the precheck lock, or the try would still keep development work out. The guard's
live global read (collision 6) goes for a tree inside a lease's cgroup.

**One authority for the grant.** On a `guard` host the guard's poll stops a tree
at the grant, and `BlockMemoryLedger` picks the gate that is furthest over its
share. On a `cgroup` host only the kernel stops at the grant. The guard's sum of
RSS counts a shared page once for each process, so the guard would stop trees
that the kernel lets run. There the guard samples, records each peak and each
`share_overrun`, and reports the kernel's stop. The kernel stops the largest
process and its whole gate. That gate is not always the one furthest over its
share, so a sibling that kept its share can be the one that stops.

Inside a lease the guard still ends a command at its timeout, at its silence
bound or when it is cancelled, and it closes what the command left. It also
keeps each memory limit that is not the grant: a limit that a command declares
for its own child, and the guard's hard limit of 112 GiB. It does not guard the
host's reserve there. Admission keeps it, because the grants never sum past the
budget. The executor's repository sentinel, which reads the live host, does not
run beside a gate in a cgroup.

**Platforms.** The inventory states `memory_enforcement = "cgroup"` or
`"guard"` for each host. Worker preflight checks it once and refuses a host
that differs. It reads the unit's `DelegateControllers` and `OOMPolicy`. Then
it runs one small tree over a 16 MiB lease, which the kernel must stop.
Nothing falls back while a job runs. A `guard` host keeps today's
class rule and live read. macOS and Windows are `guard`. `molt-linux` has the
memory controller delegated to the user manager (observed 2026-12-30).

The inventory refuses `cgroup` for a host that takes `landing` or `postsubmit`
(`CustodyRefused`). Those runs hold no lease, so nothing would hold them to a
grant and no admission would count them. `molt-gate` takes both and stays
`guard`. Two things come first there. A landing batch and the read-only checks
of a post-submit run must take a lease with a cgroup. Then one read of
`cgroup.controllers` on that guest must show `memory`.

Sources: the kernel's
[cgroup v2 guide](https://www.kernel.org/doc/html/latest/admin-guide/cgroup-v2.html)
and systemd's
[resource control](https://www.freedesktop.org/software/systemd/man/latest/systemd.resource-control.html).
I recalled both and did not read them again. Preflight checks what the build
takes from them, on each run.

**Not held by the kernel yet.**

- A landing batch, which holds the integration slot and no lease, and the
  read-only checks of a post-submit run, which take no lease. The inventory
  refuses `cgroup` for a host that takes either.
- CPU, beyond the kernel's equal shares, and disk.
- The wait of development work behind tries. Tries go first, whatever their
  arrival, and each living try keeps room for its full demand. One try ends
  within its two bounds, 5,400 s of run and 10,800 s of wait. A stream of tries
  has no bound. A direct cell that needs all 12 CPUs can then wait until the
  service limit of 12 hours (`ORPHANED_RUN_AGE`, the unit's `RuntimeMaxSec`)
  ends its run. No shorter bound exists. The wait line, every 60 s, and the
  run's phase record name each waiting try, its arrival and its CPUs.
- The two Molt build slots of the host (`_MAX_CONCURRENT_BUILDS`,
  `src/molt/cli/cargo_execution.py`). The class rule kept development builds
  away from a try. Now two development gates can hold both slots, and a try's
  gate waits for one inside its lease. The try's 5,400 s run budget and the
  gate's own timeout pay for that wait. It is no deadlock: the holder has its
  lease and goes on. The rule that takes a try's wait for the host out of its
  run budget does not cover it. `TryRunClock` counts time as wait only while
  the whole run waits, and the run's executor reports that. Here one `molt
  build` inside one gate waits, and the other gates of the block run on.
  Slice 7 removes the cost: a lease already bounds each build, so the slots go.

### Open, not measured, and decided against

- Open: the consumer gate records no `share_overrun`. It writes no command
  record, and its guarded run returns no peak; recording one means carrying
  the peak through `process_guard` (about 50 lines).
- Not measured: the cost of recording peak trees on every new peak (slice 1
  records them; land only under a few percent of the guard's poll); the
  peak per worker of the 3 commands with real catches.
- Decided against: passes that yield to a newer main (they starve; see
  `docs/ops/INTEGRATION.md`, queue postsubmit); a tunable kill margin over
  the share (a knob that hides a wrong declaration).

## Farm placement and admission

On 12 December 2026, 00:00–03:30 UTC, the Lima cohort completed 64 runs
(18.29 per hour including failures). From launcher acknowledgement to slot
acquisition the 52 shared-target exec arrivals with receipts averaged 85.09 s.
Nine mixed landings averaged 113.70 s and four collectors averaged 43.23 s.
The one target-free exec spent 56.81 s reaching a slot and 0.75 s executing.
Those intervals include worker preflight. During a five-minute placement
trial on 7b602401d2 (03:58–04:03 UTC) three additional target-free runs
completed with both numbered locks held at admission, 36 per hour in that
short window. Two exec jobs averaged 6.35 s to admission, a pytest
measurement took 4.54 s. The first two finished before either numbered
slot opened. The old policy would have waited at least 195 and 89 s for a
slot on that timeline. The cohorts have different mixes and observation
windows. Do not extrapolate a whole-farm speedup. The records cannot separate warm
and cold builds. The inventory has two active numbered slots per Linux host.
Historical lock files for retired slots are collector inputs only.

The controller selects the execution OS before proof selection. It places
the resulting gates together to preserve dependencies and exact-source
custody. Each gate's declared Cargo effect survives the wire unchanged.
An unclassified Cargo write keeps the full build budget. A cohort takes
the union of effects. The executor's per-gate demand sizes pytest from
its worker request and applies the Cargo memory floor where required.

For each eligible host take one concurrent SSH observation of CPU count,
one-minute load, available memory, filesystem free bytes, numbered flocks
and live queue tickets. Read the existing locked grants in that same
round trip. Apply the host budget's admission rule to the largest minimum
request beside those leases, even if the holders have yet to reach their
peaks. On Lima subtract committed growth reservations
and this run's request from the backing capacity through BuildVolume.
A shared writer publishes its purpose, process ID and open descriptor
under its existing slot lock. Accept the hint only while that descriptor
still names this locked file. A prior controller can otherwise leave an
exec label under a postsubmit lock, observed on Lima in run 3d6c4ceb.
An absent or stale binding counts as an unknown holder.
Exclude any host from worker proofs, measurements and worker-initiated
reclaim while a held slot reports postsubmit or an unknown owner. Current
inventory governs new placements only. A prior controller placed postsubmit
f483730e on Lima before the new inventory restricted that purpose to WSL.
During the overlap with a worker build, six controller tests hit the disk
floor at 23.57 GB free. They passed together after that build released its
target. A target-free postsubmit
uses a distinct shared service lock so the same probe can see it without
consuming a numbered slot. Ignore unlocked contents.
A spare slot beside a landing or precheck does not reserve disk. On
12 December WSL admitted a worker beside landing 4d84215b. At 26.29 GB
the landing could no longer admit the supervisor build. The same sixteen
cases passed with headroom. Landing 810e31e5 later reached 25.34 GB in
changed crates. For a worker proof or measurement subtract its declared
growth from guest free space and preserve the standing build minimum for
the next landing child. Record the signed margin even on refusal. A
target-free run pays scratch and a command-free collector can still run.
This protects observed holders. It cannot guarantee a running build stays
inside its estimate or predict a later arrival.

Exclude a build destination below the guest build floor before ranking.
If only a protected host has room, wait for its holder. If all guests
are below the floor, report the shortfalls immediately. The separate
command-free collector can reclaim space. On 15 December 2026 an occupied
peer caused a judge replay to select a guest with 16,315,867,136 bytes
free against 26,843,545,600 required. Admission rejected it before compilation.

Choose the lexicographic minimum in this order.

1. No guest or backing deficit at the requested floor. Among hosts that
   clear it, prefer one that can still clear it after using the run's scratch
   allowance. For target-free gates the floor itself is that allowance.
   This ranks hosts without adding a refusal threshold. Lima b95c8829
   started at 27,826,110,464 bytes free and a nested Cargo check stopped
   at 26,790,682,624. The queued peer had 38,231,179,264 free. Record
   each margin so a wait for the peer can be distinguished from a refusal.
2. For a landing try with a base replay, room for both arms once every
   holder is gone: two numbered slots and twice the largest one-worker
   phase inside the host's memory budget. A holder's claim ends. This
   shortfall does not, and it puts two arms one after the other in one
   budget. On 2026-12-30 landing 201 asked 18 GiB per arm. The idle 25 GB
   guest outranked the 101 GB guest that two worker runs held, and the
   candidate alone used the 5,400 s there. A share whose two arms fit both
   hosts still takes the free one. The try waits at its executor outside its
   run budget, for at most 10,800 s
   ([Wait and run](landing_queue.md#wait-and-run)). A worker run declares
   no end, so that bound is what ends the wait.
3. A CPU and enough memory for the largest one-worker phase beside existing
   grants and the host reserve.
4. An available target without a writer queue, then a free integration lock
   for publication, then fewer queued and held writers. Only the live
   flock establishes occupancy. A precheck shares development capacity
   at try-run priority. Precheck `8d6e2c1b` held the integration lock
   ahead of landing `3880a713` for over 600 seconds.
5. Lower maximum of projected CPU and memory shares, then lower CPU share,
   then inventory name in lexical order. Use thousandths of usable capacity.
   CPU adds the requested workers to the greater of load and live grants.
   Memory adds the minimum request to the greater of occupied and committed
   bytes. Both use the same leases as admission.

On 12 December the CPU-only tie break chose the idle 24-CPU guest for a
shared build. It completed 14 groups before the 600 s try-run budget expired.
One 30 GiB reader request had 15,096,453,120 bytes available. A one-worker
minimum can fit while parallel phases lose most of their workers. Rank the
limiting resource even between two otherwise idle hosts. This is a placement
estimate. The actual grant and the original deadline remain authoritative.

**Numbered writers and Lima backing (2026-12-15).** The guest checks
its reserve when taking a slot. The old eight-run disk delta and the
per-slot growth files have gone. The backing check protects a different
resource, the physical volume under the sparse VM. The same numbered
locks bound the number of concurrent writers for placement and admission.
Charge the largest simultaneous set of declared writes, including the
candidate. Prove membership from the existing run identity, device,
VM, lock directory, worker count and gate effects. Charge isolated,
target-free and unverified holds separately. A hold still ends only at
terminal publication. This interim estimate does not bound retained
products or provision the images. Storage authority owns that cutover.

At 6ac7efe9, 11 numbered requests each reserved 21,474,836,480 bytes
against 2 slots. Replaying those records changes an isolated request
from 284,541,583,360 to 91,268,055,040 bytes with the reserve included.
A numbered request needs 69,793,218,560 bytes. The independent guest
capacity check remains in force.

A local build shares a lock with Lima admission only when it uses the
same backing device. On the Mac the Vertigo target now has a different
device from the Lima image. On a shared device the queue names a live
holder each minute and rechecks under the lock. This is part of a try's one
wait: its clock ends it at 10,800 s and the receipt names the holder. A client
without a clock waits as long. A queue batch holds the integration lock and
waits at most 3,600 s ([Parallel tries](landing_queue.md#parallel-tries)).

**Direct proof cells (2026-12-15).** At 19:29:51 Lima had both numbered
locks held. Only 0ab292ca held a development grant (1 CPU, 8,589,934,592
bytes). The other service, be9ac85b, had reached 17,671,389,184 bytes
of cgroup memory and asked for 10 TIR workers at 8 GiB each. The grant
reader had no evidence of that demand. All four scheduled farm commands
have zero dependencies. The instruction cells use the Cargo tree demand.
The two TIR cells declare memory per compiler. Admission uses the same
demand calculation as a landing and passes the granted worker count
to the executor and differential scheduler, including explicit jobs.
An unmeasured child can exceed its share up to the existing tree limit.
No filesystem quota or CPU isolation follows from a lease.

| State | Transition and independent evidence |
|---|---|
| Queued | Projected finish orders one queue for numbered writers, Linux comparisons and competing products, including private and target-free work. An unlocked ticket has no claimant. Command-free collection can still reclaim space while the queue waits. |
| Worker admission | Linux checks the projected minimum against live grants and the requested class against occupied slots before taking a numbered lock. It publishes the descriptor-bound class under the development lock. A refusal leaves no numbered slot held. Integration takes its own lock first. |
| Writer admitted | A numbered lock grants a build workspace through service stop. A private or target-free comparison holds the shared precheck lock. Products without a numbered target hold the run lock. Workers check conflicting service locks and numbered slots under the development lock, closing the gap between grants. They can run with every numbered target occupied by compatible work. |
| Resource wait | A direct cell requests development capacity. A landing delegates the request to its batch executor. Neither charges the other path. |
| Running | The OS holds the grant lock. Its adjacent record names the holder and share. The child receives the grant. |
| Child ended | The parent releases its grant when the executor returns. The next reader removes an unlocked grant after a crash. |
| Service stopped | The service closes its descriptors. The controller collects a terminal result or reports missing evidence. A free slot never proves a pass. |

Placement accounts for incompatible slot holders even before the first batch grant. A precheck can choose another eligible host before binding the pair. The worker and then its executor write the current phase and the holder it waits for to `try-phase.json`. The service observation reads that record, never a log.

A probe is advisory. The worker holds the service lifetime lock through
descendant closure, rechecks actual capacity and acquires live CPU and memory
leases for development work. Standalone static checks share that budget.
A concurrent lock winner may change who waits. Never move a run after
launch. The run record names the candidates, refusals, resource observations,
score and selected host. The worker log gives actual acquisition and slot.
An unreachable pool fails with the reasons before staging. The controller
never retries an already dispatched command on the workstation.

See [queue ordering](landing_queue.md#farm-priority) and
[storage ownership](storage_authority.md#disposable-builders).

## Storage

A macOS landing gate with shared Cargo access binds its resolved guard
state root before launch. The queue's existing scratch policy then allocates
the session beside that root. Pytest keeps its temporary directories under
the lease, including a host compiler build started by a fixture. Explicit
scratch selections retain their own admission checks. Gates without a
shared writer keep the ordinary scratch preference.

On 12 December the local portability gate of 746efc0a37 admitted an
external target with 799 GB free. Its nested Cargo guard refused the
temporary directory on the internal APFS pool reserved by post-submit.
Binding the same marker root moved the scratch lease onto the external
pool and the nested admission succeeded during the same reservation.
The macOS cell still runs locally. Cargo keeps the lock on every actual
output and temporary volume until its descendants close.

Capacity includes where state lives. The frontend's source record store
(`toolchain_source_records/<schema digest>/records.sqlite`) sits under the artifact
root, which on the primary Mac is an external USB volume: 285 MB holding
50,315 records of 5 compiler generations, interleaved. A keyed lookup costs
2.26 ms cold and 0.034 ms warm, and discovery for `import scipy.ndimage` reads
1,086 records, so a cold page cache adds seconds to every cold build and far
more under suite load (that test took 43 s alone and 295 s in its suite).

Small, hot metadata belongs on the fastest local volume with room for it, and
bulk artifacts (Cargo targets, linked outputs) on the large one. The canonical
source-record authority instead uses one shared four-kind
SQLite table whose row recency and global byte/age budget own retention; compiler
generation remains read provenance. Short metadata snapshots release the WAL
before eviction work; see
[the record contract](../spec/areas/compiler/SIMPLE_IR_JSON_SCHEMA.md). The
previous per-generation-file proposal is retired: retained scan-key replays
under HF-285 do not establish a persistent-storage bottleneck. Frontend
operations and live observations own connections; a weak identity registry
releases abandoned roots rather than retaining a connection per historical
root. Volume choice still requires measurement per machine.

[SQLite WAL checkpointing](https://sqlite.org/wal.html#checkpointing) requires
readers to release their snapshots before the WAL can reset. Maintenance uses
short page snapshots and the existing inventory count as a finite observation
budget; synchronous NORMAL and automatic checkpointing remain enabled.

## Migration

1. The capacity authority. Done: `molt.host_capacity` owns the CPU count
   (affinity, then the tightest cgroup quota, as Rust does) and the one memory
   probe (Linux meminfo bounded by the cgroup, the Mach VM counters on macOS,
   `GlobalMemoryStatusEx` on Windows); the probes in `molt.dx` and the guard
   are deleted, and every sizing read of `os.cpu_count()` uses it. The guard
   measures the unit: each sample sums the RSS under each xdist worker (found
   from the current-test records the workers publish), and every receipt
   carries `worker_peaks`, the largest worker subtree and the tests with the
   largest peaks. `molt.pytest_capacity_plugin` resolves `-n auto`; every
   plan command that runs xdist declares `pytest_worker_memory_gb` (its argv
   projects it as `--molt-worker-memory-gb`), its measured worker peak times
   1.25 (the guard samples about every 2 s and can miss a short peak), rounded
   up to a quarter GiB. Measured units on macOS
   arm64 run from 0.22 GiB to 4.94 GiB, so no single default fits. The proof
   executor divides the memory beyond the reserve by the maximum simultaneous
   commands allowed by the selected resource classes and the executor ceiling,
   then exports each share as the slice its `-n auto` sizes within. A serialized
   Cargo-only cohort receives one share regardless of its command count. This
   static upper bound takes linear work in the selected commands and resource
   policies; dependency ordering can leave some shares idle. This bound is our
   inference from the already enforced pool/global limits, not a claim that
   Ninja implements these memory slices. It does not claim
   elastic reallocation or a host-wide jobserver. A slice already holds the
   reserve, so nothing inside subtracts it again. One typed memory snapshot owns
   both the live readings and reserve decision.
   Landing cohorts use `-n auto` with the largest envelope owned by their
   selected test paths or nodes. One prefix index derives those envelopes from
   the existing command argv; directories include descendant envelopes, and
   uncovered targets retain the shared ad hoc default. Selectors keep their
   file envelope until a narrower measurement exists. Index construction and
   lookup take work proportional to the declared and requested path/node
   components, with no filesystem scan or pytest collection. The plugin and
   projection share the default in the lightweight capacity authority; parsing
   policy does not import pytest. A bounded macOS arm64 observation over 161
   commands and 827 index nodes measures a 3.85 ms median construction and
   0.30 ms warmed selection for 33 gates; the first cold selection takes
   15.63 ms including pattern compilation. Python-traced peak index allocation
   is 186,330 bytes. This is accepted development-side metadata cost for
   preserving declared allocations, not an emitted-program cost or a general
   wall-clock performance claim. CI no longer exports a runner-wide worker
   count. On the 7 GB macOS runner the
   suites with units above 1.1 GiB now run one worker; their CI budgets at
   one worker are unverified.
2. Split the tests that alone bound a suite's wall time.
3. Landing gates through the proof executor, with declared timeouts and
   resource classes, longest first; the first step of the
   [landing queue](landing_queue.md). The always gates run as one block
   in the `repository-policy` class, bounded by `executor_max_workers` and
   one GiB per gate from this authority, and leave a receipt. Done
   (2026-10-22): the read-only checks run first, so a failing check stops
   every build before it starts. The Cargo and pytest gates then share one
   executor block: every pytest session is admitted in `python-tests`, at
   most two at once, each sizing `-n auto` within the exported memory slice;
   other Cargo gates run in `compiler-build-resource`; and every gate that
   may build with Cargo, a pytest session included, waits for the previous
   one in declared order, because they share one target. A pytest session
   that does not build overlaps the Cargo gates instead of waiting for them.
   Declared timeouts and longest-first order remain.
4. The host-wide jobserver.
5. Qualify the canonical shared source-record lifetime and retention costs;
   measure volume placement before changing it.
6. The same authority on each machine of the Tailscale farm, so a remote cell
   sizes itself on its host.

Target semantics are out of scope: a compiled program's `os.cpu_count()`
reports the machine it runs on, as CPython does.

### Fresh worker processes

Compiler, source-audit, environment-audit and differential worker pools share
`molt.compiler_process.worker_context`. It explicitly selects `spawn` before
starting work. No pool forks the calling compiler's heap or locks, and every
new pool receives the current parent environment. This follows
[CPython's process-context guidance](https://docs.python.org/3.12/library/multiprocessing.html#contexts-and-start-methods)
while deliberately retaining spawn on POSIX: a reused forkserver keeps the
server's original environment, which is stale when an embedded compiler changes
cache, source, session or toolchain selections between invocations. Rebuilding
that ambient-state protocol would add another authority. Spawn starts each
interpreter independently; its startup cost must be measured against the
inherited-heap amplification it removes. The policy adds no guest work.
Differential stop
state comes from the selected context, and orphan detection observes the
creating parent's sentinel rather than the server's OS PID. Explicit fork
ownership tests retain their separate semantics.

The compiler's fast exit joins the already-loaded spawn resource tracker after
thread and atexit callbacks have joined workers and released queues. This
executes the ownership work in
[CPython's tracker destructor](https://github.com/python/cpython/blob/v3.12.15/Lib/multiprocessing/resource_tracker.py#L73-L112),
which heap-free exit otherwise skips;
[multiprocessing's atexit callback](https://github.com/python/cpython/blob/v3.12.15/Lib/multiprocessing/util.py#L312-L354)
joins registered workers but does not join this helper. The canonical spawn
lane borrows only the parent's tracker descriptor in workers; CPython's own
stop operation leaves that borrowed owner intact. This is not a custody claim
for arbitrary raw-fork callers, whose tracker state differs across CPython
versions. Forkserver is not a compiler producer, and the descriptor sharer is
a daemon thread with different finalization semantics; neither gains another
cleanup path here.

Commands without a tracker perform one loaded-module lookup, without importing
multiprocessing or starting a process. Commands with an owned tracker close
its existing pipe and join it once; this preserves fast heap reclamation and
eliminates reliance on a guard terminating the surviving helper. The kernel
wait oracle checks retirement before root exit, while real spawned workers
check that their borrowed descriptor and parent helper remain usable. These
are compiler/development costs only; emitted binaries have no Python tracker.
