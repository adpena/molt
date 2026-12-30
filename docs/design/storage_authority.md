# Molt storage authority (HF-582)

`molt.custody_layout.StorageClass` is the closed state identity. Its exhaustive
`storage_rule` owns default volume assignment, producer and retention. `molt.dx`
resolves `StorageLocation`, and `storage_path` projects its path. The existing
checkout-state table is a projection of these rules, not a second inventory.
`molt.disk_capacity` remains the admission boundary, `molt.checkout_state`
owns lifetime locks and last-use records, and `tools/molt_dev.py storage` is
the operator entrypoint. Source custody and toolchain custody do not change
when a capacity-selected output volume changes.

## Placement and retention

| State | Placement | Lifetime |
| --- | --- | --- |
| Cargo outputs, product store | Existing DX target and product selectors | Existing build-output retention and 25 GiB admission floor |
| Native proof-supervisor store | Artifact root `proof-supervisor/<implementation-source-key>` | Thirty days since last use; existing checkout-state lifetime locks protect provisioning and readers |
| Compile cache | Artifact root `.molt_cache`; unbound SDK user-cache selection has checkout custody | Existing entry locks and last-use byte/age budget |
| Hot state (HF-942) | `~/.molt/hot-state/<artifact-root key>`, or `<volume>/Molt/hot-state/<key>` on a dedicated build volume, named by the artifact root's `hot-state.v1.json` and bound only when home is another volume; mirrors the artifact root's relative paths | Build and scratch admission within the configured mirror require the record's `reserve_bytes` of raw free space (default 50 GiB, which protects a shared home volume; a dedicated build volume states its own). The record's byte budget (140 GiB, owner 2026-11-29) covers every byte below the root: checkout Cargo targets, Python environments, the kache store, locks and records. The daily pass (`disk_guard.collect`) measures the root and frees the excess on the hot volume by the existing eligibility and age order; the compile-cache retention also trims its hot entries. |
| uv, pip, Ruff, kache caches | Artifact root provider directories | Provider protocols; never unlink uv internals |
| Development environments | Artifact root existing checkout-addressed layout | Existing shared-use locks and last-use policy |
| Browser/Edgebox package environments | Existing checkout-provisioning paths | Lock-file producer admission, shared use through child closure, last-use budget |
| Controller source and environment | Artifact root `molt-state/controllers/<repository>/<tree-key>` | Current plus three recent versions; older versions idle a day, exclusive source-use lock required |
| Landing sandbox | Artifact root `worktrees/landing-sandbox-<repository>` | Queue owns its worktree; runner and integration locks fence migration |
| Lane payload | Artifact root `evidence/lanes/<repository>/<checkout>/<task>` | Durable; checkout keeps coordination/report/index |
| Gate receipts and streams | Artifact root `evidence/integration/<repository>` | Durable; archival compaction retains an index |
| Coordination | Existing checkout `logs/agents` and Git control records | Durable, small records; no age-based evidence deletion |
| Scratch/temp | Existing per-checkout run scratch root | Existing last-use/shared-use protocol for regenerable scratch |
| Provisioned executable toolchains | Canonical `MOLT_TARGET_ROOT`: the repository's custody (a linked worktree's main checkout, `custody_layout.repository_custody_root`), never the volume that holds the worktree | Current pinned versions and live users stay; attested old versions retire by last use |
| Guard/pytest run control | Existing artifact-root temp control namespaces | Durable diagnostics under existing guard custody |
| Benchmark reports | Artifact root `bench/results` | Durable; source baselines remain source inputs |
| Backend sockets | Existing short host socket selector when required by OS path limits | Existing daemon liveness; no payload-cache exception |
| User installation | Existing selected installation root | User owned; never automatic deletion |
| External provider homes | User home defaults; existing Cargo/rustup and npm configuration selects actual paths | Provider owns configuration, payload and collection; inventory reports sizes |
| Replaced controller, Git sandbox, family sandbox, receipt and lane layouts | Their original named coordinates | Last use plus native/lifetime/queue locks; archive signal before retiring raw storage or Git registration |
| Replaced Molt user cache and host temp | Original user-cache selector and explicitly inventoried host temp | Thirty days for old cache, six hours for old temp, with a two-hour minimum grace; lossless archive and index before raw retirement |

The existing daily collector admits auxiliary retention under its own lock;
compile-cache retention keeps its existing provider cadence. No second
scheduler or admission stamp is introduced. Toolchain providers publish owner
and use records only after exact validation, and hold the same external
lifetime locks during download, extraction, publication and read use.
Controller preparations receive their producer record before extraction.
Unpublished stages use the same source-use lock, and never displace recent
complete versions in retention. Unknown stages remain for reconciliation.
Shared locks cover use, including read-only use, through child closure.
Retirement takes the matching exclusive lock and rechecks the use record.
Fresh provider cache roots receive provenance at their creation boundary;
existing unrecognized payload is never adopted. Owner disappearance is not the
only retirement trigger. Missing or malformed
provenance does not authorize adoption as disposable state. Byte budgets are
soft while current versions, recent users or locks protect data; tools report
residual storage instead of violating liveness.

Eligible regenerable state is physically deleted under its existing exclusive
retirement custody. Cleanup does not rename it into another retention queue or
move it into Finder Trash. Its last-use window and live-reader checks still
apply; there is no additional seven-day delay after those checks admit deletion.
The existing daily collector and pressure pass share this policy. Pressure
collection includes the historical `retired/` backlog and checks actual free
space after each deletion against the configured target. Payload-size estimates
do not establish reclaimed capacity, and deletion does not require an extra
recursive size census. If eligible roots leave the selected volume below
the target, the same pressure pass returns already-free SQLite source-record
pages in bounded batches. It uses the existing cache and namespace locks,
checks actual free space after each checkpoint, and stops at the target,
deadline or first lock contention. Live cache records remain reusable.

Historical retirement records have a strict reader, with no current writer.
An explicit bounded, resumable backlog pass uses the same typed ownership,
guard, lock and identity checks as automatic collection:

```sh
python tools/disk_guard.py --root "$MOLT_EXT_ROOT" --reclaim-retired --dry-run --json
python tools/disk_guard.py --root "$MOLT_EXT_ROOT" --reclaim-retired --apply --json
```

Preview is the default; `--max-roots` and `--budget-seconds` bound a pass between
deletions. A deletion already admitted, or a required historical activity walk,
can finish after that deadline. Applied passes retain the existing rotation
cursor so unknown or busy entries do not prevent later eligible roots from being
examined. Unproven records, durable evidence and live state remain reported and
protected. Integration evidence keeps its own named retention policy.

The canonical deletion primitive checks fresh native mount information before
unsealing or recursively deleting a directory. A mounted root or descendant,
including a same-device Linux bind mount, or an uncertain inspection refuses
deletion without changing the tree. File and symlink leaves retain their existing
semantics. This adds a mount-table query rather than another payload walk or
process; it is an admission fence, not a lease against a privileged actor changing
the mount namespace afterward. Linux uses `mountinfo`, macOS uses `getfsstat64`
and descriptor-derived path spellings, and Windows uses Python's volume APIs.

Evidence compaction creates a gzip tar archive without following links,
hashes each regular payload from the archive against its source, publishes the
durable external manifest and checkout index, then removes the represented
source payload. Small selected coordination/report files remain. Interruption
can retain duplicate bytes, but every removed payload has a recovery index.
Later compactions point to their previous external manifest, so the recovery
chain keeps earlier archives discoverable. Historical soft retirements of
evidence no longer expire into hard deletion. Retired guard markers also keep
every record; moving them out of the active namespace bounds active-reader
cost without deleting history or scanning it on each retirement.
Generic cleanup preserves evidence, unrecognized provider caches and selected
user installations; an extra path cannot escape its declared build outputs.
Evidence compaction admits each task and the referencing registries
together. Lock stripes have finite cardinality. A task and a registry can
therefore need the same exclusive lock. One retirement plan validates
every logical owner and acquires each physical stripe once. A live reader
still blocks publication. The daily collector holds the union for one
bounded task inventory and publication and rechecks raw writes before
the move (HF-702).

Explicit checkout retirement holds registry/package leases, refuses live
coordination and guarded source, verifies an archive when ignored/WIP payload
exists, and publishes a recovery index in the surviving common Git directory.
Raw source stays until Git removal succeeds. No test applies a migration to
the running repository.
Coordination lifetime locks for a linked checkout live in the surviving family
root, or its common Git directory for an isolated checkout, rather than
creating state inside a checkout being removed. Package
environments use the same checkout-state lock namespace and descriptor handoff
as Python environments.

The volume assignments are artifact, checkout custody, user home and historical host temp. Checkout custody
retains the existing executable-toolchain, user-installation and short host
socket selectors; moving outputs never silently reassigns those owners.
Existing build-output age/pressure policies keep their own execution mechanism;
an absent byte limit is explicit, rather than an unenforced invented budget.
Controllers and the single queue sandbox use version/lifetime limits rather
than an invented byte cap. kache owns its store (`<artifact root>/.kache`,
placed through `default_paths.hot_path` independently of Cargo target placement) and evicts it to the `kache` storage rule's cap; it never
cleans or rewrites a Cargo target (`checkout_state` and `disk_guard` stay the
retention owners). Its daemon socket lives in the store, so a store path whose
socket exceeds the Unix limit refuses before Cargo starts.

## Native proof-supervisor decision (HF-651)

`proof-supervisor` is a checkout-state storage class. Its source key names the
implementation checkout, never the admitted guest source, result directory or
payload's Cargo environment. DX consumes the parent's captured artifact root;
the existing no-overlap and native path-budget checks still apply. The store
contains Cargo bootstrap output, tool-identity probes, the immutable executable
CAS and provisioning state. Historical execution evidence keeps its own CAS
copy and does not depend on this regenerable store.

The existing `cargo-target` class selects user/compiler build outputs through
Cargo target and session selectors; `toolchains` selects pinned installed tools
in repository custody. Neither describes source-owned control-plane bootstrap
state on the selected artifact volume. A separate class preserves those
boundaries instead of redirecting a guest's outputs or changing toolchain
custody. Its key is the existing DX checkout component, so it reuses the
checkout-state owner, shared-use, last-use and exclusive-retirement protocol
and daily collector, with no second retention registry or guard exception.
The execution owner retains the store through generation copying and tool
probes; provisioning and generation reads also retain it independently.
Preexisting stores without bound producer provenance remain protected. The
former 24-hex private namespace is no longer produced or consumed; this change
does not authorize deleting its contents. Warm provisioning reuses no-follow
metadata in the existing CAS materializer instead of restating directory
existence and type through separate filesystem calls; directory publication
still fsyncs every new entry and its parent.

## Toolchain volume decision

The 2026-10-29 slot-06 measurement found both external Samsung SSDs negotiated
at 480 Mb/s. A 191,343,864-byte Clang 22.1.8 executable took 5.83 s to copy.
The first `--version` invocation took 36 ms on root and 1.27 s on the data
volume. Nine interleaved warm object compilations had medians of 23.1 ms
and 23.2 ms. This is a first-execution observation after copying and warm
steady-state evidence, not a controlled cold-cache benchmark. Keep executable
toolchains on root on this host; repeat the decision after fixing the link.
The raw commands, results and hardware report belong in lane evidence.

## Migration and operations

`storage migrate --dry-run` inventories only the old Molt producers. Applying
the reviewed plan is an integrator action, separate from deploying new path
selectors. It never enumerates other projects, Codex worktrees, VM disks or
snapshots. A locked landing stays. Unregistered temp/cache preimages require
custody reconciliation; names alone do not prove they are safe to retire.
Each replaced layout has its own `ReplacedStorageClass` in the same closed
storage enumeration. Migration consumes those typed source selectors; it has
no second table of former locations. A standalone clone's former sandbox stays
outside the source checkout, just as the original producer placed it. Selecting
a replaced coordinate grants no new write custody. Daily maintenance uses
the migration inventory and last-use policy for repository-owned preimages.
`storage trim` runs regenerable-state retention. When current selections
or recent use protect every recorded root in a class, their byte counts are
left unset. Unproven roots still report their observed size. Historical
user-cache and host-temp preimages require an explicit `storage migrate` scope.
An arbitrary SDK or test checkout cannot adopt an account's global history.
Old temp names select signal for preservation, not disposable data. Full
recursive metadata observes payload reads and writes. Held native locks,
guards, sockets and recent use retain the source. Raw bytes
are collected only after lossless archive verification. Source indices remain
durable in surviving Git custody, allowing even empty legacy temp directories
to leave the host temp namespace. Empty directories are not mistaken for
already-indexed evidence. Native daemon fixture `moltd-*` paths share this
legacy class; unknown producer prefixes and links are reported and retained.
Custom historical temp roots must be supplied explicitly.

