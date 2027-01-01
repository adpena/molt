# Trunk proof on the farm

The submitting checkout owns the Git identities. Its command executor
classifies bounded metadata queries before launching a guard. Commands
that write evidence retain custody. The farm runs the selected commit.
The queue, runner lock, `last-green`, results and push remain on the Mac.
Linux execution qualifies only its own host class.

## Decision and boundary

`tools/trunk_loop.py run --host bat00 --commit COMMIT --cell ID --cell ID`
transfers an exact Git commit, admits the selected proof commands' prerequisites,
launches a detached host worker and collects its evidence. `collect` resumes
observation after controller interruption. Stage 1 ends with the two named Windows
cells and disconnect survival proved; continuous scheduling and failure routing
are Stage 2, not implicit claims of this implementation.

`tools/cross_hosts.toml` remains the only host inventory. Its typed host records
declare OS, shell, custody root, checkout, launcher and permitted proof commands.
The smoke runner and trunk runner share SSH transport and nonce-owned staging.
No task is a shell command supplied by an operator: the selected commit's
`tools/proof_plan.toml` owns argv, dependencies, budgets and toolchain closure.
Commands run serially on a host; a failed cell retains its result and does not
authorize changing workers, deadlines or selecting another workload.

The canonical checkout is a Git object donor: a run never resets or moves it.
Only provision moves it, to the commit it provisions, and never over tracked
edits ([Provision before testing](#provision-before-testing)). A new detached
worktree is allocated under its custody root for each run. A controller-created
bundle carries the commits the host lacks. The host's object store can already
hold the controller from a previous run even when its canonical checkout is
older. Such a run needs no bundle. For an edit, a resident first parent or
qualified main ancestor provides a closer bundle prerequisite when available.
On a Linux host the bundle import, both worktree registrations and each
worktree removal hold one lock on the canonical checkout
(`under_registry_lock`). `git worktree add` writes a null HEAD into the
registry before the real one. A sibling that walks every ref in that window
dies on "bad object" and reports its bundle prerequisites as not connected
(2026-12-24: a candidate and its base replay prepared `molt-gate` one second
apart, and the base was refused). The lock ends before the run starts.
Provision's network fetch stays outside it: a stalled network must not hold
the registry.
Staging and
worktree identities are retained in a local run record before launch. No source,
toolchain, environment or seal is placed on bat00's exFAT volume. Existing
`E:\\Molt\\trunk` and the hand-written scratch runner are donors for evidence only;
the integrator reconciles and retires them after landing.

## Provision before testing

`tools/trunk_loop.py provision --host NAME --commit COMMIT` automates the
[documented local install](../getting-started.md#local-repo-workflow) at
`COMMIT`. The controller resolves `COMMIT` to a full id and refuses it unless an
`origin` branch contains it. The host fetches that exact commit from the
controller's `origin` URL, the public repository, and checks it out before
`uv sync` and doctor. It never fetches from the farm checkout's own `origin`:
on 2026-11-04 bat00's was an SSH URL, and the fetch waited forever on the
user's key. `GIT_TERMINAL_PROMPT=0` and SSH `BatchMode=yes` make any prompt fail
instead of hanging. A fetch alone
leaves the checkout at whatever commit it held: on 2026-11-04 the macmini's
doctor judged pre-fix code and reported an error that main had already removed.
The farm checkout is tool-owned. Provision refuses a checkout with tracked edits
(exit 2 on POSIX), because doctor would judge them instead of `COMMIT`, and it
never discards them.
After sync, the selected commit projects every supported target to its
exact CPython release. The pinned uv installs those oracles before doctor
with `--no-bin`, leaving user commands unchanged. Tier selection limits
scheduled proofs. Workers can request any supported target. Host-side Python entry points use
`uv run --locked python -B` in the selected checkout. The existing immutable
development-image publisher still owns proof environments and their admission.
Provisioning requires only what the farm cells need. The commands farm hosts run
(`portability.queue.*`, `portability.cargo-custody.*`) declare Python, uv, Rust
and Node; none declares system CMake. Cargo builds AWS-LC with its `cc` builder:
`molt.cargo_execution_policy` refuses AWS-LC's CMake builder and the controls that
would need it. Commands that need the GitHub runner image's toolchains
(`hosted-cmake`, `hosted-clang-cl`, as `portability.headers.windows` does) run on
hosted runners, never on the farm; a test refuses any farm assignment that
declares a `hosted-*` toolchain. So the host prerequisites are git, curl and
clang (the compiler doctor requires); macOS ships curl, so provision checks only
the Command Line Tools there. Provision then runs
`molt doctor --json --strict`: a JSON error report cannot count as a successful
install merely because the report-only doctor mode exits zero. Doctor reports
system CMake and Ninja as warnings, not errors. Only building LLVM from source
(`tools/bootstrap_llvm.py`) uses them, and it refuses at the point of use with
the fix. Doctor's `native` backend readiness needs Cargo and a C compiler, not
CMake. Source-built extensions use the environment's attested Ninja
(`source_extension_producer`, pinned through `uv.lock`), not a system one.

On 2026-11-04 the Intel Mac mini showed why a package manager is the wrong
dependency here. Homebrew made Intel macOS a Tier 3 configuration with no
prebuilt bottles, so `brew install cmake` could not succeed, and nothing needed
CMake anyway.

System packages stay an operator step, except on a WSL gate guest whose
inventory record carries `install_system_packages = true`, the owner's per-host
approval (molt-gate, 2026-11-04). There provision installs the missing packages
of `trunk_loop.WSL_GUEST_PACKAGES` as root inside the guest
(`wsl.exe --user root`) before the user-level install, and reports what it
installed. A second run installs nothing.

For the Linux x86-64 completion cell the owner approved “Yes, install both”
on 2026-12-21 for molt-gate alone. Run
`molt setup --install-completion-shells molt-gate` while the guest is idle.
The Ubuntu 24.04 amd64 package closure pins `fish` and `fish-common` to
`3.7.0-1`, `zsh` and `zsh-common` to `5.9-6ubuntu2` and `libpcre2-32-0`
to `10.42-4ubuntu2.2`. Setup checks apt's simulation and the archives
before dpkg runs. It holds the worker locks through installation and refuses
extra packages, recommendations, upgrades and removals. Use
`molt doctor --completion-shells molt-gate` to verify the package pins and
both shell versions without installing anything.

The owner approved `cargo-modules` and `cargo-llvm-lines` on 2026-12-31 for
molt-linux alone. The host's `cargo_tools` inventory record is the approval and
holds the two versions. Run `molt setup --install-cargo-tools molt-linux` while
the guest is idle. Setup runs `cargo install --locked` on the guest with the
checkout's Rust toolchain, holds the worker locks and writes only to
`cargo-tools` under the custody root. It refuses an empty version. Use
`molt doctor --cargo-tools molt-linux` to verify the versions without
installing anything.

The owner approved Miri on 2027-01-01 for molt-linux alone. The host's
`install_miri` inventory record is the approval.
`config/rust_nightly_toolchain.txt` holds the one nightly. Run
`molt setup --install-miri molt-linux` while the guest is idle. Setup holds the
worker locks, has rustup install that nightly with `miri` and `rust-src`, and
runs `cargo miri setup` in the checkout. rustup does not update itself
(`--no-self-update`), and setup refuses a changed rustup version or default.
When the pin moves, setup first removes each other dated nightly, so the host
holds one. Use `molt doctor --miri molt-linux` to verify the components, the
rustup version and the default without installing anything.

On POSIX hosts, a prerequisite that is still missing is named with its own fix,
and provision exits 2. It never prints a blanket list that asks for an install
the host already has. On macOS the Command Line Tools provide the compiler and
git. Their presence test is `xcode-select -p`, because `/usr/bin/cc` and
`/usr/bin/git` are shims that exist without them. Their installer needs the
owner's GUI consent, so it stays an operator step. On Windows provision checks
git and the MSVC Build Tools through the same vswhere query that builds use
(`molt.platform_toolchain.visual_studio_installation`), and like it requires
exactly one selected installation. Builds construct their own MSVC environment,
so no developer shell and no `cl.exe` on `PATH` is needed. Windows farm hosts are
x86_64 only: the query names the x64 component, and an ARM64 host would need the
ARM64 component in `config/llvm_toolchain_arches.toml`, so provision refuses it.

Provision installs the pinned uv (`tool_releases` `uv.version`) into its own
directory, `<custody_root>/bootstrap/uv/<version>/`, through the official
installer with `UV_UNMANAGED_INSTALL` set to that directory. That mode writes only
the directory: it edits no `PATH` or shell profile and installs no self-updater.
It installs whenever that directory's uv is absent or reports another version,
on POSIX and Windows alike, and every run re-reads `uv --version`. So an
interrupted install converges on the next run. The installer is the release's
own versioned script (`astral.sh/uv/<version>/install.*`), fetched over HTTPS.
The POSIX script checks the archive's SHA-256 only when `sha256sum` exists, and
the PowerShell script does not check it; this is the same trust the documented
local install grants. The toolchain contract admits only the pinned version,
and an older uv cannot install the pinned Python patch release: on 2026-11-04 the
macmini's uv 0.10.9 failed with "No interpreter found for Python 3.12.15".

The farm never uses the user's own uv (`~/.local/bin`). Other projects on a farm
host run that binary, and Windows cannot replace a running `uv.exe`: on
2026-11-04 bat00's long-running `fleet` agent held uv 0.13.1 open, the installer
failed, and the worker then failed the contract `^uv 0\.13\.6\b`. Replacing that
binary would also change another project's tool. A new pin installs beside the
old one, so provisioning never replaces a running uv. `tools/trunk_loop.py::bootstrap_uv`
is the one authority for the path. Every farm command names it: provision, remote
commands, the POSIX, CIM and WSL worker launches, and the worker's own children. A
CIM-created Windows process inherits the user's registry `PATH`, not the SSH
session's, so a bare `uv` there would select the user's binary. Every farm shell
(provision, remote commands, launches) and the worker put the pinned directory
first on `PATH`, then `~/.cargo/bin`: proof commands run `uv` by name, and rustup
installs with `--no-modify-path`, so a CIM worker's registry `PATH` may lack
Cargo. Before its first test the worker refuses unless `PATH` selects the pinned
uv (`require_pinned_uv`), naming the provision command to run.

Each run's controller names its own pin, and a worker lives for one run, so a
pin change reaches the next run with no restart. The WSL guest installs under its
own Linux custody root, never under `/mnt/c`. The cost of isolation is about
40 MB per host per pin, even where the user's uv already matches. Old pin
directories stay until an operator removes them.

`molt-gate` is Linux x86_64 behind bat00's Windows SSH endpoint. Scripts enter
`wsl.exe -d molt-gate -- bash -s` through stdin, avoiding Windows re-quoting of
POSIX scripts. Binary files travel through tar on stdin and literal `cat`
collection, under the same guarded SSH owner. Its worker runs under its own
`wsl.exe` client ([WSL instance lifetime](#wsl-instance-lifetime)); the declared
`vmIdleTimeout=-1` must already match before provisioning.

The inventory declares the WSL VHDX's C: identity, 120 GiB disk budget, 24 GiB
memory, 4 GiB swap and a minimum 20 GiB proof-build headroom. Admission verifies
the distribution's registered VHDX path and reads free space through `/mnt/c`,
never the virtual ext4 free-space report. A mismatched Windows profile stops
before installation. Root used bytes (including Cargo/uv caches) plus 20 GiB
build headroom must fit the cap. If the virtual disk differs from the cap or
there is a pending maintenance marker, provisioning refuses. The farm operator
stops admissions, drains farm and interactive sessions, and performs the
resize, trim and compaction offline. The operator clears an existing maintenance
marker after successful compaction. A subsequent provision verifies the cap
and marker before installation.

The reviewed [WSL 3.0.3 resize implementation, lines 1813-1870](https://github.com/microsoft/WSL/blob/3.0.3/src/windows/service/exe/LxssUserSession.cpp#L1813-L1870)
checks that the VHD is detached, resizes ext4 first when shrinking, ejects it,
then shrinks the VHDX. Windows' unsafe-size flag follows the successful ext4
resize: Windows cannot itself validate ext4's safe minimum. The
[client, lines 902-976](https://github.com/microsoft/WSL/blob/3.0.3/src/windows/common/WslClient.cpp#L902-L976)
routes `--resize` and `--compact` separately.
[Compaction, lines 1873-1922](https://github.com/microsoft/WSL/blob/3.0.3/src/windows/service/exe/LxssUserSession.cpp#L1873-L1922)
uses the registered disk and offline discard before VHD compaction. Provisioning
also runs `fstrim -av` as root before stopping and compacting the distro.
Unknown WSL versions are refused before disk mutation. This implementation
supports shrinking, so no used-bytes-only substitute is needed.

## Remote landing gates

### Farm run lifecycle

The requester binds the controller, source commit and tree, host inventory,
purpose and selected gate inputs. Routing, launch, collection and retirement
use the admitted inventory. Admission names any missing capability. Each
transition has one owner.

Before launching a remote gate the requester arms its detached retirement
supervisor. It holds the starter lease through collection. On release, even
after SIGKILL, the supervisor collects any outstanding result and retires the
stage after durable transfer. It records its log and exit status under the
run's `retirement` directory. The staged commit, tree and request digest bind
the result. Only publication checks that the local source is still current.
On 2026-12-14 local edits caused the driver to reject a successful 3,509.946184 s
measurement at 4fefcea0c8 after transfer.
The run's collector lease excludes archive transfers and retirement from
each other. Failed or abandoned cleanup remains in the run record for
`trunk_loop retire --host HOST` to retry outside the landing path.

| From | To | Writer and condition |
| --- | --- | --- |
| Request | Refused | The requester cannot bind the inputs or admit a host. |
| Request | Preparing | The requester records the pinned inputs and selected host. |
| Preparing | Launched | The launcher records the OS acknowledgement for the run. |
| Preparing | Abandoned | The launcher or recovery owner proves that launch was never attempted. |
| Launched | Launched | The worker names the holder it queues behind in `try-phase.json` (waiting). |
| Launched | Leased | The worker acquires the eligible slot and records its number while holding the flock (admitted). |
| Leased | Running | The worker admits capacity once and starts the selected gates (running). A gate group that queues for its lease reports waiting again. |
| Running | Terminal | The worker records success, candidate failure, an unproven result (a post-submit gate that its class cannot hold did not run) or infrastructure failure after the execution tree closes. |
| Terminal | Collected | The collector validates the request, source and evidence bindings and records the outcome. |
| Preparing or Launched | Collected | The collector validates terminal evidence after a lost launch acknowledgement. |
| Launched, Leased or Running | Vanished | The collector confirms the worker and its execution tree closed without a terminal record. |
| Launched, Leased or Running | Cancelled | The cancellation owner binds the nonce-owned OS service and stops its execution tree. |

Numbered builds take the first free worker lock in ticket order with a
finite head start by purpose. No slot number belongs to a purpose. A worker
owns its lease until closure. A whole-device free-space change cannot tell
what either of two concurrent runs wrote. Placement and admission use no
such history. [Storage authority](storage_authority.md) owns the backing
and workspace bounds. Collection and cancellation serialize on the run record. Recovery
validates the host and nonce-owned service before stopping a worker.

If main moves at submit, the integration driver prepares a new candidate.
Previously passed gates carry only when their declared inputs match. A changed
input or selection reruns the affected gate. A failed batch bisects at its
stack boundaries. Postsubmit qualifies the newest published tree using the diff
from the last green tree. Only a green verdict advances that baseline.

Linux workers run in a nonce-named user service with `ExitType=main` and
`KillMode=control-group`. Worker exit stops the whole service, including a
cache daemon started by a cold Cargo gate. Systemd bounds the service,
including slot admission and any gate, to 12 hours. A launched run ends that
long after its launch; any start polls it once past that end.
The process entry point also starts and waits for that same service when a
pinned controller launches the worker directly. It preserves the controller's
original process acknowledgement. This lets a landing test a candidate's
worker under main's controller.
Before running commands the worker stores its held slot flock in that service
and publishes the build slot number or null for independent work. The manager keeps the flock through
service stop, including while stopping descendants that closed their inherited
descriptor. WSL keeps its client waiting for the service. The service
state decides retirement of its own stage and worktrees.
The service publishes the terminal receipt after its worker tree stops.
Collection accepts it after the service stops. Cancellation
uses the nonce-owned service's stop operation. Native Windows and macOS
retain their runs if a cancellation would need to signal a process.

A numbered Linux build on a host with a declared slot image verifies the
mounted loop device and its backing image against the inventory. It puts
Cargo, closure projections, DX scratch and temporary files in the service's
private directory on that filesystem. The directory name is the full
stage nonce. TMPDIR uses the run's DX scratch container so the judge's
Unix socket uses 95 bytes on WSL and 101 on Lima. Stacking the service name, artifact
key and checkout key used 135 and 141 bytes against Linux's 107 usable
bytes. DX retains the checkout key for its own scratch allocations.
ExecStopPost removes that directory
after the last descendant stops. Publication precedes removal so an interrupted
removal cannot hide the receipt. Collection retries retirement after service stop.
Unnumbered work keeps its stage-owned target. Previously indexed slot
targets remain under the farm collector. Windows and macOS lack this farm
lock handoff. Their slot targets and
launched run allocations stay outside automatic farm reclamation.

The inventory declares eligible purposes. `tools/trunk_landing.farm_platform`
identifies the OS before gate selection. `place_run` then applies the
[placement policy](host_capacity.md#farm-placement-and-admission) to the
actual gates. Both Linux hosts accept prechecks, including the try run of
`land --fast`. Worker commands and measurements go to the aarch64 guest
only. A proof cell sent to the x86 host by name still runs there
(HF-1475). The x86 host alone has
the batch landing and postsubmit cells. A try run placed on the aarch64 Lima
guest proves aarch64; its x86 cell comes from postsubmit. Only the
workstation owns merge, publication, queue records and lane retirement.
Consumer importers require an exact committed tree.

Run a worker proof with
`tools/trunk_landing.py exec --repo <checkout> [--toolchain NAME] -- CMD`.
Declare `--measurement` for measurements. Use `--cargo-target-access none`
for a toolchain probe with no target writes and `isolated` for an independent
build. An undeclared Cargo command requires a shared target. The worker proves
the submitted commit even if the submitting checkout advances. The controller prints the
placement and collected log directory and publishes nothing.

For each portability cell, match the executor OS and architecture from
`tools/cross_hosts.toml` and the Python minor from `.python-version`. On
2026-12-18 OS-only routing admitted an x86_64 cell on aarch64. On 2026-12-21
run `811a05d7` deferred two Linux x86_64 gates on macOS before farm placement.
`GateConfig.farm_share` now separates the farm trials before local admission.
`place_run` ranks only hosts that admit the whole share. The candidate and
base run on the same farm host. A busy host is a wait with its own bound,
outside the run budget ([Wait and run](landing_queue.md#wait-and-run)).
If a selected cell has no eligible executor, precheck reports the missing
requirement and owner and cannot certify the landing. One case differs (owner,
2026-12-25): `trunk_landing.silent_hosts` finds no machine at the address of
any host of the cell, in two probes some seconds apart. `land --fast` then runs
all other gates and names each gate of that cell, with the silent host, as
unproven in the receipt and the commit. The next postsubmit run after the host
returns selects the gate again, because last-green has not moved. Nothing
starts that run by itself, and HF-1130 owns a last-green that moves past a
deferred gate. A host that refuses, or is busy, slow or failing, is not silent.
A DNS or network fault of the workstation looks the same as an absent host. A
forced landing admits no deferral, and a receipt that names one is not reused.
The current Linux
portability cells all fit on molt-gate. A farm share requires one host.

The Mac serializes the farm's `SelectedGate` values and their
toolchain union. The trunk runner transfers the exact commit, then the Linux
worker prepares those gates through the normal `GateConfig` and
`run_selected_gates` authorities. A missing remote prerequisite of a routed gate
still refuses the run; it cannot silently drop a gate or retry it locally. The worker has no publication operation. The collected
receipt binds the commit, tree, clean state, exact request digest, admitted
toolchains and all selected outcomes. The Mac verifies that binding and checks
its own source again before its existing push boundary. Candidate failures stay
candidate failures; unavailable hosts, unknown completion and incomplete receipts
stay infrastructure failures. Transport logs, per-gate streams and executor
receipts remain in the trunk run's evidence custody. This opt-in changes the
execution platform to Linux; it does not prove platform-specific Mac obligations.

Postsubmit uses the same placement policy and
every gate the farm OS admits runs on the farm with keep-going (the request's
`keep_going`), so one red run still reports all of main's failures, and the Mac
runs only the gates bound to its own cells. The farm's gate logs and JUnit are
copied to the run's `farm/` directory, an evidence root every postsubmit reader
inventories (`gate_evidence_directories`), so failing tests, retried flakes and
revert suspects come from both shares. A farm failure makes the run red after the
Mac share finishes. Measured motivation (2026-11-29): one postsubmit of 3952c10d1
spent 23,156 gate-seconds (about 4 hours wall) on the CPU-saturated Mac while
molt-gate's 24 cores were idle.

A Linux shared writer takes a numbered grant. Its Cargo target lives
under its nonce-owned stage. Kache and the content-addressed product
store remain shared under the artifact root. A build never opens an
earlier worker's mutable target. See the [restore trials](storage_authority.md#disposable-builders).
On a measured shortfall the collector tries one host-wide flock and exits
successfully if it is held. It first retires idle shared-stdlib generations
on the short volume, in last-use order. The canonical generation directories
record publication and reader use. Native links and shared-image construction
hold the archive generation's shared lock through linker exit. The collector
reads flat metadata and acquires the prune and exclusive publication locks
before removal.
It measures free space after each retirement. Under pressure it retires
bytecode mirrors of absent farm worktrees without walking live checkout caches
and lets the build-record store trim entries at its usual retention age and cadence.
Recorded farm scratch is eligible when its checkout owner is gone, its use
stamp is idle, and its guard and use locks are clear. Eligibility uses the
record and stamp. A Linux run owns its private target, so a slot's
resident target has no writer; the admission probe that holds an idle slot's
lock retires it before free space is measured. The collector measures free
bytes after collection. Only a measured Lima backing deficit calls for
`fstrim` on the filesystem holding the farm's custody root, so the Mac can
reuse those blocks from the sparse VM image. The previous slot locations are
outside this collector's custody. Existing guarded-controller cache retention remains enabled;
its budgets cover classified evictable entries, not a hard quota on all Cargo
outputs. Reuse and retention qualification on the live hosts remain separate
from this path selection. Existing hand-made environments remain in custody
until the replacement passes on their host.

Lima backing-volume admission discards guest free blocks after a measured
shortfall. If the Mac still lacks space, the exact staged controller runs the
command-free collector against the remaining deficit. A fresh Mac measurement decides whether
staging can start. Gate code runs from exact staged checkouts. Explicit host
provisioning checks out its selected commit before running doctor.

The selected command and dependency closure supplies required toolchains.
The worker probes their pins with the same policy used by `molt doctor`,
using the selected child interpreter and PATH before taking an integration
or worker slot. Farm exec uses the same executor as a landing, which projects
admitted toolchains into each gate and records gates whose providers were refused.
A standalone proof cell requires its entire closure before execution.
Retirement accepts a closed Linux service's
explicit pre-slot refusal when both the terminal receipt and stage agree that
it acquired no slot. Use `molt doctor --strict` in the worker environment and
`molt setup` for provisioning instructions.
Persistent Linux volumes also need the unique filesystem UUID mapping required
by [durable file identity](durable_file_identity.md). WSL images without
`/dev/disk/by-uuid` cannot run guarded doctor/proof commands. Under the
2026-11-04 correction, provisioning declares `[boot] systemd=true` in
`molt-gate`'s `/etc/wsl.conf`, preserving other sections and publishing only
changed bytes. This follows Microsoft's
[documented WSL systemd mechanism](https://learn.microsoft.com/windows/wsl/systemd#how-to-enable-systemd).
If systemd requires a distribution restart, provisioning asks the farm
operator to stop admissions and drain the distribution first. Provisioning
and proof-run admission wait for udev
and require the root filesystem's real `/dev/disk/by-uuid/<UUID>` block-device
mapping. A missing or mismatched mapping refuses with its path before install
or proof staging. The systemd/udev packages are host prerequisites; no UUID link
is fabricated. The [durable-identity contract](durable_file_identity.md) retains
udev as the persistent Linux custody prerequisite; HF-761's review rejected
`O_PATH` ioctls and a truncated statfs ID as replacements for that authority.
A proof run admits the WSL profile and guest once per guest state: one round
trip reads the distro instance (boot id and PID 1's start), the root device's
size, the change times of `/etc/wsl.conf` and dpkg's status, and the key the
last admission stored under `remote_dir`. A key over those facts and the
inventory row that matches skips the 20.7 s admission; any change re-admits.
The disk-headroom check runs on every run (`trunk_loop.admit_wsl_host`).
The inventory also selects the two short, disjoint fixture-output roles that
`ci.yml`'s portability setup supplies. Each run exclusively claims a child and
admits it through `proof_queue_pkg.cargo_output_layout.declare_root` before tests.
Neither the toolchain closure nor DX's general scratch defaults declare these
native fixture roots; their absence is harness failure, not a product red.
This does not claim whole-suite product preparation (HF-586); future cells must
declare their actual product dependencies in the proof plan before selection.

Non-bootstrap tools use **controller-seeded pinned archives** where the earlier
farm runs established incomplete host certificate chains. uv is installed by
its official host installer and is never seeded. The host describes each
selected asset and verifies whether its exact installation is available. The
worker verifies resident installations again before executing any gate. The
controller seeds missing tools by pinned SHA-256 and size through the same
size/digest/publication boundary as an HTTPS download. An installation that
changes between description and admission yields an infrastructure refusal. No
certificate checks are disabled or system settings changed. This removes the
farm's dependency on its incomplete OpenSSL chain construction for github.com.
An explicit host download remains available through the existing verified HTTPS
path and exact pin; it is not a retry after a failed seed. OS verification would
repair chain building for unrestricted host downloads, but requires a separately
admitted dependency before bootstrap and does not provide offline input custody.

## Execution and evidence

One launcher interface uses a new session on POSIX and
`Invoke-CimMethod Win32_Process.Create` on Windows. CIM starts outside the SSH
session's job, so closing or killing the SSH client cannot terminate the worker.
A WSL guest uses a third launcher, `wsl-session`; the inventory admits it exactly
for hosts with `wsl_distribution`.

### WSL instance lifetime

In WSL 3.0.3 a distribution instance lives only while a Windows client process
is registered with it. Linux processes, sessions and systemd units do not hold it.

- Each `wsl.exe` call creates or opens the instance and registers the calling
  Windows process with the instance's lifetime manager, unless the idle timeout
  is negative
  ([LxssUserSession.cpp, lines 2774-2792](https://github.com/microsoft/WSL/blob/3.0.3/src/windows/service/exe/LxssUserSession.cpp#L2774-L2792)).
- When the last registered client exits, the manager arms a timer for that
  timeout; a new client cancels it. When the timer fires with no client, the
  termination callback runs
  ([Lifetime.cpp, lines 106-116, 212-228 and 242-298](https://github.com/microsoft/WSL/blob/3.0.3/src/windows/service/exe/Lifetime.cpp#L106-L298)).
- The callback stops the instance when no client is registered, with a
  non-forced request
  ([LxssUserSession.cpp, lines 3714-3735](https://github.com/microsoft/WSL/blob/3.0.3/src/windows/service/exe/LxssUserSession.cpp#L3714-L3735)).
  Guest init refuses that request only for an in-use Plan 9 file. With systemd
  as boot init it runs `systemctl poweroff`, then `reboot(RB_POWER_OFF)`
  ([init.cpp, lines 2822-2906](https://github.com/microsoft/WSL/blob/3.0.3/src/linux/init/init.cpp#L2822-L2906)).
- The timeout is `.wslconfig` `[general] instanceIdleTimeout`, default 15,000 ms
  ([WslCoreConfig.h, lines 275 and 340](https://github.com/microsoft/WSL/blob/3.0.3/src/windows/common/WslCoreConfig.h#L275-L340));
  each WSL2 instance receives it at creation
  ([WslCoreVm.cpp, line 1337](https://github.com/microsoft/WSL/blob/3.0.3/src/windows/service/exe/WslCoreVm.cpp#L1337)).
  `[wsl2] vmIdleTimeout` (lines 255 and 339) governs only the utility VM.

This explains the 2026-11-04 loss. A guest-side new session held nothing, so the
instance stopped about 15 s after a collector probe's `wsl.exe` exited (it
polled every 20 s), and the next probe booted a new instance. The worker is the
held object, so the worker owns the hold. CIM creates
`wsl.exe -d <distro> --exec /bin/sh <stage>/launch.sh` outside the SSH job.
`--exec` splits the rest of the command line with `CommandLineToArgvW` and runs
no shell
([WslClient.cpp, lines 1658-1663 and 1822-1842](https://github.com/microsoft/WSL/blob/3.0.3/src/windows/common/WslClient.cpp#L1658-L1842)).
The launcher admits only words that need no quoting, and the POSIX script
crosses as a stage file through the binary tar transfer. The script redirects
stdin to `/dev/null` and its output to `worker.log`, publishes the worker's
identity, then `exec`s the worker. The registered client therefore lives exactly
as long as the worker; after the worker exits, the normal idle timeout applies.
No `.wslconfig` key changes: `instanceIdleTimeout=-1` would keep every
distribution alive with no worker, and the source shows that a held client is
enough.

### Worker standard streams

A worker owns real standard streams before it loads repository authorities:
stdin reads the null device, and stdout and stderr append to its stage
`worker.log`. The POSIX and WSL launchers get this from
`exec </dev/null >>worker.log 2>&1`. A Windows worker is created by CIM
`Win32_Process.Create`, so it starts without valid standard handles, and
`os.dup2` rebinds only the C runtime descriptors. A `subprocess` child started
without explicit stdio still duplicates the invalid OS handles and fails with
WinError 6. On 2026-11-04 the bat00 worker lost `sys.stderr` this way and vanished
without a receipt. So `bind_standard_streams` also points the OS standard handles
at the rebound descriptors (`SetStdHandle` with `msvcrt.get_osfhandle`) and
rebuilds `sys.stdin`, `sys.stdout` and `sys.stderr`. This matches CPython's
`subprocess`, which reads `GetStdHandle` for any stream the caller leaves unset.
PowerShell redirection stays excluded because it re-encodes output as UTF-16.
`bind_standard_streams` is the one authority for a detached Windows Python worker.
A sibling such as `tools/calib_daemon.py`, which uses bare `dup2`, must call it
before it can run under CIM. The log descriptor is inheritable, so a grandchild
that outlives the worker (a build-cache daemon, for example) keeps `worker.log`
open. Stage retention must tolerate that. `worker.log` is diagnostic bytes in each
writer's own encoding, not decoded evidence.

### Worker liveness

On Linux and WSL the collector observes the nonce-owned user service and
then reads `terminal.json`. Native macOS and Windows collectors observe their
own worker's identity through `ps` or CIM before reading the receipt. A
closed worker with no receipt leaves `worker.log` and a `vanished` record. A
launch without an acknowledgement or terminal receipt fails as unknown. An
active service without a receipt stays unknown (exit 3 with `--no-wait`).

`trunk_loop cancel --record RUN --reason TEXT` takes the nonblocking collector
lease. The Linux or WSL user manager stops the exact nonce-owned service and
its cgroup before the caller records `cancelled`. Native macOS and Windows
retain the run if they lack a terminal receipt. A receipt that arrived first
is collected. A verified result that refuses admission closes the run with
`result_refused`. A transport or archive error retains the launched record.

While a collector holds the lease, `cancel` only leaves a request that the
collector reads at its next round. A collector that never reaches its next
round therefore made `cancel` do nothing (HF-1456, 2026-12-24: directory
system calls of six collectors never returned, for 34 minutes). No thread can
interrupt a system call, so the bound is the process: each round of a waiting
collector has `STALLED_ROUND_S` (1,800 s; one observation and one stop take
about 1,130 s at worst, and a cancelled cell run that also pulls its log and
retires could reach about 3,180 s if nearly every retry failed just before its
timeout). A watcher thread ends the
process with status 1 when a round outlasts it; it writes every thread's stack
to descriptor 2 and does not wait more than 5 s for that write. The OS then
frees the leases and the run stays launched on its host. The retirement
watcher, which waits on the starter lease, collects or cancels it; `cancel`
by hand works again.

The exit runs no `finally` block. A landing is this same process, so it
leaves no stop row, its candidate and base runs keep their farm slots until
the retirement watcher closes them, and its `molt-landing-base-*` worktree
stays registered. Still without a bound, and so still able to hold the lease:
`transfer_for_record` before the first round, the archive copy after the last
one, and final retirement.

The collected terminal receipt records `slot_acquired_at` before worker
provisioning. Compare it with launch and the first gate's start to measure
the slot wait and the subsequent preparation separately. An admission that
stopped before taking a worker slot records a null timestamp.

Each request carries a `FarmPurpose`. The [priority rule](landing_queue.md#farm-priority)
bounds overtaking at the numbered target queue. A run without a shared writer
holds a shared service lock so maintenance still observes it. Only landing
and precheck hold the integration lock, acquired before a target.

Admission is cooperative: each run takes its slots with its own
controller's code. A design that had main's code admit every run, from a
worktree the run itself launched (shelved 2026-12-08 at `b4bff9670e` on
branch `host-admit-7d9`, which is kept as `refs/archive/20261212/host-admit-7d9`
since 2026-12-12; its later review iterations, read that day from
consumer-gate probes, add nothing beyond this paragraph), failed four
reviews. Each pass
closed one run-supplied input and exposed the next: an unchecked nonce
(`a/b`) moved the lock directory to a fresh one with every slot free; an
unchecked host name gave a relative stage and the launch directory as the
lock directory; and a landing on a host without its controller always
refused, because admitter and controller were one commit. The root is that
the run chooses which checkout's admitter it launches. Enforced admission
needs a party the run does not start: an admitter resident on the host.

### Process and evidence custody

The farm worker reuses `tools.detached_execution._exec_wait_rc` for proof-driver
waits and managed-state leases. Its unresolved-child outcome retains the host
lease and publishes no terminal completion, matching that authority.
The worker redirects binary stdout/stderr directly to `run.log`, writes `cmd`,
per-cell `rc`, JUnit and the canonical proof receipt, then publishes terminal
status last. The controller records launcher acknowledgement separately from
completion; missing terminal evidence is unknown, never success. Collection
retains original bytes and hashes in
`<artifact-root>/evidence/trunk-loop/<commit>/<host>/<cell>/<run>/`, preserving
older results. Recoverable records name exact remote allocations. Nothing
deletes resources while process closure is unknown.

The run checkout is retired after collection and the archive holds only
`stage/<cell>/`, so the worker copies each command's declared evidence outputs
(the paths in the receipt's evidence snapshot) into `stage/<cell>/evidence/`
before it publishes the archive; the snapshot digests verify the copies.

### Periodic cells and `--if-idle`

A farm family (`executor = "farm"` in `tools/proof_plan.toml`) names no GitHub
workflow, job or runner: trunk_loop's stage archive and `collect` are its
evidence transport. The instruction signal (`instruction_signal`,
`tools/PERF_AUTHORITY.md`) is the first. Its driver is the blocking
`trunk_loop.py run --host molt-gate --commit HEAD --cell
performance.instructions --if-idle`, issued from the clean main checkout after a
fetch (`--no-wait` never collects or retires). `--if-idle` reads the host's
`trunk-worker.lock` with the disk-maintenance probe (`flock -n "$lock" true`)
before it retires earlier runs or stages anything; a held lock prints "busy;
nothing staged, not measured" and exits 0. A lock race lost after the probe is an
ordinary run that ends `INFRASTRUCTURE`. Landings never wait for or read a
periodic cell. Automating the trigger is a follow-up (HF-222, F1).

Run-record schema v2 removes the inventory interpreter field. Schema v3 adds
the acknowledged worker identity. A retained record stays with the exact
controller of its own version, named in that record; no later schema silently
reinterprets its host contract.

JUnit and pytest duration reporting are diagnostic additions through the pytest
environment; they do not change selectors, workers or timeouts. Canonical proof
receipts remain the source of guard outcomes. Stage 2 will consume
`ci_triage --junit --json` as its only JUnit failure parser, adopt HF-422's
completion/guard/policy/parent-key corrections, and propose `ledger_edit.py`
commands plus owning-lane input files. There is no automatic revert.

## Reconciliation and prior art

The parked postsubmit donor `37e82b522c34` supplies useful exact-source and
single-runner concepts; its revert policy and landing-policy edits conflict with
the owner-approved fix-forward workflow and are not imported. The triage donor
`c527e1af3aaf` and its owning design remain preserved for Stage 2; importing its
second JUnit parser or uncorrected review-v2 behavior would duplicate authority.

- [LUCI Swarming bots](https://chromium.googlesource.com/infra/luci/luci-py/+/HEAD/appengine/swarming/doc/Bot.md)
  separate task custody from execution and retain a content-addressed cache
  across tasks. Stage 1 borrows that separation without deploying a service.
- [Chromium sheriffs](https://www.chromium.org/developers/tree-sheriffs/) and
  [Sheriff-o-Matic](https://chromium.googlesource.com/chromium/src.git/+/28cd42b49b5f93a409d6daf04e8258d569e8ff47/docs/sheriff.md#sheriff_o_matic)
  group actionable failures for owners; proposed ledger edits serve that role.
- [Observed inputs and content identity](observed_inputs.md) owns the
  postsubmit role and its prior art (TAP, LLVM). Here a red keeps its commit and
  parent identity instead of blaming the latest author, and no culprit claim
  follows from a single failing run.
- [Rust bors](https://forge.rust-lang.org/infra/docs/bors.html) separates merge
  ownership; [crater](https://github.com/rust-lang/crater) compares explicit
  experiments and records platform limitations. The farm does not own landing.
- [Bazel repository cache and distdir](https://bazel.build/run/build#repository-cache)
  reuse hash-identified downloads, as the seeded archives do.
- The owner's [Spawn write-up](https://x.com/jsnnsa/status/2115623382721126826)
  (2026-10-29 dispatch: trunk every 15 minutes, fix-forward, judges) informs
  Stage 2's bounded cadence and routing. The original URL was located through a
  secondary index, but its body was inaccessible to the research client; those
  details remain owner-provided requirements, not independently verified claims.

## Proof obligations

Provisioning tests use fake transports for each inventoried OS, reject settings
drift and insufficient physical headroom before installation, and execute the
POSIX script twice against fake tools to check that an existing installation
does not reinstall prerequisites or clone another checkout. Fake-tool runs cover
the macOS host with and without the Command Line Tools (no package manager, no
CMake), the per-tool report, and the pinned uv's installation into its own
directory with its convergence check. Each fake host also holds a user uv first
on the shell's `PATH`; the tests fail if provisioning runs or rewrites it. They
also require the checkout of the provisioned commit before `uv sync` and doctor.
The provision script, remote commands and the WSL launch must put the pinned
directory first on `PATH`, never `~/.local/bin`. Provision must refuse tracked
edits and an unpublished commit before touching the host. The worker's
`require_pinned_uv` must refuse a `PATH` whose first uv is any other binary. A doctor test proves missing
CMake and Ninja are warnings, not errors. A child-process
test proves the standard-stream contract on POSIX: the worker's and a
default-stdio grandchild's output reach `worker.log`, and stdin reads EOF. The
Windows `SetStdHandle` path is covered only for call order by an injected fake.
The real proof is a live bat00 `portability.queue.windows` run whose CIM worker
spawns default-stdio children and reaches a terminal receipt.

Unit controls must reject corrupt, truncated or substituted archives without
network access or publication; execute a real POSIX detached child across parent
exit; and verify Windows CIM command quoting and failure acknowledgement against
its public API. The real bat00 disconnect experiment is the Windows lifetime
oracle. Liveness tests run the real launch script and probe on the local POSIX
OS: the published identity equals a later probe while the worker lives, and it
is gone after exit. Fake transports check that a restarted distro, an absent
process, a zombie, a reused pid, or a missing identity fails the collector on
its first round trip, with retained evidence and no sleep. They also check that
a published receipt wins over an exited worker. The live oracle on molt-gate
launches `portability.queue.linux`, ends the launching SSH session, waits past
the instance idle timeout with no other client, and collects the terminal
receipt. Both named proof cells must return source-bound receipts, even when the
tests are red. No broader suite or repeated matching PASS is required here.