A superseded registered queue sandbox must be detached, clean of source changes,
idle for a day, and free of runner/integration and lifetime locks. Its complete
signal is archived and indexed in surviving Git custody before Git releases the
worktree registration. The complete tree must still match the archived snapshot
before removal; new or changed signal preserves the source. Dirty, locked, branch-holding and unregistered sources
stay. The existing relocation primitive still supports selected clean worktree
moves, including verified cross-volume publication; superseded registration
retirement is a distinct operation. Controller environments regenerate at their
selected location, since moving a venv would leave absolute script paths stale.

The integrator's `MOVED.txt` protocol is accepted as an existing transfer: its
single destination must be the named artifact-volume lane directory and every
listed payload must exist. Planning reports `already-moved` and preserves that
index. Missing destinations or listed entries remain unknown/protected; no
fallback destination is invented.

Lane handoff and retirement archive unknown ignored signal into the canonical
lane payload class using `task_artifacts_dir`. The archive is independently
verified before raw removal. Source recovery indices move into common Git
storage alongside a batch index, so even an ignored file whose JSON sidecar
would be untracked leaves a clean slot. Git can name an ignored child and its
whole directory; the harvest reduces these to disjoint maximal roots. Unknown
signal no longer blocks a handoff merely because no producer can regenerate it.
An ignored symlink is archived as its namespace entry through the same
compactor, without following or adopting the target. Ordinary owned-root
compaction retains its stricter no-link boundary. Replaced-layout pointers
remain protected preimages; they never grant collection custody over a provider.
Live or malformed lock custody still requires reconciliation.

The autouse owning-test check observes actual Python file mutations against
typed claims, including code bypassing `storage_path`; an unknown artifact-root
sibling fails. `ty` exhaustiveness rejects an added state identity without its
policy. Typed selectors admit deliberate per-call overrides, and a caught
violation still fails the enclosing check. This is a Python development check,
not an OS sandbox for external
native tools or emitted user programs.

Landing gates receive `RunContext.canonical_env`, including `UV_CACHE_DIR`,
`MOLT_CACHE`, provider caches and scratch `TMPDIR`/`TMP`/`TEMP`. Temp selection
replaces an inherited system-temp value. Pytest's early bootstrap uses the same
scratch selection, materializes its owned root, and updates `tempfile.tempdir`
even if a preceding import cached the host default. This applies to xdist
workers without changing product-store fixture scope. Their interpreter
and bytecode policy still come from the existing gate/image owner.
Actual gate preparation materializes the admitted environment snapshot after
capacity checks, including provider provenance, without reselecting its image
or roots. A dry run and a capacity refusal do not create output directories.
Local proofs, consumer gates and landings default to the same persistent
checkout target on the bound artifact volume. Dependent gates see earlier build outputs at
that same path after the read-only checks and throughout the campaign. An
explicit Cargo target wins. Interactive DX builds follow the same rule.
The SDK and DX use the same memoized user-state selector; no second cache
default lives in the inventory. Installation home keeps its original user
custody rather than following a new binding for regenerable cache.

### Backend compilation artifacts

The backend writer owns the entire `backend-tir-v1/` budget (HF-1340).
The loaded backend image names a per-binary namespace (HF-976). Shared
producers such as the Cranelift stencil store key their namespaces on their
producer contract. Both draw on the same limits in
`src/molt/backend_cache_layout.json`, 4,096 MiB of artifact envelopes and
65,536 entries by default. `MOLT_BACKEND_TIR_CACHE_DISK_MB` and
`MOLT_BACKEND_TIR_CACHE_MAX_ENTRIES` override the respective limits. The
entry limit also bounds the number of namespace rows, including empty ones.
Filesystem allocation, control files and quarantine evidence are separate
from the envelope byte count. The scheduled Python pruner skips this root.

The writer records a namespace in `ledger.json` under `.ledger.lock` before
`molt-artifact-publish` publishes its functions directory, managed tag and
`.trim.lock` together. A consumer takes a shared trim lock and verifies
the tag while holding a shared root lock. It holds that lease until
close or revocation. Last use lives in the ledger. Activation renews it
at most hourly and a new reservation records use.

On namespace insertion the writer retires unheld namespaces idle for more
than 24 hours. Under pressure it tries the least recently used first,
skipping any whose trim lock it cannot take exclusively. It records the
eviction before renaming the directory aside and removing it. The next
locked update finishes interrupted evictions. Only ledger initialization
lists the root, to retire directly owned, tagged pre-ledger namespaces.
A held preimage with unknown usage blocks new grants until it retires.
Explicit caches retain their caller's tag, limits and trim policy.
Top-level historical directories remain outside this authority.

Before staging a payload, a writer reserves room for the envelope and one
entry. It batches requests in grants of up to 64 MiB and 4,096 entries,
shrinking them to available room or reserving a larger single envelope.
Only a new publication spends the grant. Close or revocation returns unused
quota. An interrupted writer's outstanding grant remains charged to its
namespace until retirement. When no eligible victim remains, the write
returns a diagnostic. That consumer retains the refusal until close and
keeps no rejected payload. Existing resident hits still require a clean
quarantine check. A conflicting publication poisons the key for the
lifetime of that namespace. A smaller reader leaves a larger incumbent
intact on a miss.

## Upstream decisions reused

* [Cargo's 1.78 development report](https://blog.rust-lang.org/inside-rust/2024/03/26/this-development-cycle-in-cargo-1.78/)
  records stabilization of last-use tracking. Cargo's
  [GC implementation](https://doc.rust-lang.org/stable/nightly-rustc/cargo/workspace/gc/index.html)
  and [cache configuration](https://doc.rust-lang.org/cargo/reference/config.html#cache)
  separate use tracking, deletion eligibility and `cache.auto-clean-frequency`.
  Tracking began in 1.78; automatic cleanup/configuration did not all stabilize
  in that release. Molt reuses last use and a bounded collection cadence.
* [Go's build cache](https://go.dev/src/cmd/go/internal/cache/cache.go) coarsens
  read-use timestamp updates and trims periodically. Molt retains its existing
  one-hour stamps and two-hour grace; old creation time alone is not last use.
* [Bazel disk-cache GC](https://bazel.build/remote/caching#disk-cache)
  combines disk-cache size and age limits. Molt budgets regenerable payload
  while keeping current/live roots; durable evidence has no deletion budget.
* [uv cache safety and pruning](https://docs.astral.sh/uv/concepts/cache/#clearing-the-cache)
  require provider-owned pruning. Molt invokes `uv cache prune` and reports a
  remaining over-budget cache instead of manipulating uv's internal objects.

Failed guard scratch payloads are regenerable (HF-694). Closure and exact
payload identity, not a successful exit, grant retirement. The existing
newest-first policy keeps at most three failed payloads and 2 GiB; excess is
deleted directly after last use. A dead guard follows the same path without
archival. The retired guard marker's `temporary_artifacts` outcome and the
landing's existing bounded stream tails carry the failure result; deleting a
scratch generation does not delete the landing receipt. No tool reads a
retained payload. A failed deletion keeps the payload retained and indexed,
records its attempt count with a bounded error sample, and is retried by at
most three guard exits, then
reported as an error until explicit cleanup retries it. Errors in the
shared root, `pending/` and `removing/` namespaces are diagnostic whether
raised or returned, and cannot change that child's exit or become
infrastructure failure. A run whose own index the shared namespace refuses
deletes its payload at once. Current-run custody failures remain failures.

The removed inline compactor traversed, compressed, reread and hashed the whole
scratch tree before a failed guard could exit, then wrote an unbounded file
manifest that its 16 MiB reader could refuse forever. No such archive or source
recovery index is produced now. Explicit dry-run/apply collection in
`molt.temporary_artifacts` resolves old indexed archives and the old
producer's two archive block reasons under the same custody and retention
rules, outside guard exit. A legacy block is a retained failure only after its
terminal receipt, payload identity and allocation receipt verify; evidence in
the record decides, not the owner's schema. Cleanup uses the bounded source
index for coordinates without reading or copying archive content. Unknown
coordinates stay protected and are reported. Every other unindexed block is
held and listed with its bytes, never deleted. The
`scratch-evidence` storage class remains for the distinct legacy-temp
migration producer; it is not guard scratch.

Recovery-index names are reserved durable control coordinates. Collectors skip
them, and the compactor refuses to treat an index itself as raw payload.
After verification and publication, represented source subtrees use the
canonical sealed-tree deletion boundary; directory seals may be opened within
exclusive custody, while external link targets and file modes stay unchanged.
An unavailable archive defers the soft raw-evidence budget and preserves its
signal without invalidating a command whose process closure is established.

## Shared-provider decision (integrator, 2026-10-29)

`external-provider` is one closed typed storage class: default volume is the
user's home, owner is the native provider, and retention is
`ExternalProviderRetention`. Cargo home, rustup home and npm cache are its
members. Cargo/rustup retain their existing canonical selectors. npm resolves
its own configuration through an offline `npm config get cache` probe, including
npmrc and environment precedence. An unavailable provider, failed configuration
probe or incomplete size observation is reported as unknown, without inventing
a path. Member sizes are observations, not Molt-reclaimable bytes.

Molt never redirects, migrates, adopts or prunes shared provider homes. They
contain compiler inputs, credentials, configuration and installed commands used
by other projects; redirecting them would change input and tool custody.
Observing the class also grants no Python storage-write claim over the user's
home. This decision closes the ownership enumeration, without asserting a
finite Molt-enforced byte or age budget for provider state.

[Cargo home](https://doc.rust-lang.org/cargo/guide/cargo-home.html) documents
configuration, credentials and installed commands alongside cached dependencies.
The current [Cargo cache policy](https://doc.rust-lang.org/cargo/reference/config.html#cache)
tracks last use and normally checks daily on build/fetch commands. Downloaded
cache data expires after three unused months; locally regenerable data after
one month. Deletion is disabled with `--offline`/`--frozen`, and provider/user
configuration can disable automatic collection. These rules cover Cargo's
global dependency cache, not installed commands, credentials or build outputs.

[npm's cache contract](https://docs.npmjs.com/cli/v11/commands/npm-cache/)
states that `npm cache verify` checks index/data integrity and collects unneeded
data. npm does not automatically remove unused cache data by age, so no such
bound is claimed; provider/user invocation owns collection. The
[rustup installation contract](https://rust-lang.github.io/rustup/installation/index.html)
separately owns installed toolchains and configuration under `RUSTUP_HOME`.
Toolchain removal is the provider/user's
[`rustup toolchain uninstall`](https://rust-lang.github.io/rustup/examples.html) action;
Cargo's cache GC is not a rustup toolchain collector.

Failed scratch uses the same typed lifecycle as successful scratch: terminal
publication, retiring, retained, reclaiming and reclaimed, with blocked state
reserved for interrupted or invalid custody. Archive availability grants no
state transition. Reclamation still refuses identity drift and crash residue.

## Compile cache: keys on recorded reads, immutable records (2026-11-20)

Private frontend keys and payloads, including installed stdlib initializer
records, share one JSON byte codec over Python's UTF-8/surrogatepass strings.
An adjacent pair of surrogate code points stays distinct from one astral
code point in cache keys, decoded facts and whole-graph result digests.
The store still addresses opaque byte extents. Public manifests keep their
strict UTF-8 interchange contract.

Measured problem (2026-11-19, macOS arm64, data volume): the shared source-record
store held 139.7 GiB of live rows plus a 59.9 GB WAL against the 30 GiB
compile-cache budget: 4,582,015 import-scan, 85,551 module-lowering, 19,516
intrinsic-facts and 19,066 module-analysis rows. Pruning backs off on
`SQLITE_BUSY`, and with lanes running continuously the store is always busy, so
the budget never wins. Checkpoints starve because some reader always holds a
snapshot, so the WAL never resets ([SQLite WAL: checkpoint
starvation](https://www.sqlite.org/wal.html#avoiding_excessively_large_wal_files)).
In one oracle cache, 6,754 import-scan rows held 1,734 distinct results, and 53%
of payload bytes copied the key's namespace premise.

**Writer bound (2026-12-15, HF-1113).** On Lima, the 50 GiB source-record
directory held compilation results. Each body selection and lowering context
can give one module a different key. A new sample found 17,959 module
lowerings across six frontend generations. The two largest generations
held 4,048,002,061 and 2,974,308,195 payload bytes. Allow 8 GiB including
indexes under the compile-cache budget. Every SQLite publisher shares one
transaction for immediate and queued puts. It reuses pages in least-recently
used order and rolls back eviction on a failed publication. SQLite enforces
[the page limit](https://sqlite.org/pragma.html#pragma_max_page_count).
Lima run 467e779c found an older file with 2,639,860 pages of 4,096
bytes and zero free pages. An 8 GiB limit alone refused every put there.
At each write, reapply the ceiling under the writer lock. While oversized,
use the same eviction order to release space, return at most one batch
of pages with [incremental vacuum](https://sqlite.org/pragma.html#pragma_incremental_vacuum),
and decline this cache write. A reader can finish on its old snapshot.
Once the file fits, the next write proceeds under the configured limit.
In a 16,859,136-byte probe 33 writes yielded to reclamation. The next
put succeeded and the file closed at 8,388,608 bytes.

[Checkpoint starvation](https://sqlite.org/wal.html#avoiding_excessively_large_wal_files)
also affects renewals. At 64 MiB plus at most one bounded publication,
a pinned WAL stops cache writes until checkpoint can reclaim it. Readers
continue. In a 12 MiB probe, 300 × 256 KiB puts kept the newest 43 records
in 11,341,824 database bytes. A held snapshot stopped publication at
67,357,912 WAL bytes. Releasing it allowed the next put at 32,992 WAL
bytes. Retire this SQLite policy with its last two producers in slice 3.

Design, in three slices that land separately:

1. A query's key holds exactly what it reads. The import scan reads its premise
   only through the binding policy and the `__all__` check, so
   `_BINDING_POLICY_FIELDS` (`python_namespace_graph`) drives both the policy and
   the scan view; a premise field stays out of the key until the policy reads
   it. HF-926's read log already cuts off a rescan whose answers hold
   (rustc red/green, Salsa backdating). Rows do not copy their key.
2. Records become immutable content-addressed files (temp file plus rename)
   with a small action index from key to result hash (Go `GOCACHE`, Bazel
   AC/CAS). Readers take no lock and open no database; publication is
   idempotent; equal results share one file. Retention touches a hit at most
   hourly and unlinks by age and size at background I/O priority, so deletion
   never waits for a reader and the budget holds.
3. Module lowering replaces hand-scoped inputs (`_ScopedLoweringInputs`) with
   recorded reads and publishes its payloads in immutable storage. The stdlib
   intrinsic-facts reader and writer in `molt.cli.module_graph_cache` also use
   SQLite. Move both of those operations together, preserving the source and
   producer identity, the read size bound and consumer validation before
   renewal. Retire the SQLite writer and its maintenance paths after both
   record kinds have migrated. Existing shared namespaces retain their
   lifetime-lease retirement protocol.

Slice 1 result (interleaved discovery A/B against 207478f220, fresh cache per
run, 2 runs): `import asyncio` import-scan bytes fell from 56.29 MB to 25.07 MB
(-55%), `import unittest` from 52.48 MB to 28.51 MB (-46%); rows (6,265 and
6,596) and distinct results (3,170 and 2,224) did not change; graph and scan
authority dumps were byte-identical in every cold, warm and one-module-edit
phase. Warm discovery CPU fell from 14.1/17.3 s to 10.6/9.2 s (asyncio) and
from 10.9/9.9 s to 7.1/9.1 s (unittest); cold CPU stayed within run spread.
The first 100 programs of `tests/differential/basic` (native, one cold and one
warm run per side, not interleaved) kept the same 98 passes and the same two
failures with identical Molt output; cold wall time was 1,947 s on main and
1,583 s with the change, warm 879 s and 652 s. A whole `molt build` of the
asyncio program did not change measurably (one run each): cold 450/440 s wall, steady no-change 0.41 s, one-module edit
96/102 s. Two costs remain for slices 2 and 3: the first no-change rebuild
after a cold build takes 31-35 s, and a one-line edit of a user module 96-102 s.

Slice 2 (`molt.cli.frontend_record_files`) stores immutable results under
`frontend_records/v1/blobs` and action indexes under `frontend_records/v1/index`.
A frontend operation packs up to 4 MiB of distinct results into a blob, then
publishes the sorted `.idx2` index atomically. Each index row supplies the
result hash and its extent. An HF-926 alias points to the same extent. Readers
continue to admit the original standalone `.idx` rows. A reader orders files
by publication time and seeks for the requested key, reading at most two rows
per step. It checks the requested extent against its result hash, then checks
the exact input identity. An unresolved lookup refreshes the index inventory
when the directory generation changes. Repeated lookups in a fragmented
generation build one bounded sorted route from a 32-bit key prefix to its
candidate index ordinals. Only fully verified immutable indices can establish
this route. A collision keeps the ordinary exact-key seek and extent
verification. The existing retention sweep compacts more than 64 index files.
An admitted result renews its blob's mtime at most hourly.
This retains the other members of that bounded blob during the same window.
Eviction lists each blob and index under the compile-cache budget and sweeps
at background disk priority (`setiopolicy_np` throttle, `ioprio_set` idle class,
`THREAD_MODE_BACKGROUND_BEGIN`). The SQLite table's `CHECK` admits only
`intrinsic-facts` and `module-lowering`; the schema change moves it to a new
namespace, so the old store, with its millions of import-scan rows, retires
through the existing superseded-namespace path.

Why index files and not one action file per key: HF-F267 moved these records
from one JSON file each into SQLite because 10,937 file reads cost 1.03 s
against 0.40 s. Warm reads of 6,955 real asyncio import-scan payloads (78 MB,
loaded host) cost 3.9-5.3 us each from bare SQLite, 19-25 us from one file per
key, 39-52 us from an action file plus a blob, and 14.3 us from a loaded index
plus one blob `os.read`; the store's real keyed read was 24 us (HF-F267).

Slice 2 result (interleaved discovery A/B against 132ef07f42, fresh cache, 2
runs): `import asyncio` stored 21.37 MB in 3,168 blobs and 2 index files against
25.09 MB in 6,259 rows; `import unittest` 20.80 MB in 2,220 blobs against
28.55 MB in 6,585 rows (aliases and equal results share blobs). Warm and
one-edit discovery CPU stayed within run spread (asyncio warm 11.0/9.4 s on main,
10.7/9.4 s with the change); graph and authority dumps were byte-identical in
every phase.

On 2026-11-21 the shared index had 1.71 million rows across nine files. A
three-file application requested 133 distinct addresses. Bounded reads
returned identical digests to a full parse in 14–18 ms versus 1.73–1.83 s in
the isolated lookup comparison, with about 25 MiB versus 1.1 GiB peak RSS.
Two interleaved native dev edits per variant used the same cache, code, target
and output. The only switched component was the index reader. Import discovery
fell from 1.36–1.39 s to 121–125 ms. The full diagnosed build fell from
3.12–3.34 s to 1.84–1.86 s. Each build lowered one changed module, reused eight,
and produced stdout identical to managed CPython 3.12.16. This is a local
macOS arm64 result. [Git's pack index](https://git-scm.com/docs/gitformat-pack)
uses the same ordered-search principle over fixed-width IDs.

Prior art: rustc incremental queries (dep graph, red/green), Salsa (tracked
reads, revisions, backdating), Zig incremental compilation (InternPool,
fine-grained dependencies), Swift's request evaluator, Buck2 DICE, Go
`GOCACHE` (action ID to output ID, content-addressed files, hourly mtime),
Bazel AC plus CAS, uv's content-addressed store with clonefile/hardlink,
ccache and the Nix store.

## Hot state and capacity (HF-942, 2026-11-20)

Measured: the external data volume was 96% full (81-92 GiB free of 1.8 TiB),
about 900 ops/s at saturation, a 100-byte read plus a one-line append took
17.8 ms (median) and up to 0.53 s, and creating a lock in the compile cache's
lock directory took 76.7 ms (median, 157k entries). Every regenerable class
had `max_bytes: null`, so nothing reacted to bytes or free space.

1. Locks: the publication, compile and checkout-state families name one of
   4,096 stripes (`default_paths.lock_stripe`) instead of one file per key,
   so the directories stay bounded. No path takes two keys of one family at
   once, so a stripe can only serialize two holders. The daily cache
   retention and `storage trim` unlink a retired per-key file only while
   holding it exclusively, after a day idle, and only if the name still names
   the held inode. A lane on an older commit can still name a per-key lock in
   the transition; checkout-state retirement also requires the root's last
   use to be old, so the lock is a second fence there, not the only one.
2. Placement: `default_paths.hot_state` reads one record in the artifact root
   (`storage migrate` writes it when home is another volume). Lock
   directories, the file-digest store and the frontend record files resolve
   below it under their artifact-relative paths (`hot_path`), so placement
   changes a prefix and never a name. The development write check
   (`dx.storage_write_check`) admits each artifact claim at the same relative
   path below the hot root. Without a record (tests, plain clones,
   one volume) nothing moves. Guard scratch (`tmp/gs/v2`: each guarded run's
   receipts and its TMPDIR lease target) moves the same way
   (`temporary_artifacts.scratch_root`). A guarded no-op's finalization took
   a median 20.9 ms (p90 55.6, max 89.9) on the data volume and 9.4 ms (p90
   11.5, max 12.4) on the internal disk, 25 interleaved pairs under live gate
   load. With default guard scratch, a measured shortfall against the hot
   reserve selects the artifact scratch namespace on a separate volume if
   that volume passes scratch admission. Selection precedes allocation and
   holds for the lease's lifetime. Explicit `MOLT_SCRATCH_STORAGE` roots and
   queue-issued state-root sibling scratch keep their placement. Each
   namespace retains at most 3 failed generations and 2 GiB.
   `storage trim` uses the guard's terminal sweep on both managed roots.
   The integrator owns the Python build environments' placement.
   The bound artifact volume holds the checkout target for all callers.
   A full molt-runtime dev-fast restore took 8.9–11.6 s internally and
   73.8–200.1 s on the data volume. Local proofs choose the bound artifact
   root before child creation, including gates with indirect Cargo users.
   Proof scratch follows that target so isolated fixture builds use the
   same volume. Explicit scratch, targets and farm workspaces retain their
   placement. Admission charges reservations separately on each actual output device. Private caches
   share the host's volume lock directory. A scratch directory on a different device cannot move a build's charge.
   Managed retirement and
   orphan-daemon cleanup see the checkout's targets on both volumes, including
   any previously placed sessions. Live stamps touch only the selected target,
   its enclosing checkout target when pinned, and its control. The disk guard
   governs a root's hot mirror with the
   root (`reclaim_roots`). A target's toolchain partitions
   (`.molt-toolchains/<digest>`, one per external-input identity) other than
   its newest retire after 7 idle days under the target's exclusive lock.
   Under the standing volume free-space floor, or a measured admission
   shortfall (`ensure_free` discovers partitions too), every unlocked
   partition but the newest retires with no idle window of its own; the
   guard's 15-minute rail still applies (HF-1047:
   successive compiler identities wrote two 9 GB partitions within an hour,
   and a refused gate costs more than one rebuild). It refreshes partition activity and volume pressure
   under that lock before removal. Partition and quarantine planning share one
   Cargo target inventory and reuse partition activity for candidate ordering.
   Slot-07's target held 9 partitions, 22.9
   GiB of its 32.0 GiB. The product store (97.1 GiB) stays on the data volume
   until it has a byte bound on the hot volume.
3. Capacity: every Molt volume keeps 20% free (`storage_settings.HOST_STORAGE.standing_free_fraction`).
   Below it, checkout state (the disk guard's daily GC, reason
   `free-space-floor`) and the regenerable classes `storage trim` sizes give up
   entries a day idle by last use, rechecked after each removal; the day keeps
   a volume shared with other data from making every lane rebuild cold. The
   disk guard's absolute headroom stays the emergency trigger. Admission of
   build and scratch output within the configured hot mirror requires 50 GiB
   of raw free space. Cargo resolves the artifact binding from its working
   directory, including direct builds without an exported artifact root.
   Guard scratch carries its selected artifact root from placement into
   admission, using one binding lookup. A rejection carries its typed
   `CapacityRoots`; `DiskCapacityError.shortfall()` names the one Molt-owned
   root (hot mirror or artifact root) under which every rejection measured
   low, as a `CapacityShortfall` (HF-1047). Before a managed gate starts, a
   shortfall on either volume invokes one pressure pass through
   `disk_guard.reclaim_shortfall`. The admission boundary measures the
   selected outputs again and starts the gates only when they pass. Explicit
   external destinations are admitted as selected. `volumes_under_pressure`
   measures the bound hot mirror against its raw reserve and the artifact
   root against the build floor, independently. Each pressure pass retires
   eligible state on its measured device and checks live guard custody across
   the whole family. After result publication, either volume below its floor
   can wake the existing detached worker for pressure only, which reclaims
   each pressured volume through the same entry. Daily maintenance and pressure-only
   passes share a lock, and pressure attempts have a 15-minute cooldown
   without advancing the daily stamp.
   Already admitted writers can continue allocating. The compile-cache cap
   covers its own entries. Lane start only reports a volume below its
   floor (one statfs): a synchronous trim there stalled lane starts. Checkout
   state carries no byte budget because sizing it walks hundreds of GB (the
   `target/checkouts` census did not finish in 10 minutes); the floor is its
   cheap capacity control.
   Bound on the integrator's host 2026-11-21 while lanes built. The same
   probe build went from 23.3-35.9 s warm to 26.2 s once cold, then 10.2-11.0 s
   warm (backend_prepare 13.2 -> 5.6 s, link 4.6 -> 1.0 s).
4. Admission: differential and Cargo job counts scale by
   `20 ms / measured latency` of a 100-byte read plus a one-line append in the
   run's temporary directory (`resource_pressure.disk_admitted_jobs`).

**Dedicated build volume (owner 2026-11-30).** Time Machine keeps hourly local
snapshots of every volume it backs up, and a snapshot pins each block a build
rewrites or deletes. With hot state on the home data volume, build churn
became permanent until the backup finished: internal free space fell from
48.5 GiB to 24 GiB in about four hours of builds during the first backup since
2026-04-03, and hot admission then refused every gate, so Cargo targets and
guard scratch fell back to the artifact sparsebundle (small-file latency
25.9 ms against 0.10 ms internal). Hot state therefore lives on its own APFS
volume in the internal container (`MoltHot`, 150 GB quota), excluded from Time
Machine as a volume, so no local snapshot covers it and deleted build state
frees its blocks at once. The quota bounds Molt's share of the container; the
record's `reserve_bytes` (10 GiB there) replaces the shared-home floor, which
would waste a third of a dedicated volume. `storage rebind --home <volume>
--reserve-gb N` writes the record; consumers repopulate the new root from their
own sources (kache restores, Cargo builds, Python environments re-provision,
since a copied environment carries stale absolute paths), and the former root
is reported for retirement once idle. Every reserve consumer (build and scratch
admission, the pressure trigger, compile-cache retention and the disk guard)
reads the record, not the constant.

## Artifact-level retirement and typed storage settings (owner direction, 2026-11-30)

Owner direction: automatic retirement happens at the build-artifact level;
the storage settings are streamlined, standardized and typed.

**Findings (2026-11-30).**

- Retirement works per location, not per artifact. About twelve paths retire
  state, each with its own policy:
  - `disk_guard` `gc`, `ensure_free` and `retire_environments`;
  - `cache_eviction`;
  - `uv_environment.retire_unused`;
  - `molt_dev_storage` `trim`, `retire_idle_controllers` and `retire_regenerable`;
  - `build_record.trim_if_due`;
  - `trunk_loop.retire_terminal_runs`;
  - `molt_dev_queue.retire_old_records`;
  - `molt_cache_prune`;
  - kache's own collector.

  They find candidates by path globs (`lane-*`, `codex-*`, `sess-*`,
  `cargo-target-*`; the Cargo-target globs retired on 2026-12-06, see
  "Cargo-target collector" below) or by records kept under one root. Rebinding the artifact
  root to `/Volumes/VertigoDataTier/MoltRoot` hid every farm run recorded under
  the former root. `retire_terminal_runs` then had nothing to retire, and
  molt-gate refused every build for disk.
- Admission refuses and never reclaims. Reclamation runs daily, so a full
  volume stops work until the next pass or an operator.
- A farm host has no collector over its own disk. The Mac retires farm runs
  from its own records.
- Settings are spread out:
  - About 40 of the 815 registered `MOLT_*` variables cover storage, in eight
    units (GB, MB, bytes, KB, days, hours, minutes, seconds). The count
    includes retired names the registry keeps for its diagnostics, so the live
    count is lower; slice 1 takes the exact live set from the registry.
  - Some are duplicate pairs (`MOLT_BACKEND_TIR_CACHE_DISK_MB` and `_BYTES`).
  - Two booleans encode one three-way choice of artifact placement
    (`MOLT_PREFER_EXTERNAL_ARTIFACTS` and `MOLT_REQUIRE_EXTERNAL_ARTIFACTS`).
  - Thresholds are code constants in five modules: the 50 GiB hot reserve, the
    140 GiB hot budget, 25 GiB build admission, the 20 GiB external floor, the
    25 GB high-water and 40 GB target marks, and the 40 GiB kache budget.

**Design.** One primitive, one collector, one settings type.

1. **Artifact record.** Every byte Molt writes belongs to one artifact with a
   typed identity:
   - a kind, from a closed enum generated from one table;
   - a key;
   - the volume it lives on;
   - an owner lease (checkout, lane, run or none);
   - a retention class (regenerable, durable evidence or user);
   - its size and last use.

   The producer writes the record when it publishes. Consumers touch last use
   through one call. Records live in an index on the artifact's own volume and
   host, so a rebind or another host can never orphan them.
2. **One collector and one policy.** The collector retires an artifact that no
   lease holds when its owner is gone, it has been idle past its class's
   horizon, or its volume is over budget (least recently used first). It runs
   on three triggers:
   - an admission shortfall: reclaim, measure again, then admit, or refuse
     and name the record that blocked. A farm run decides once, when its
     worker takes the slot (`trunk_loop.require_worker_capacity`). Charge
     declared build growth and scratch to the slot and protect the child
     floor plus outstanding slot commitments on the backing volume. On
     shortfall collect under reader locks and remeasure before gate one.
     Farm scratch and Cargo targets end at guard closure. Commands sharing
     a rule's mutable target keep it through the last reader, including retries.
     The backend publishes its host tool separately. Budget overlapping targets
     using each gate's maximum recorded growth on that host, including closed
     failed builds, or 1,350,000,000 bytes for an unseen gate. These intervals
     can include concurrent writes. Nested Cargo children charge the same gate
     estimate plus the declared write reserve inside the slot. Run 72ec9c1b
     lost that boundary one directory below the run and charged the backing
     floor against 26,681,253,888 free slot bytes during gate 33.
     When the collector
     still falls short and no other slot is building, it empties the kache
     store and the compile cache with every slot lock held (owner rule,
     2026-12-10). Farm gates run rustc directly (HF-1028), so a farm kache
     store holds only bytes from before 2026-12-14 and this empties it. A Cargo child pays for its output class at spawn
     (`guarded_cargo_volumes`), so a pytest gate that builds nothing pays
     none, and on Darwin it admits above any Lima run's reserved bound
     instead of refusing while one is held;
   - publication: a store's writer enforces its class's byte budget. The
     product store shares one 16 GiB retention target across all kinds
     (`Regenerable.max_bytes` of class `products`). Each publication
     retires the least recently used eligible entries under the reader
     and builder protections below. The idle window alone bounded
     nothing: one farm `jit-runtime-image` store held 1,220 entries and
     31 GB, 1,177 of them per-program `libmolt_stdlib_*` images, all inside
     the five-day window;
   - lane retirement: the lane's artifacts retire with the lane;
   - a periodic pass.

   The same code runs on every host, the farm included.
3. **Typed settings.** One `StorageSettings` schema per host profile, using
   `ByteSize` and `Duration` types with one unit each. It loads from one TOML
   table, validates environment overrides, and generates its documentation.
   Duplicate and stale variables retire with their last consumer.

Prior art (recalled, not re-surveyed):

- Nix garbage-collection roots: live leases protect what they reach.
- Cargo's global cache tracker: last use recorded in SQLite, then `cargo clean gc`.
- Bazel's disk-cache garbage collection.
- uv's `cache prune`.

**Slices.**

1. The settings type, with the thresholds migrated into it and no behavior
   change. Duplicate variables are deleted. First commit (2026-12-11):
   `src/molt/storage_settings.py` holds the disk thresholds and parses their
   overrides; the budget of requirement 6 and the TOML table come next.
2. The artifact index, written at publish for the large kinds: Cargo targets,
   Python environments, product generations and farm runs.
3. The collector with reclaim on admission. The path-glob candidate sets
   retire.
4. The farm runs the same collector on its own volume. The Mac-side record
   dependence is deleted.

## Cargo-target collector (HF-1047 slices 2 and 3, 2026-12-06)

Slices 2 and 3 cover Cargo targets in `src/molt/artifact_index.py`.
Slice 1 has typed thresholds. Host budgets and the full farm lifecycle
(slice 4) remain open.

**Record and index.**

- The index of artifact root `R` is `R/target/.molt-artifacts/v1/`, with
  `records/` and `locks/`. It lives on the targets' own volume, inside the
  Cargo-target container. A Git checkout has no index.
- A reader ignores an index at the old location, `R/.molt-artifacts`. Only
  `R/target/.molt-artifacts/v1` is read; the integrator removes the stray
  files.
- A record holds identity only: kind (`cargo-target`), the path relative to
  the index anchor, and the leasing checkout or none. The record file's
  mtime is the last use. A producer registers the coordinate without reading
  the lease back. This keeps a changing use stamp out of the program's input
  record. Only the lock acquisition is excluded from input observation.
  A read of the same file remains a dependency. Adoption considers only
  its own successful publications.
  A race winner enters through the next inventory, which validates both
  ownership and activity. Size lives only in the collector's decision.
- The key is the first 32 hex digits of `sha256(kind NUL relative)`.
  The publisher sets the initial use time on the staged record, then
  publishes it with `durable_publish_exclusive`. A concurrent stamp on
  the winner survives even when adoption uses an old activity time.
  Until first publication a user stamps the existing Cargo directory.
  The exclusive retirement check observes both times, including a use
  that finishes while the record is staged.
- Paths take their on-disk spelling before a key is derived: links resolve,
  and on a case-insensitive volume each name takes its stored case
  (`F_GETPATH` on Darwin, `realpath` elsewhere). A located target that does
  not lie under its index raises; nothing holds or stamps silently.
- A record is valid only if its path is `target/checkouts/<n>` or
  `target/<n>`. Any other record file stays in place, is reported as
  `invalid_records`, and retires nothing.
- Adoption records every unrecorded target that carries Cargo's marker
  (`CACHEDIR.TAG` or `.rustc_info.json`), hand-named ones included, at its
  observed activity. A managed target takes the lease its owner record
  names; a hand-named one has none.

**One lock per record.** Every use holds the record's lock shared:
`checkout_state_use` for each target, session or build control it uses, and
`hold_artifact_use` in the Cargo launch admission until the process exits.
The collector takes it exclusive, without waiting, and keeps it while it
renames the target to a tombstone and removes the record. It deletes the
tombstone after it releases the lock, so a run waiting in `hold_run` gets
the coordinate at once, not after the tree delete. Work inside a target, such as
retiring a superseded layout, takes the same lock exclusive
(`exclusive_artifact_use`). Lock files are never removed.

**Proof Cargo targets and the orphan guard (2026-12-08).** The proof
queue's Cargo targets are records of the same index
(`tools/proof_queue_pkg/cargo_cache_custody.py`). A `cargo-workspace`
command builds into one fixed target per workspace identity and reuses it
whenever it exists; any other command builds into a fresh target per run.
The record is the only state; no owner file or pointer duplicates it. Two
locks, two meanings, neither holding data:

- The record lock means "in use". Every reader shares it: canonical Cargo
  admissions, `checkout_state_use`, `record_artifact`. Only the collector
  takes it exclusive.
- The run-owner lock (`ArtifactIndex.run_owner_lock_path`) means "one queue
  run owns this target". `hold_run` takes it exclusive, waiting up to 30 s,
  and holds it for the whole run. Under it, the run records the target and
  writes its last use. The queue passes that same descriptor to the command
  (`pass_fds`), so Cargo, rustc and the linkers inherit it, and closes its
  own copy without `LOCK_UN`, which would release the lock for every holder.

No lock converts, so no window opens between them. A descendant that
outlives its run, such as an orphan rustc or linker, keeps the target owned:
the next run refuses with `TargetHeld` instead of sharing the target, and the
collector, which takes the run-owner lock without waiting before the record
lock, skips it. A concurrent run gets the same refusal; the message names
the owner from the queue rows: a running run, or the last recorded run that
built the target with its terminal state (`terminal-cleanup-unsafe` when a
descendant could have survived). A run records its target only after it
owns it, so the last recorded run can be stale. The scheduler's compiler-build
mutex already keeps two queued Cargo commands apart on one host, so the
refusal in practice names a survivor. Limits:

1. Windows passes no descriptor; the supervisor's job object ends the
   process tree. That cell is unverified.
2. A spawn with a Python `preexec_fn` in the holding process closes the
   descriptor in the child (the `molt.file_locks` at-fork cleanup). The
   queue's spawn path has none.
3. A descendant that closes inherited descriptors (Python subprocess with
   close_fds=True, the default) drops the lock. A Python build step's orphan
   grandchild is therefore not guarded. The guard covers the named case (an
   orphan rustc or linker under cargo), not every shape. Such a grandchild
   that went through a canonical Cargo admission still holds the record lock,
   so the collector cannot retire under it; a new run may then build beside
   it, and Cargo's own target lock serializes the two writers.

`test_a_surviving_descendant_holds_its_target_until_it_exits` proves the
named case through the queue's own spawn path.

**Retired proof target layouts (one-time reclaim).** Two earlier layouts
have no owner after this change: `<output root>/cargo-target/*` (target
layout v2) and `<payload>/cargo-cache/<input>/<generation>/target` (v1).
No collector scans them; a scan would be a compatibility lane for a dead
writer. On 2026-12-08 I searched every proof result root (each directory
holding `custody-cas`) on the Mac, molt-linux and molt-gate and found
neither layout, so the reclaim is empty on the farm. A host that still has
one deletes the directory once, by hand, after its last old-code proof run
ends. CI runners start empty.

**Retirement by tombstone.** The collector renames a target into the index's
`tombstones/` directory, under both locks, before it deletes the tree. It
first checks that the target is a physical descendant of its root
(`file_deletion.owned_leaf`), so a linked ancestor cannot move another
tree into the tombstones. A crash mid-delete leaves a tombstone, never a partial tree at a
coordinate a later run would reuse. A whole-index collection clears old tombstones.

**Explicit checkout retirement.** Address the removed checkout's target
record directly on each volume. Resolve the bound root for reclamation
even when free space is below the build floor. Only the idle window is
waived. A malformed record blocks adoption. An exact lease match selects
a candidate. Recheck the record and directory identity under the lock,
test build locks across the volume set, then verify owner absence and
directory identity again after sizing. The original target path can be in use again as soon as the
rename completes. Recheck ownership and absence before releasing the
corresponding build control. Unrelated targets, interrupted tombstones and
old session controls no longer reachable by name belong to ordinary
collection. It reads each volume's record inventory once.

**Last use.** Producers touch the record at the start and end of each use.
The collector reads last use as the newer of the record's mtime and the
target's own activity (`_observed_activity`: the target and its immediate
children, sessions and the last-use stamp). A raw `cargo`, rust-analyzer or
an agent's own launch writes only into the target; the read counts it. The
collector never writes last use.

**Two reasons.** The collector retires a target only when:

1. its leased checkout is gone (`owner-gone`), after the 2-hour protection
   window, or at once on that checkout's explicit retirement; or
2. a measured shortfall needs space, and the target is the least recently
   used unleased one idle past the window (`lru-shortfall`).

A record whose target is absent (a ghost) retires first, at zero bytes. A
live lease is never retired; a target on another device than its index is
kept. A checkout is gone only if its path is absent and its parent directory
is present and not empty: an empty parent can be the stale mount point of an
unmounted volume. Inside the artifact root the existing rule applies.

**Deletion races.** Under the record's exclusive lock, the collector rereads
last use, then takes every Cargo build lock under the target and its build
control exclusively (`.cargo-lock`, `.cargo-build-lock`, build control's
locks), holding them through the rename. A canonical launch waits on the
record lock; a raw Cargo that starts waits on its own build lock (Cargo uses
`flock`/`LockFileEx`, the primitive `molt.file_locks` uses). A held lock keeps
the target. A raw Cargo that creates a new profile directory during the
deletion is not covered; the activity read and the 2-hour window make that
case one of a target idle for two hours. On Windows an open lock handle can
make deletion fail; the target is then kept (`delete-failed`). That cell is
unverified.

**Space that does not come back.** After each LRU retirement the collector
measures free space again. If the gain is below 10 % of the retired size
(APFS snapshots, clone-shared blocks), the pass stops and reports `stall`
with the path, size, measured gain, free bytes and requirement.

**One admission.** `disk_capacity.require_build_capacity` measures,
reclaims the short root through the collector (APPLY), then measures again.
A refusal carries `artifact_reclaim`: free bytes before and after, what
retired, and each kept target with its reason, lease and size.

**Placement (2026-12-15).** DX, gates and proof children use one checkout
coordinate under the artifact root. A pinned session adds its own suffix.
An explicit target remains explicit. A displaced target can belong to a
live process. Retirement inventories both locations, while the next writer
populates only the selected one. Placement probes no disk, migrates no files
and cannot switch under a running build.

**`MOLT_EXTERNAL_ARTIFACT_ROOTS`: syntax and order.**

- Syntax: a list of directories joined by `os.pathsep` (`:` on macOS and
  Linux, `;` on Windows). Each entry is stripped; empty entries are skipped;
  `~` expands; duplicates collapse. A relative entry resolves against the
  checkout. Unset or empty means the checkout family's custody root.
- Precedence: `MOLT_EXT_ROOT` wins; then the family's durable binding record;
  then this list, read only when `MOLT_PREFER_EXTERNAL_ARTIFACTS` or
  `MOLT_REQUIRE_EXTERNAL_ARTIFACTS` asks for an external root. A pinned
  controller reads the record of the repository that published it.
- Order: the first healthy entry is the artifact root. Healthy means: not
  inside the checkout, `MOLT_EXTERNAL_MIN_FREE_GB` (default 20 GiB) free, and
  writable. Later entries are fallbacks for a whole artifact root, never for
  one target.
- Collectors (`disk_guard`, `storage trim`) visit the bound root and every
  listed root that exists, each with its hot mirror, so a root the list still
  names keeps its targets visible after the binding moves.

The daily collector passes the Cargo roots already examined to the
auxiliary trim. Each remaining root gets one scan under the full set of
target protections. Manual trim still visits the complete set. On POSIX
the detached collector gives read-only root discovery one daily walk
budget. Expiry is a failed maintenance result and prevents supplemental
Cargo retirement. The timer is disarmed before acquiring a retirement
lease. It does not bound later I/O, manual trim or Windows discovery.

Count each cache path once before applying recency and byte limits. A
second reference cannot charge the same bytes again or occupy another
retention slot. Resolve the worktree family for legacy Python environment
retirement only on the first actual legacy image. Collect modern shared
environments and bytecode independently. Scanning all worktrees when
the legacy directory was absent blocked even an isolated pressure test
in an external checkout's Git pointer read on 2026-12-26.

A hot shortfall only affects writers using that mirror. Selecting the
artifact root fixes the checkout target even when a previous mirror has
space or an older target. Only retirement reads both coordinates.

Measured 2026-12-06 (DRY RUN, reclaim target 40 GiB):

- MoltBuild: 213.8 GiB free. Would retire three owner-gone targets
  (slot-04 71.57, slot-08 37.09, slot-07 27.88 GiB). Keeps 8 live leases
  (196.43 GiB), one recent target (72.50 GiB) and 27 idle unleased targets not
  needed (262.44 GiB).
- MoltHot `8f35…`: 34.0 GiB free; 2 live leases (13.58 GiB); nothing to retire.
- MoltHot `a72add…`: 31.7 GiB free; 6 recent targets (85.82 GiB).
- Vertigo: 528.7 GiB free; 11 recent targets (353.93 GiB); 2 live leases.
- With MoltHot simulated at 24 GiB free, both hot roots refuse a new target.
  Each names its leases and sizes. The target goes to the artifact root,
  which admits it.

**Tests and custody.** One authority,
`temporary_artifacts.storage_custody_refusal`, keeps a pytest tree inside
its guard scratch lease. A process is in the tree when it runs tests or an
ancestor does, or when an ancestor is the guard that hosts a session. The
POSIX check walks the parent chain on demand. It recognizes the original
environment and the actual pytest invocation. A session already hosted by
a guard can start without an environment marker. Darwin can read both in
one call per ancestor. Linux reads them from `/proc`. A scrubbed child stays
inside the test boundary. Windows uses ancestor command lines to refuse
deletion and can miss creation by a scrubbed child.
Such a process must not create a scratch root
(`checkout_state.scratch_state_root`), allocate or reclaim a guard scratch
generation, or APPLY the collector outside the lease. A test double's
deletion refusal therefore cannot reach a real generation's record. Callers ask only
when they create storage or APPLY: reusing an existing scratch root, an
admission without a shortfall and an installed compiler ask nothing. Only a
checkout process creating outside a lease examines its ancestry once per process. A no-change `molt build` reads them once
(measured 2026-12-07, macOS arm64): its guarded linker probe
(`llvm_link_plan._driver_library_directories`) allocates and reclaims one
guard scratch generation. `tests/conftest.py`
binds `MOLT_EXT_ROOT` under pytest's base directory before collection,
drops `MOLT_EXTERNAL_ARTIFACT_ROOTS`, and pins the warm Cargo target as an
explicit `CARGO_TARGET_DIR`. It also moves the scratch the gate derived from
the host binding (`MOLT_DIFF_ROOT`, `MOLT_DIFF_TMPDIR`, `TMPDIR`, `TMP`,
`TEMP` and `tempfile.tempdir`): a run context keeps a scratch variable it
inherits, and a checkout without its own root nests scratch under the
process temporary directory. Host-tool admission keeps the host's
environment. A record that leases the warm target to anything but the
harness checkout fails the test. Durable repository state (lane evidence,
receipts) follows the session root: the artifact-root binding check
(`dx._storage_path_selection`) admits a root that
`temporary_artifacts.test_storage_lease` places in a pytest tree's guard
lease over a binding outside it, and no other override; a binding inside the
lease is a test's own and holds (HF-1063). The session's write check claims
the guard lease (xdist workers share the controller's root and session
locks), the current-test record its bootstrap admitted on the host guard
root with its directory, the outer guard's marker lock, which a session
child takes to read the marker, and the warm target's artifact index,
nothing else on the host volume. Two warm caches stay on the host, as the target does:
the gate's explicit `MOLT_CACHE`, with its hot-state mirror beside it
(`default_paths.hot_path(root.parent, root.name, ...)`, which the write
check mirrors for every root a claim names), and the backend daemon's
socket directory, which shortens to `/tmp/molt-backend-daemon` when the
session's temporary directory is too long for a Unix socket and is a typed
`backend-sockets` placement. A test under `developer_host_context` resolves
a developer host's defaults inside the session lease, never the real host
root: the fixture binds the checkout family, in its process, to a root
under pytest's base directory. Its children read the real binding, so a
test whose children resolve roots runs them on a scratch clone, as under
`unbound_checkout_family`. The session's own guard roots
(`test_guard_custody_roots`) come from the host environment the session
started with, never the rebound one.

**Retired by this change.** The `lane` and flat `cargo-target-*` candidate
kinds, the disk guard's lane-glob variable, the `lane_globs` parameter of
`assert_safe_to_delete`, the namer's `admit_cargo_target` parameter, and
checkout targets in the checkout-state candidate set. `gc`, `ensure_free`
(with `collect`, `collect_due` and the hot budget pass), checkout retirement
and `storage trim` reach Cargo targets only through the collector.

## Disk use: store each byte once, and know what a unit of work costs (2026-12-10)

On 2026-12-10 the disk floor stopped work three times: two landings on
molt-linux and one post-submit verdict on molt-gate after 95 minutes
(HF-1113, HF-1114). The owner ruled: "that shouldn't be a problem that we
ever have to deal with. That needs a permanent fix", then "It's probably
also using too much space to begin with", and asked that the review below
enter this design and the ledger. This section is the review of our disk
use against the practice of build systems, Cargo, storage operations,
continuous integration and garbage collection. It adds requirements to the
four slices above; it adds no second mechanism.

**Finding.** The disks are not too small. We store the same bytes several
times, keep outputs after their run ends, and have no number for what one
unit of work should cost.

**Measured (2026-12-10).**

| Host, object | Size | Fact |
|---|---|---|
| molt-linux, slot-0 Cargo target | about 76 GB | `dev-fast` 39 GB, `.molt-toolchains` 20 GB, `.molt-products` 5.4 GB, `debug` 4.8 GB, `release-fast` 4.1 GB |
| molt-linux, test outputs in that target | 16.8 GiB | 5,408 `<pid>-<seq>` directories under 56 `molt-test-artifacts` roots; nothing removed them. One test held 7.3 GB: 165 runs of about 215 MB |
| molt-linux, kache store | 24.6 GiB | 19.9 GiB private, 4.7 GiB cloned into targets: a second copy of target files |
| molt-linux, `.molt-toolchains` | 20 GiB | 7 identities, all written within 9 hours by different command kinds |
| molt-linux, `dev-fast/build` | 496 crate directories | `molt-backend` has 97 unit hashes, `molt-lang-cpython-abi` 136, `molt-ir` 77 |
| molt-gate, kache daemon | cap 40 GiB on a 200 GB disk | started 2026-12-06 and never restarted; recover threshold 26,843,545,600 bytes, equal to the admission floor |
| molt-linux, free space | 42.87 GB | under the daemon's 42.95 GB recovery line, so it evicts on every build |

**Requirements, by the practice they come from.**

1. *One store, links into it* (Bazel, Buck, Nix). A file that the cache and
   a target both hold exists once. On a volume with clone support the
   restore clones; on ext4 the target file is a hard link to the store
   entry. A rebuilt file must replace the link, never write through it.
2. *Content addressing before identity directories.* Two toolchain or
   product identities that share files share their bytes. A new identity
   costs its difference, not a full copy.
3. *An output dies with its run.* A test's output directory is an action
   output: the creator removes it when the test passes, a declared reader
   removes it after capture, and the collector retires what a dead process
   left. A failing test keeps its directory for diagnosis.
4. *Few build variants, each with a named consumer* (Cargo, rustc). Every
   distinct profile, feature set, target and flag set forks the dependency
   graph under it. The set of variants we build is one declared table; a
   variant without a gate or product that asks for it is deleted. Cells
   whose feature sets only add to each other share one build when the
   consumer accepts the wider feature set. On 2026-12-15 changed-crate
   cells began sharing exact executions across landing and postsubmit
   (landing queue §9.4.2). The assertion-on dev-fast and optimized
   release-fast consumers keep distinct keys. Artifact reuse for a
   different invocation and reservation before placement remain open.
5. *Debug information is a measured choice.* Each profile states its debug
   level and split setting with the bytes it costs and the consumer that
   needs it.
6. *A budget, not only a floor* (storage operations). Each host profile has
   one budget in `StorageSettings` (slice 1): floor + headroom for the
   largest declared job growth + cache cap + target allowance <= device
   size. The cache cap and the cache's recover threshold are derived from
   it. The recover threshold lies above the admission floor by the
   headroom; two thresholds never meet.
7. *A daemon runs the settings it was started with, and we know which.* A
   long-lived process that holds storage policy records that policy at
   start. When the computed policy differs, its launcher restarts it while
   idle.
8. *Sizes are recorded, not discovered.* The artifact record carries kind
   and size for every kind at publish (slice 2 for all kinds). A question
   about disk use is answered from records; a diagnosis needs no `du`.
9. *Last use is recorded, not guessed.* File modification time is not last
   use: Cargo does not touch a fresh unit it reuses. Consumers touch the
   record through the one call slice 2 defines.
10. *A long run fails in its first minute or not at all* (continuous
    integration). A run reserves, or at least checks, the space its
    declared growth needs when it starts and at each step that grows a
    target. An admission failure names the cap, the targets and the free
    space.
11. *Farm hosts are disposable.* A host reaches a known state from an image
    plus the stores that have an owner. State that accumulates for days
    without a record is a defect. Slice 4 gives each farm host the same
    collector over its own disk.
12. *One collector* (garbage collection). The nine older retirement paths
    listed above are deleted, each in the slice that replaces it. A second
    owner of a Cargo target's retention is never added; this is why kache's
    own unit cleaning stays off.
13. *Trend, not wall.* The periodic pass reports free space against the
    budget per host, so pressure is seen before an admission refuses.

**Order of work.** Waste is removed before the budget is sized.

| Stack | Content | Requirements |
|---|---|---|
| S1 | Test outputs die with their run | 3 |
| S2 | Slice 1: `StorageSettings`, thresholds migrated, then the derived budget and the daemon keyed by its settings | 6, 7, 10, 13 |
| S3 | Records with size and kind for the kache store and test outputs under the one collector; target files link to the store | 1, 8, 9, 12 |
| S4 | Slice 4: the farm collector; the Mac-side record dependence is deleted | 11, 12 |
| Later, with a census first | The declared table of build variants; shared bytes across toolchain identities; debug information per profile | 2, 4, 5 |

**Not measured yet.** The share of debug information in `dev-fast`; the
profile, feature and flag sets behind the 97 unit hashes of `molt-backend`
and the command that asks for each; what builds the `debug` and `release`
profiles on a farm host; `.molt-products` (5.4 GB). S2 measures these
before it sizes the budget.

**Decided against.** kache cleaning Cargo targets or their units
(requirement 12). A cache budget written inside
`cargo_execution_policy.py` beside the constants it would replace: that is
a patch on the old mechanism, withdrawn on 2026-12-10. Shrinking the cache
on a refusal: kache has no evict-to-bytes command, and requirement 6
removes the need.

Prior art (recalled, not re-surveyed): Bazel's disk cache and output base,
Buck2's content-addressed materializer, the Nix store with garbage-collection
roots, Cargo's global cache tracker and its `build-dir` layout, sccache.

### What the farm actually built (2026-12-11, HF-1113)

The two live molt-linux slots held 17 intermediate directories under
`.molt-toolchains` at 20:20 CST. They accounted for 31,776,677,888 allocated
bytes across ten names. Seven names appeared in both slots. A common name
cannot establish byte equality or authorize sharing writable targets.

A separate 20:26 CST sample of `dev-fast/build/molt-backend` found 96 Cargo
fingerprint records across both slots, 79 distinct unit directory names
and 20 target roles. All 96 recorded an empty rustflags list. The outputs
below those directories occupied 3,959,455,744 bytes, counting an inode
once. Integration tests accounted for 1,631,825,920 bytes and the ordinary
`typed_repr_report` binary for 422,182,912 bytes. These are snapshots of
active targets. They cannot establish a per-job maximum or a deletion set.

[Cargo builds package binaries for integration tests](https://doc.rust-lang.org/cargo/reference/cargo-targets.html#integration-tests).
The representation
report now runs as a binary target of `molt-tir` with its native feature. The report driver submits its inputs in one guarded invocation.
The report's own gate exercises the binary. Changing a diagnostic no longer
changes backend package sources. On Darwin arm64 the normal and build
dependency closure, including the root, went from 175 packages to 46
(`cargo tree --locked -e normal,build`, distinct package IDs). The JSON
from `tools/representation_report.py --json examples/hello.py examples/simple_ret.py examples/sieve_bench.py`
matched byte for byte. Measure the other roles by declared consumer before
consolidating variants.

In a sample of 12 linked dev-fast executables across the two slots,
`readelf -SW` counted 141,254,492 bytes of debug sections in 371,483,792
file bytes (38.0%). The two backend binaries each contained about 30 MB
of debug sections. This sample overlaps the unit outputs. It excludes
archives, incremental objects and unlinked dependency outputs. Measure the
full profile and its debugger and crash-report consumers before changing
symbol policy.

A separate host-tool replay at `c88af46cd1` extracted the same tree twice.
The 3,049 backend inputs and 891 JIT inputs matched by content, yet each
tool selected different vendor partitions because the live versions
changed (HF-1046). The verifier and Wasm facts tool had no such split.
A reuse policy must survive a failed build that read temporary vendor
bytes before the source was restored. A content-only key cannot prove that
property. Count abandoned and successfully closed builds separately.

## Disposable builders: no resident state on a farm host (2026-12-11)

The owner, on the Go team's practice: "I like the idea of all of that, but
especially the disposable builders, no resident state." This section makes
requirement 11 above a design. HF-1115 owns it.

**Resident state found on the farm hosts (2026-12-10 and 12-11).**

| State | Host | Defect it caused |
|---|---|---|
| A resident checkout at 048e2f9377 | molt-linux | Every shortfall ran a stale collector, without the fixes landed since |
| A kache daemon started 2026-12-06 | molt-gate | Ran four days on the policy of its start day |
| 5,413 dead test-output directories, 18.9 GB | molt-linux | No collector pass reached them |
| Cargo targets of 76 GB and 49 GB in slots | both | Grew across runs until the floor stopped a verdict after 95 min |
| A second kache daemon on `~/.cache/kache` | molt-linux | Started by one status command without the farm's settings |

**Rule.** A farm host is an image plus stores that each have one owner.
Everything else is created for a run and dies with that run.

- *Image:* the operating system, the pinned toolchains and the bootstrap
  tools. It changes only through `molt setup` with opt-in.
- *Owned stores:* the content-addressed build cache and the toolchain
  store. Each has a record, a budget from `StorageSettings` and the one
  collector. A store holds no file that is not addressed by content.
- *Per run:* the checkout, the Cargo target, scratch, test output and any
  daemon the run starts. The run's record names them; the end of the run
  retires them, whatever its outcome. A failed run keeps what its
  diagnosis needs, bounded by the collector's class horizon.
- *Code:* every tool a run uses on the host comes from the run's own
  checkout. Nothing executes from a resident checkout.
- *Daemons:* a process that outlives a run is a store's owner and is keyed
  by its settings (requirement 7). No other process outlives a run.

**Bounded retention during migration (HF-1047).** On 2026-12-11 the
101 GB Lima slot included 183 backend units totalling 18.8 GB. A worker
already held its own slot at admission, so the collector skipped exactly
the target that grew. WSL also refused a postsubmit gate 439,095,296 bytes
below the floor. Keep whole active targets protected. The worker lends its
slot descriptor only to its gate executor. Under pressure the collector
checks the descriptor against the recorded slot and takes the target owner,
record and Cargo locks before considering a unit. A competing launch keeps
its hold. The same rule applies between gates.

At the reclaim watermark, use the staged controller's Cargo.lock workspace
packages, locked profile paths and Cargo 1.100 fingerprint records. No new
persisted manifest or output size walk is needed. A flat rustc unit must
bind its own dep-info and hashed outputs. The package, role (including test
versus build), target, source path, profile and compile kind group replaceable
units. Keep the most recently used in each group, ties, the two-hour protection
window, build-script trees and ambiguous records. Last use takes the newer
of writes and observed reads of the fingerprint marker or outputs. Linux
relatime can coalesce reads, so age alone cannot grant custody. Recheck each
unit under the locks, rename to the index tombstone, delete and remeasure.
Cargo can rebuild an evicted variant on later demand. Group marker names
within each package before reading cold fingerprints. A lone role has no
possible successor. Only the complete records can establish supersession.

A cold lookup across partitions cost 5.022 s on slot 0. The unit collector
now visits only the shared profiles. Sessions and compiler partitions have
their own retirement boundaries and retain all their locks. Above the floor
each slot gets 200 ms plus the current package. Keep a single ordering hint
on its existing run-owner lock, the digest of the last package coordinate.
A missing or torn hint changes only where the next admission starts. It
cannot select a path or authorize a move. Within a package always retire
by last use. On Lima a command-free reclaim launched below the floor
reached 27,824,906,240 free bytes before unit lookup, then still spent
2.665 s looking for more. Decide from measured space at the slot, including
on explicit reclaim. At or above the floor resume bounded collection and
preserve whole targets. Below the floor or for a backing deficit ignore
the hint and merge the last-use order across all eligible shared packages.

On 12 December Lima run 9eeb6725 started at 25,902,854,144 bytes free.
The full lookup cost 7.188 s before the collector reached two replaced
toolchain partitions of a slot target. Linux slot targets have no writer
since runs build in their stage's own target, so that collector branch is
deleted; the admission probe retires a slot's leftover target whole.

Lima e30f81ee started with 28,947,570,688 bytes free. The admission
path skipped all replaced partitions, including one last modified at
02:51:37 CT before the 03:07 start. The command-free collector had just
recovered 1.82 GB from eligible partitions on the same host. Use the same
partition check at the watermark under the slot, artifact and checkout
locks. Keep the newest and the idle window. Limit ordinary admission to
one successful partition retirement per slot before the bounded unit
pass. A hard shortfall still runs full recovery.

On Lima two collected, retired runs still charged 20 GiB each to the
backing volume. Key each hold by commit and run ID. Before reserving,
read only those runs on the selected host and device. An interrupted
release is safe to finish after the matching record reaches a terminal
state. Missing, mismatched and active records retain their charges.

The existing full collector can retire idle targets below the floor.
A command-free action uses the service lifetime lock and the collector lock
independently of all numbered targets. WSL retries a measured shortfall once
after collection. Lima uses the staged controller for a backing shortfall.
`tools/trunk_landing.py reclaim --repo "$PWD"` applies the watermark to the
eligible pool. Only a fresh observation can admit subsequent work.

Scratch-only requests use the scratch budget (4 GiB by default) and a
bounded evidence reservation on Lima. Writers retain build headroom.
The Linux service holds its lock until the worker tree closes. Mutable
Cargo output lives at STAGE/target/cargo. Only gates within the run may
share it. Archive collection excludes this directory. The same verified
stage retirement removes it after success or failure. Keep the shared
product and kache stores under the host artifact root. Retire earlier
resident targets only under the existing indexed collector and slot locks.

**Price of a fresh target.** Lima 5256298619 on 12 December 2026, run
439de0c3. The changed-crate consumer gate executed its declared
molt-discovery filesystem lib cell on dev-fast, bypassing receipt reuse
by invoking run_cell. One priming build preceded three interleaved trials
per condition. The identical 131 tests passed in every execution.

| Target and kache store | Times in seconds | Median |
| --- | --- | --- |
| Warm slot, shared | 7.875, 8.881, 8.114 | 8.114 |
| Empty, shared | 12.757, 9.906, 12.371 | 12.371 |
| Empty, empty | 24.309, 23.221, 24.771 | 24.309 |

The fresh target added 4.257 s at the median, within the 600 s try-run
budget on this cell. Cargo reported 176 compiling lines for each fresh
target and zero for the warm target. These lines count Cargo work, not
rustc cache misses. The other slot ran concurrently. Neither an LLVM
build nor whole-landing latency is qualified by this sample.

**Slices.**

1. The run's tools come from the run's checkout; the resident checkout is
   deleted with its last caller. (Removes the stale collector.)
2. The three-way measurement above, recorded here.
3. Per-run Linux targets restored from the store. Qualify larger cells separately.
4. A host check at run start: any process or directory that no record
   names is reported and retired by the collector. A host that drifts
   from image plus stores is a failure, not a habit.

Each piece of run state gets its end when it is created: an open-run marker
at the record's birth, the launch stamp plus the service deadline, and the
slot lock's holder for the slot's resident target, which a Linux run no
longer writes. Liveness
is reachability from these roots, as in a tracing collector; no age scan
decides it. The slot lock is the fence (Gray and Cheriton's leases; fencing
tokens): only its holder may end what the slot owns. When the farm would
queue a precheck, the choice is a threshold policy with the threshold at
zero (delay-optimal offloading, e.g. arXiv 1510.09185): what this host can
run runs here; only gates bound to the farm's OS wait.

Slices 1 and 4 belong to stack S4 above. Go's [build workspace](https://go.dev/src/cmd/go/internal/work/action.go)
is removed when its builder closes unless explicitly retained. The
[cache](https://go.dev/src/cmd/go/internal/cache/cache.go) has a separate
lifetime and trim policy. Molt also needs to recover interrupted owners and
account for the physical device under a guest image.

## Store, workspace and budget (2026-12-14, HF-1113 and HF-1114)

This amendment replaces the admission and collection rules above. On molt-gate,
the high of eight overlapping disk deltas (42,270,760,960 B) plus 25 GiB
charged 69,114,306,560 B to one run. Neither number identifies its writes.

* **STORE.** The host publisher owns one content index and cap, including
  in-flight bytes. Reserve before writing. On insert evict least recently
  used unheld content until it fits or refuse before allocating. Charge a
  digest once across compile outputs, products and toolchains. An identity
  names a manifest. A selected toolchain, publisher or admitted reader pins
  its transitive bytes until replacement or close. In `.molt-products/v1`,
  `host-tool`, `native-runtime` and `wasm-runtime` include the Cargo
  environment variant. `jit-runtime-image` uses its admitted image key.
  Only an active selection makes a product live. End its hold on release.
  At insert over cap, evict unpinned manifests and release blobs at
  their last reference. Store size and kind once at insert. On pin, advance
  one manifest stamp per UTC hour under the index lock. Break ties by digest.
  No reader walks a tree. Publish read-only inodes. Give mutable consumers
  private copies.
* **WORKSPACE.** The slot holder owns one tree for source, mutable target,
  temporary files and diagnostics. Only immutable inputs may be linked.
  Replace a link on mutation. Charge private copies and clone divergence
  to the slot. On success, failure or interrupted-owner recovery, close
  children, publish the terminal result including failure diagnostics,
  remove the tree, release pins and free the slot under its fenced lock.
  The host owns the existing result archive by commit and run ID until
  verified local fetch and acknowledgement. Reserve evidence bytes before
  launch. A full cap refuses new output without losing unacknowledged work.
  [Landing custody](landing_queue.md) separates return from publication.
* **BUDGET.** `StorageSettings` owns a profile until drained and replaced.
  Store cap + slots × private bound + reserve ≤ usable device bytes.
  Reserve covers the image, unrelated occupants and backing obligations.
  After confinement admission takes one slot. Until then use the
  interim reserve below. A refusal names host, caps, slots and reserve.

**Sizing for review, decimal GB.** These allocations are trial ceilings.
On 14 December molt-gate held 27.9 products + 22 kache + 7 toolchains
before deduplication. No profile below is qualified for deployment.

| Device | Store + slots × workspace + reserve | Enforcement today |
|---|---|---|
| WSL ext4, 196 | 72 + 2 × 36 + 52 = 196 | Two thin ext4 mounts of 35,115,700,224 B each. Check VHDX backing separately. |
| Lima ext4, 310.911 | 120 + 4 × 48 capped, charged as used + 94 = 310 at most two full slots | Four thin ext4 mounts of 46,922,952,704 B each (2026-12-23). |
| Mac APFS MoltHot, 150.000 | 48 + 2 × 32 + 38 = 150 | Volume limit only. |
| Mac external VertigoDataTier, 2,000.189 | 400 + 2 × 64 + 1,472 = 2,000 | Separate device. Stage same-volume immutable inputs once. |
| Mac APFS container, 1,995.166 | Reserve 322.123 for Lima's entire sparse disk + 150 for MoltHot + 1,523 for other use = 1,995.123 | Shared container. Count guest backing once. |

**Slot provisioning (2026-12-14).** The operator installed
[the slot script](../../tools/molt-farm-slots.sh) on both guests. Only
the operator runs `install ROOT OWNER COUNT BYTES` for a new host or
`remove ROOT COUNT` after draining and retiring the profile. ROOT is
the absolute custody path ending in `/slots`. The boot unit mounts
`.images/slot-N.img` at `N`. The worker must verify mount and size,
never mount, resize or provision.

**Thin slots (owner, 2026-12-23).** A slot's size is a cap, not an
allocation. The image is sparse and the mount uses `discard`, so blocks a
run frees return to the host volume when the run removes its directory.
Placement charges a run's declared growth against the host's real free
bytes. `mount` trims and remounts a slot it finds mounted without
`discard`. This replaces the 2026-12-14 rule (reserve each image with
`fallocate`, no discard). Measured on the Lima guest on 2026-12-23: two
45,777 MB images held 2.6 MB and 9.0 GB of files and occupied 44.9 GB and
44.5 GB; one `fstrim` each returned 43.7 GiB and 34.5 GiB, and the guest's
free space went from 38 GB to 115 GB. A slot bounds
private bytes only after the worker routes all writes there. Cross-device
immutable inputs need read-only references or charged copies.

**Numbered output placement (2026-12-15, S2).** The judge landing found
21.63 GiB free against 25 GiB required while both Lima slot mounts were
empty. The inventory declares each image size. At numbered slot take, check
the mount, loop backing path, file length and device size before placing
the mutable target, run projections, temporary files and DX scratch there.
The service closes its children, then removes its own directory under its
slot lock, including on cancellation. Git checkouts, control files, evidence
and independent jobs remain on the guest volume. End occupancy includes
filesystem overhead and does not establish peak usage. This measures private
writes on thin slots. Keep the backing check until both reservations and
overrun isolation are proved.

**Product sizes (2026-12-15, S3).** Lima had 702 JIT, 64 WASM, 123 native
and 242 host-tool entries. Reading all 2,577 file sizes at each publication
cost 0.019, 0.260, 0.739 and 1.691 seconds per kind in a live inventory.
The existing generation ledger records each entry's allocated bytes. The
publisher measures the affected entry, including variants, probe evidence,
symbol projections and native-link extractions. A missing size requires
measurement on the next publication. Retirement removes the charge.
**Shared product retention (2026-12-19, HF-1114).** Multiplying the
16 GiB class target by four kinds allowed 64 GiB of published products
before reader protection. The following are allocated bytes from the four
v1 ledgers on each guest, grouped by last use. These are surviving entries,
so they measure neither unique disk blocks nor all historical requests.

| Guest | Total | Last 2 h | Last 24 h | Last 48 h | Cold bytes outside 16 GiB |
|---|---:|---:|---:|---:|---:|
| molt-linux | 54,261,657,600 | 210,022,400 | 10,611,310,592 | 16,629,411,840 | 37,093,392,384 |
| molt-gate | 28,984,537,088 | 1,044,541,440 | 4,628,680,704 | 8,602,882,048 | 11,901,927,424 |

One 16 GiB target kept both guests' last 48 hours in a newest-first
replay. The first publication could retire 715 of 878 entries on Lima
and 87 of 236 on WSL. The newest displaced entries were about 61 and
70 hours old respectively. Revisiting those identities costs a rebuild.
The replay assumes no further holds or failed removals. Empty selections
do not count live readers. No space recovery or future hit rate follows
from these samples.

Each publisher locks the existing kind ledgers of its own v1 store in
kind order. Run stores have separate lifetimes. Charge by kind and
identity, then retire idle entries and apply one oldest-first ordering
across kinds, breaking ties by digest then kind. Use the ledger for sized
peers. Measure the publication and missing charges only. A builder
invalidates its charge under the ledger lock before writing. Probe its
identity lock without waiting under the ledger lock, so a live builder
keeps its entry and a later publication can account for an interrupted
write. Keep selected entries and two renewal intervals since the last
stamp. A lock-free reader at the end of the first hour still gets an hour.

After a missing or malformed ledger, the locked owner adopts matching
entries at the current time from one level of that kind. A removal first
renames its entry to the kind's single retirement path. Any publisher
can retry that path under the same lock, reconcile the charge on success
and keep it on failure. Neither recovery enumerates peers on a normal read.

This is a publication target. Protected bytes and failed removals can
leave the store over target until another publication. In-flight writes
have no reservation here. Shared blobs, explicit reader release and
pre-write refusal still require the STORE protocol above.
The host admission floor and peer reservations are unchanged.

**Linked closures (2026-12-15, S3).** On Lima 726 linked stdlib
images occupied 15,038,765,520 bytes even after the linker released the
archives. The host owns the runtime image. The run owns its linked stdlib
closures and application storage images through the last launch. Native
and JIT use the same placement. Launch checks membership against the host
and the current run only. Run teardown removes these entries and their
locks together. Existing host entries retire through normal retention.
Outside a run the developer's launch products retain their host lifetime.

**Selector admission (2026-12-15, requirement 4).** On molt-linux at
`85a6e30fb3`, run `dda3ad4eac62d5b075896129cf9fb653`, all 6 Cargo cells
replayed 5,337 passes and 1 ignored test with identical counts. The cold
gate took 179.277569 s. The hit took 31.244134 s including a 2.83 s
child. The outer gate started reclaim before selection and free space went
from 26,668,740,608 to 40,118,505,472 bytes. The controller now accepts `shared-child` to delegate
output admission to the actual Cargo writer. The two changed-crate rules opt in after
reader `1c9bd877c1`. On the same host, run `caf4b7c9043247cb52c7faa49b66538d`
reused the six cells in 2.567191 s at presubmit. Postsubmit saw the changed
root tree and executed them in 201.375343 s with identical results. Neither
selector reclaimed disk before deciding whether a child was needed. The host still reserves potential growth at placement while
the images are sparse. The two gates shared one 21,474,836,480-byte
reservation. Cross-run backing reuse remains open.

On 2026-12-15 precheck `ca9cd4ef` reached no Cargo package and still
declared 21,474,836,480 bytes. A plan change selected Clippy, and a
result reader inherited its cohort's Cargo target. The checked-out
candidate now resolves changed-package access before placement. The
developer tools cohort owns the landing result readers. The supervisor
models keep the same three portability cells with Python and uv.
Replaying the selection gives a 4,294,967,296-byte scratch reservation
on both hosts. A reachable package still pays the build reservation.

**Runtime libtests (S3, 2026-12-15).** The host-tool store owns the immutable
executables, ABI library and Cargo evidence under its existing byte and idle
limits. A single publisher commits the descriptor last. Workspace owners keep
their own execution evidence. The runtime selector admits a Cargo writer only
on a miss. The outer farm reservation still accounts for a possible miss.

**Farm admission (HF-1047, 2026-12-17).** Gate receipts measure free-space
change across a whole slot, including overlapping gates. Use the largest
matching sample once per slot, with 1.35 GB for an unseen writer. Match
host, command and profile. A selector needs the same base and candidate
to establish the same changed crates. Keep the existing 4 GiB scratch
margin, the backing floor below, the slot writer reserve and distinct
live peer leases. These samples estimate demand and can miss peaks.
Each gate releases its private tree after guard closure. The stopped
service releases its exact slot tree, including sealed fixture directories.
Host-wide recovery is explicit and never runs on the next submission.

**Interim floor.** Both images per guest are still sparse. The lease
no longer reads or records whole-device growth. At 340b4c415b a single
42,270,760,960 B delta cost two slots 84,541,521,920 B before headroom.
Keep the existing backing checks until reservation. The host reserve and
reclaim threshold govern the backing filesystem. A mounted workspace
pays declared writes plus the 1 GiB writer reserve. Its filesystem bounds
unmeasured output. Host collection cannot make room on a full slot.
WSL starts with 35,098,894,336 bytes free inside a slot, already below the
40 GiB host reclaim threshold. Check statfs once
at slot take and between
gates against a constant profile reserve. A breach stops that unit only
through its cgroup. A single gate can still fill the host, starving another
slot, Git writes, store inserts and evidence publication. Do not assume
atomic publication protects unfinished bytes. Remove this floor only after
both images are allocated and a forced overrun leaves the other slot, store and evidence writable.
Provision backing for the full WSL VHDX and Lima image in their host
profiles. No dynamic second charge. The 52 and 94 GB reserves are proposals.

Cold and warm at 717d32d242 both start with 210,900,480 logical source
bytes (13,296 tracked blobs before checkout transformations) and zero
additional shared payload bytes through hard links. **Private peaks unknown
for both.** No linked run exists. On the same post-submit, empty then warm,
take peak outstanding workspace allocations including metadata, transient
outputs and evidence before transfer. Count cold store staging only in STORE.
The eight disk deltas and the 76 GB resident target cannot size a run.

**Deletion map.** B, W and S mean BUDGET, WORKSPACE and STORE. The host
limits above apply to every W row. Delete only the indicated decisions.
Keep slot fencing, purpose routing, evidence custody and run termination.

| Commit or owner and path to remove | Replacement | Stack |
|---|---|---|
| 027d84887f scratch ranking and 0465995db4 landing floor in `trunk_landing.place_run` | B | S2 |
| 7e15842424 room wait, 325408ff7f scratch margin, 659eb51d56 busy growth in `_acquire_worker_slot` | B | S2 |
| 143ccea3eb `trunk_loop.MEASURED_GROWTH`, samples, slot growth files and `trunk_landing.farm_state` reader | B | S2 |
| 64bafa8448 `disk_capacity.guarded_cargo_volumes` growth history and 9092289d13 Lima reservation reconciliation | B, W | S2 |
| 3b7a2885e2 Cargo spawn floor and `_empty_idle_compile_caches` | B, S | S2, S3 |
| 8a3925a85a watermark, dac9712c39 resume, 2c15ddd6d2 toolchain and ca7809f408 partition lookup in `require_worker_capacity` | S | S3 |
| 0ffdcc5bc0 refused-build cache trim and f6488ba1a7 farm leaf collection | S, W | S3, S4 |
| 7a3ac620c8 (38c5475031) idle slot target reclaim, 32f1b546af removed dead branch | W | S4 |
| `disk_guard` ensure_free, gc, retire_environments and `uv_environment.retire_unused` | B, S | S2, S3 |
| `cache_eviction`, `molt_cache_prune` and kache private collection | S | S3 |
| `molt_dev_storage` trim, retire_idle_controllers, retire_regenerable and `build_record.trim_if_due` | S, W | S3, S4 |
| `trunk_loop.retire_terminal_runs`, `molt_dev_queue.retire_old_records` storage sweeps | W | S4 |
| `collect_farm_targets`, `reclaim_farm_host_temp`, `reclaim_farm_scratch` and periodic target collector | W | S4 |

**Progress and remaining owners at 717d32d242.** S1 removes passing
outputs. S2 has typed thresholds only. Farm Cargo targets are run-local
and farm kache is off. The 97 GB of `.molt_cache/shared-stdlib` came
from closure projections. Idle retention cannot bound 3,643 writes in
three hours. At 26 MB per closure a 3,538-program job could retain
91.988 GB. Each farm build now owns a temporary projection directory
through its last reader, including inside a batch compiler. Overlapping
builds have separate directories. An interrupted build leaves its bytes
to workspace retirement. Explicit cache exports retain caller ownership.
A test session binds its artifact root inside the workspace and keeps the
host cache for objects, and until 2026-12-25 its builds missed this rule:
230 archives (62 GB) entered the molt-linux cache in 75 minutes. The rule
now asks one question, whether the selected cache outlives the run
(`run_private_root`). The backend keys objects by closed batch, then a second
archive by ordered object keys. A function digest alone proves neither.

| Class | Owner, cap and end |
|---|---|
| `.molt_cache` shared-stdlib, native-stdlib-archives-v1, application outputs, build intermediates, stages, refused objects, locks, temp and logs | W private allowance, end with use or workspace. Retain requested diagnostics in evidence. |
| Native constituent objects, TIR, module and frontend records, file digests, toolchain facts, WASM runtime and link entries | S content cap. Release on last unpinned eviction. Retired formats lose writers. |
| Cache home, installed bin and control state | Setup owns installed generations until replacement. S charges pinned bytes. Unknown names refuse with path. |
| uv cache (11 GB), kache (15 GB) | W owns uv downloads until close. S pins provisioned environments. Remove farm kache and its cap in S3. |
| Resident target (55 GB), target-root (10 GB), host tmp | S3 moves products and toolchains to S. W routes temp and mutable targets into the slot. S4 removes resident targets. |
| Resident Git and checkout | S4 removes resident checkout. W owns staged Git objects until close. Bootstrap belongs to the image reserve. |
| Host results | Reserve within S, withhold space from new work until acknowledged. |
| Mac leased targets (8 leases, 196 GiB) | W charges lease units until release. Placement probes removed on 2026-12-15. Replace `artifact_index` sweeps and the remaining `require_build_capacity` floor at Mac cutover. |

**Order and proof.** First move closure projections into workspaces.
Compare five cold and warm builds. Then one S2 cutover commit per host
replaces measured growth, `build_floor`, `reclaim_target`,
`standing_free_fraction`, `farm_proof_build` and `proof_build_gb`
with the single interim rule. Exercise two overlapping slots on post-submit.
S3 proves shared bytes, reader stability and insert eviction under cap.
S4 proves clean and interrupted post-submit using staged tools. Unexplained
drift refuses with its path and grants no deletion authority. Requirements
1, 2, 4, 5, 7, 8 and 9 stand. W and evidence carry 3, B carries 6,
10 stays open until confinement, S and W carry 11. Delete the collector
in 12 and the periodic trend in 13.

[Go](https://pkg.go.dev/cmd/go#hdr-Environment_variables),
[Bazel outputs](https://bazel.build/remote/output-directories) and
[cache](https://bazel.build/remote/caching#disk-cache),
[Nix](https://nix.dev/manual/nix/stable/package-management/garbage-collection)
and [Cargo](https://doc.rust-lang.org/cargo/reference/build-cache.html)
inform the split. Concepts only. A single slot halves concurrency and
cannot contain ENOSPC. kache lacks pins and byte eviction at insert.
A universal archive needs compatible member definitions and dead stripping.
The current native link forces every member.


### Proof output placement (2026-12-15, S2)

The checkout binding chooses the volume. On the integrator Mac the artifact
root is `/Volumes/VertigoDataTier/MoltRoot`. The hot volume had 42,981,269,504
raw bytes free and 20,819,001,344 reserved for Lima. The proof target had
871,517,564,928 free and no Lima charge. With one 25 GiB reserve, that leaves
room for 0 versus 19 cold writes of 42,270,760,960 bytes. This is disk
arithmetic only. It grants no execution slots. The guest has no host mount.
Its sparse image still charges the Mac's internal APFS pool. WSL has its
own device. Neither host inherits capacity from the Mac's artifact root.

A proof's guard result owns the nested generation census. Scratch and active
markers share the scalar closure facts and count and digest of each collection.
The writer checks the encoded bytes against the reader's 16 MiB bound before
launch, update or reconciliation. An oversized update leaves the prior record
intact. A 64,555-generation closure that blocked post-submit on 38a93059f7
produced a 17,668,352-byte marker. Replaying its update took 798,766 bytes.

On December 16 the archived original still blocked a new guard after PID
reuse (HF-479). For an oversized retired record, a family scan may spend
up to two marker extents on one stable, exact JSON decode to identify the
publisher by filename, token, PID and birth. Only a proven different birth
can exclude it. The size error stays, and the body grants no closure or
retirement authority. Live markers retain the original bound.


### Cargo output classes (2026-12-15, S2, HF-1047)

An existing 12 GB target pinned a check to MoltHot. Admission required
65,847,832,576 bytes with 56,733,102,080 available. DX now resolves the
same artifact coordinate as landing. The explicit admission and spawn guard
both use `cargo_output_kind`. The target no longer records the last 8
whole-volume deltas. Those included unrelated jobs and mixed output classes.

[Cargo check](https://doc.rust-lang.org/stable/cargo/commands/cargo-check.html)
saves metadata. Its dependencies can still include linked build scripts and
procedural macros. On arm64 macOS at e7dc18653d with this change, each row ran
`cargo check --locked` through DX in its own empty session target, then repeated
it. The compiler cache remained available. Bytes count allocated blocks on
distinct target inodes at exit, excluding shared caches. No repeat grew its target.

| Runtime selection | Cold seconds | Warm seconds | Target bytes |
| --- | ---: | ---: | ---: |
| Default with itertools and collections, libraries and tests | 30.35 | 0.78 | 502,075,392 |
| No defaults, stdlib_micro, library and tests | 27.56 | 0.68 | 287,006,720 |
| wasm32-wasip1 library | 19.00 | 0.66 | 329,506,816 |

Check and Clippy declare 1 GiB for metadata work, twice the largest observed
target rounded up to a GiB, plus the 1 GiB declared-write reserve. This is
an estimate for admission, not a filesystem quota.

A test build that stops after linking (`cargo test --no-run`) produces
proof images. Charge the existing cold proof build estimate (20 GiB,
the size of a multi-profile cold run) plus the same 1 GiB reserve.
This conservatively budgets a whole build even for a single profile.
Execution can create arbitrary additional outputs. It and other
unmeasured code generation keep the build floor. Parse Cargo options
only up to `--`. A libtest argument cannot declare a smaller write.

On Lima at cab230c604, run 68377358 admitted the outer proof with
42,332,397,568 bytes free. The runtime build later saw 25,927,229,440
bytes available. Replaying the runtime plan on that observation admits
22,548,578,304 bytes instead of requiring 26,843,545,600. Slot admission
and the between-gate reserve remain in force while images are sparse.

DX projects the existing pinned SDK for its declared Cargo targets so the
C ABI build script gets the same plan as a runtime proof.
