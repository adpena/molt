# Molt release authority

Molt has one release pipeline: `.github/workflows/release.yml`. A release is an
existing exact `v<project.version>` tag at a landed source revision. Dispatch the
workflow from that same tag, with an existing unpublished draft containing only
`molt-release-exit-<source_sha>.zip`. Tag pushes do not publish releases. The
workflow rejects a branch dispatch, a dirty tree, duplicate drafts, moved tags,
or a source different from the workflow's signed GitHub identity.

Artifact reproducibility and the native/WASM installation smoke tests are necessary,
not sufficient, for semantic release acceptance. The
[stable v1.0 milestone](../ROADMAP.md#first-release-milestone) requires
current-revision end-to-end evidence for the declared verified subset on LLVM,
native and WASM, including Python API, C-API/ABI and ecosystem consumers across
every advertised version/OS/architecture/backend/profile cell. Missing, skipped or
diagnostic-only cells do not count as passes. The packaging workflow below does
not currently establish that complete acceptance matrix by itself.

The semantic evidence authority is `tools/release_exit_gate.py`, which verifies
the source-addressed evidence bundle. It reads the ledger and project version at the
bundle's Git commit and records every open finding. Stable releases require E1, E2, every
E3 coordinate, all four E4 criteria and a closed ledger. For 0.x, only the Tier 1 E3
coordinates and the four E4 criteria are admitted. Unclassified and v0.1-blocking
rows hold the release. An invalid ledger or unreadable version stops assembly.
The original ZIP is admitted before builds, pinned by digest and reverified in the
signing checkout. Both lines authenticate the E3 receipts and published subjects.
Stable indexing additionally authenticates the green H0 phase exit for that source.
The [public contract](../docs/spec/PUBLIC_CONTRACT_V1.md#versioning-and-release-gating)
defines the corresponding release claims.
The current verified-subset
coordinates and scientific witness also do not establish complete public/C-API
coverage, browser execution, or determinism across every advertised profile.
The [v0.1 claim](../docs/spec/PUBLIC_CLAIM_V0_1.md) identifies the surfaces required for the preview.

Candidate wiring must run both independent native generations and both runtime
inventories, and pass their four roots to the assembler. The two invocations
establish build independence; equal receipts alone cannot distinguish a copied
secondary output from a second build. The structural pipeline below defines
this complete contract.
The verified-subset policy requires LLVM, native and WASM with both `dev` and
`release` guest profiles. Declared coordinates do not establish passing coverage.
Execution receipts bind source, reference/toolchain/CI identities and selected
profile labels, but omit the actual Molt compiler digest/profile/features and
selected runtime cell or generation identity. Candidate smoke execution cannot
replace that semantic chain. Bind observed build diagnostics and runtime
inventories through verified-subset receipts and candidate admission before claiming that
the semantically qualified compiler and runtime are the ones shipped.

Wheel production currently yields release assets; no PyPI upload stage is
wired. Registry publication, package-manager availability and native OS binary
signing/notarization need their own delivery evidence. Semantic H0
authentication and supply-chain attestations remain distinct mandatory gates.

Runtime-cell materialization and verified-subset execution also need measured
campaign capacity within their current job budgets (ninety minutes and six
hours respectively). This is a scheduling and product-latency obligation, not
permission to omit cells or raise every timeout without diagnosis.

## Structural pipeline

1. `config/release_targets.toml` generates the release target matrix;
   `config/release_supply_chain.toml` owns downloaded tool URL, digest, and size
   pins. The plan selects the required source-bound evidence and host matrix by release line.
2. One Linux job builds the package wheel, the Python payload every platform
   wheel projects. It builds twice from independent `git archive` exports and
   admits exactly one byte-identical wheel. The build skips the launcher's
   setuptools-rust requirement and the wheel is never published: each platform
   wheel adds the bundle's native launcher as its `molt` command (HF-250).
3. Every selected target independently builds `molt-worker`, the production compiler,
   `molt-wasm-facts` and the native `molt` launcher twice through
   `tools/release/native_build.py`.
   `build_compiler.py` is its public entry point. Each invocation materializes
   the exact Git snapshot, uses a fresh Cargo home and target directory, pins
   the native compiler/linker executables, strips ambient build overrides and
   checks source and tool identities again after building. The worker uses
   `release-output`; the compiler, WASM facts tool and launcher use the independent
   `release` profile. Each output publishes its four binaries and `native-build.json`
   atomically; an existing output cannot be reused or replaced. Candidate
   admission requires different output roots, equal location-neutral receipts
   (source inventory, epoch, target, profiles, features, native tool bytes and
   the admitted LLVM SDK input identity),
   matching binary architectures, and byte identity for all four binaries.
   Build Python uses the existing runtime identity admission and is checked
   again before publication. The installed consumer binds its worker bytes and
   shipped source inventory back to the admitted native receipt. Native-build
   receipt v7 retains the pinned LLVM release, policy-source digest, exact static
   archive closure, configuration executable and captured SDK resource identity.
   Source and release compiler builds share the same SDK admission owner. The
   production feature tuple includes `llvm` with `llvm22-1-no-llvm-linking`;
   llvm-sys owns its C wrappers and the admitted Molt link plan owns static LLVM
   linkage. The base `llvm22-1` feature retains the existing pin parser. System
   C/C++ dependencies remain subject to platform binary
   compatibility admission. Installed consumers do not need an LLVM SDK.
   Full-SDK setup uses the existing package provisioner on Linux and the pinned
   source bootstrap on macOS and Windows, including their existing resource and
   tool prerequisites. Provisioning does not waive final release evidence.
   Darwin builds pin `DEVELOPER_DIR`, use actual xcrun-selected tools, retain
   `SDKROOT`, and record SDK metadata, version and deployment target. Windows
   builds retain the activated Visual Studio installation and SDK environment;
   LLVM's ATL requirement is enforced only by the LLVM bootstrap. Rust channel
   admission reads the original `rust-toolchain.toml` Git blob with replacement
   objects disabled. `--build-root` selects a configuration-free build parent;
   its default is `RUNNER_TEMP` or the system temporary root, and a rejection
   names the interfering Cargo configuration. The component command plan owns
   native-language requirements before tool selection. Compiler LLVM wrappers
   and worker SQLite/psm units require C and an independent archiver; launcher
   and WASM facts commands receive only Rust/linker controls. Receipt v7 binds
   those declarations and their exact tool union. The selected graphs require
   no C++ compilation, CMake, Ninja, separate ranlib or NASM. Conservative lockfile
   membership does not enable an optional dependency. LLVM's admitted C++ ABI
   and static-system inputs retain their separate linkage authority, and SDK
   source provisioning retains its own build tools. The retired fixed-tool v6
   receipt is refused. Missing selected tools fail before Cargo starts.
   `tools/release/runtime_cells.py` twice materializes the tagged commit with the
   canonical Git snapshot and produces every runtime cell the guest surface can
   select from the eleven logical lanes in `config/release_acceptance_matrix.toml`.
   The shipped reader owns validation and projects four native runtime profiles
   (shared by native and LLVM) and three WASM profiles through existing cell keys
   (profile x stdlib tier x source-extension loader; WASM hosted SIMD or
   freestanding, with the full CPython C-API export surface). Both inventories
   must match byte for byte and carry the snapshot's Git identity. Each complete
   inventory and its cells are validated in a private sibling directory, then
   published atomically without replacing an existing output. A failed build
   or admission leaves no partial distribution at the requested output path.
   The bundle
   ships them under `runtime/<cell-id>/`, declared in
   `release-compiler-source.json`. The same manifest binds
   `share/molt/stdlib-source-summaries.zip`. The release builder derives namespace
   syntax, line identities and initializer requests from the sealed stdlib sources for each
   supported guest Python target. Initializer requests use the compiler's
   import-scan record key and codec. They are produced for the bundle's native
   platform, WASI, and source targets without a selected OS. A cold installed
   build reuses a matching request under the exact parser and namespace premise
   and resolves it against the importing program's topology. Import graph
   publication uses the shipped line identity when the parser, source digest,
   package and Python target agree.
   `COMPILER_BUNDLE_DIRECTORIES` in
   `molt.compiler_distribution` owns the top-level directory projection; the
   bundle builder checks it and the Homebrew renderer consumes it. Installers
   retain whole directories, including hidden source inputs and every runtime
   cell. Homebrew binds the current frontend to Python 3.14 and its package test
   compiles and executes an existing differential guest. This does not replace
   the complete installed native/WASM/version/profile campaign.
   Installed compilation selects, admits and
   retains only those cells and never runs Cargo. The build checks the known
   runtime coordinates before reading the user program, including the stdlib
   tier when specified. The lowered program's closure determines the tier for
   automatic selection and the exact runtime feature requirements for every
   build. The same assembled tree is
   projected into a `py3-none-<platform>` wheel for pip. Its tag is derived
   from the shipped binaries by the exact-pinned audit tools: auditwheel for
   Linux (library closure, GLIBC/GLIBCXX/CXXABI versions, ISA level) and
   delocate for macOS (system-only dylibs, minimum deployment target); Windows
   tags are exact. The written wheel is re-audited, and the consumer audits it
   and every program it links from shipped runtime cells. An unsatisfied policy
   fails with the tool's evidence; nothing is repaired or re-tagged.
4. `tools/release/release_authority.py candidate` creates deterministic Molt and
   worker archives twice, compares them, and emits a target candidate receipt.
5. `tools/release/verify_consumer.py` extracts that immutable candidate into a
   clean temporary root, explicitly authorizes its private CLI dependencies, and
   runs the shipped launcher for the Python versions selected by the source release line. Each coordinate selects its
   exact reference interpreter and explicit guest Python semantics, with Cargo,
   rustc and rustup unavailable. It verifies the shipped runtime cells equal the
   candidate and the derived policy, then executes the selected lanes for each required reference Python.
   Stable releases exercise the full Python and lane matrix. The 0.x consumer runs
   the declared Tier 1 lane and Python for its host. A separate environment installs
   the platform wheel and exercises the same lanes for the first selected Python. Each lane binds backend, target, guest profile, runtime Cargo
   profile and compiler Cargo profile. Native and LLVM use explicit
   `molt build --target native --backend cranelift|llvm`, followed by direct execution
   of the requested executable. Each WASM lane uses public `molt run --target wasm`, which
   performs its own linked build and runs it on the Node host. The guest
   receives a flag-shaped argument and an argument containing a space, and its
   stdout must equal a fixed literal that CPython reproduces. Every cell writes
   into its own directory. All cells must use the same production compiler,
   read from each build's own diagnostics, and the same native launcher. The
   source-bound consumer receipt binds observed interpreter/host identities, the
   guest source digest, public commands, native executables, the linked module
   named by each WASM execution manifest, and outputs to the exact candidate.
   The separate worker archive is extracted and executed as its sole command
   owner; the compiler bundle does not contain another copy. Installation is
   private to the consumer; uninstall checks prove no ambient Molt import or
   `molt` command remains. All 44 logical products (eleven per declared Python
   and eleven from pip), including distinct native and LLVM products, are then
   replayed from one sealed Linux root after removing
   the installed owners. The root contains only those bound products, the
   source-bound Node runner closure, the canonical native supervisor, and loader,
   library and Node bytes extracted from exact pinned archives. Reference/build
   CPython remains outside this root. No package scripts or package installation
   run in it. A missing archive, unsupported filesystem adapter, missing engine
   capability, changed input, unexpected executable, incomplete process closure
   or wrong output prevents admission; there is no host replay fallback.

   `--execution-archive-cache` names explicitly provisioned inputs from
   `config/release_execution_roots.toml` and the existing Node tool-release pins.
   The explicit development command `python -m tools.release.provision_execution_archives
   --target <release-target-id> --execution-archive-cache <cache>` populates that
   cache through the same pinned archive transfer owner used by tool provisioning.
   CI runs it before candidate builds and passes the identical cache to verification.
   Transfers are bounded by the source size, restricted to admitted HTTPS origins,
   and published only after exact digest validation; no package scripts, payload
   executables or Docker pulls run during this step. All five cache inputs (four Debian providers and Node) then
   pass the consumer's same stable-descriptor archive reader, followed by the
   shared ELF dependency closure audit over the admitted payload bytes. Unsupported platform
   adapters fail this preflight rather than silently selecting a Linux payload.
   The verifier never fetches missing inputs or pulls a Docker image. It imports
   the exact retained root tar through `tools/cross_run.py`, checks the resulting
   uncompressed layer digest, and creates a fresh read-only, offline, private
   namespace container for each cell. The local Linux Docker engine and runc
   are execution providers whose identities and effective settings are retained.
   Their private proc/dev/sys mounts, bounded tmpfs mounts and generated
   `/etc/hosts`, `/etc/hostname` and `/etc/resolv.conf` are explicit provider
   inputs; host directories and Docker sockets are not guest mounts. Guest PATH
   and HOME name absent directories; loader, Python and Node selectors are absent.

   Native receipt/event export is bounded and verified through the one native
   supervisor, including COMPLETE, successful root exit and closed accounting.
   Native and WASM staging retains the identities of the actual copied bytes
   through root sealing. Manifest decoding, verified loader assets, tar members
   and ZIP extraction remain bound to their consumed bytes. The receiver also
   joins receipt and policy captures to the native verifier's consumed-input
   digests; local read-only mode alone is not an immutability claim.
   Raw capture, policy, provider identities, pinned archives, root bytes and every
   receipt/event stream are retained in a candidate-specific consumer evidence
   ZIP and covered by the release manifest/checksum/SBOM/attestation projection.
   Receiver admission rechecks those retained bytes and never executes guests.
   This installed smoke closure does not prove artifact reproducibility or the
   full verified subset. Linux x86_64/aarch64 are implemented source paths pending
   actual engine, ptrace and native/WASM qualification; macOS and Windows have no
   admitted filesystem adapter and therefore cannot pass this release gate yet.
   Public schema declarations must move with their producer versions.

6. Only after every target passes does one index job create the collision-free
   release manifest, SHA256SUMS, and SPDX 2.3 SBOM, including the evidence ZIP and any
   required H0 manifest and signature bundle. GitHub's pinned attestation action
   signs SLSA provenance and the SBOM using a keyless Sigstore OIDC certificate.
7. One protected promotion job rechecks the pinned draft id, original evidence
   asset id and source tag. Uploads and downloads use these numeric identities,
   not another tag lookup. It retains the original evidence asset, admits
   already-staged files only when their bytes match, and uploads missing files
   without clobbering or deleting assets. After verifying the exact signed asset
   set, the canonical `promote-release` transaction flips `draft=false` once and
   checks the published assets again. One private payload snapshot is
   authenticated for the entire transaction. Failed pre-publication verification
   leaves the draft unpublished; rerunning that promotion job resumes matching
   staged assets. If publication already succeeded, a rerun verifies the public
   release without modifying it. Resume requires the original signed Actions
   artifact, retained for 14 days; a fresh dispatch requires an evidence-only
   draft. A failed upload left in an incomplete state is reported by asset ID
   and requires an operator audit before manual removal; no cleanup is automatic.

E3 receipt signatures must come from this repository's `verified-subset.yml` at
the release source digest, on GitHub-hosted runners. H0 and release signatures
must come from `release.yml` under the same constraints. Subject digests alone
are not signature authentication. E1, E2 and E4 are currently typed,
source-bound receipts, not independently signed execution attestations; release
signing attests their verified contents, not an independent rerun.
The main-tier `repository_policy` rows `repository.*.receipt` produce the four
E4 receipts at each pushed `main` commit, and CI uploads them as the
`release-e4-receipts-<sha>` artifact that `assemble` takes through
`--e4-receipt`. `tools/proof_plan.py --run-command <row>` produces the same
receipt from a clean local checkout.
E4 structural receipts bind the Python audit interpreter by observed command
and base-executable bytes, implementation, exact version, and the canonical
`molt.python-runtime-closure.v5` inventory. That existing authority identifies
the loaded CPython runtime-library image, import roots, runtime files, and native
dependency closure; a launcher hash alone cannot establish this identity.
The observation is captured before the audit and rechecked before publication.
Unavailable or changed runtime closure prevents receipt publication. Producer
scripts and inspected source inputs are hashed separately. This audit-engine identity does not establish E1/E2 guest
compiler, runtime, or oracle toolchain identity; missing observations still make
the corresponding H0 predicate false.
E1 acceptance receipts record the actual acceptance-producer invocation and its
completion observation time. Their `execution_tools` remains explicitly null
until the actual compiler, runtime, and reference-oracle identity closure is
admitted by a typed authority; neither a version string nor the receipt writer's
Python identity can satisfy that missing H0 toolchain obligation.

H0 is a separate signed projection, outside the E1-E4 bundle's closed file
inventory. `phase_exit_manifest prepare` emits the canonical unsigned subject
only after its semantic predicates pass; `seal` attaches a signature to those
exact bytes and rechecks the predicates. An unsigned subject is never a green
phase exit. The release index verifies the signature cryptographically.

The `release-production` environment should allow only release tags. Both draft
admission and promotion use that protected environment: GitHub requires push
access to list unpublished drafts. Neither step creates a release or a tag.

## Stage and dispatch

Assemble the complete same-source bundle with `tools/release_exit_gate.py`, then
create its canonical ZIP using `uv run python -m
tools.release.release_authority archive-exit --manifest <bundle>/release-exit.json
--source-sha <commit> --source-date-epoch <commit-epoch> --output
molt-release-exit-<commit>.zip`. The archive command verifies the bytes it actually
packs; it cannot turn failed or missing evidence into acceptance.

Create the exact tag and a draft containing only that ZIP. Dispatch with
`gh workflow run release.yml --ref v<version> -f version=v<version>`.
An interrupted upload may leave extra assets on the draft; audit and restore
the exact evidence-only draft before restarting admission. Do not delete
evidence or replace an already published release to make admission pass.

Cloudflare and Modal deployments are separate release-event workflows with
protected environments. They cannot publish or mutate compiler release assets.

## Local structural checks

```bash
uv run python -m tools.release.release_authority validate
uv run python -m pytest -q tests/tools/test_release_supply_chain.py tests/tools/test_release_archive.py tests/tools/test_phase_exit_manifest.py
uv run python tools/gen_proof_plan.py --check
```

The release workflow itself is the cross-platform executable proof. Local tests
exercise deterministic archive assembly, matrix/digest admission, path traversal
rejection, pinned download validation, and topology teeth without publishing.

## Package-manager projections

`release_manifest.json` remains the sole input to the Homebrew, Scoop, and Winget
template renderer:

```bash
uv run python -m tools.release.update_manifests release_manifest.json
```

External package repositories consume the already-published manifest and never
recalculate artifact digests.

### LLVM attribution and qualification

`vendor/llvm/LICENSE.TXT` retains the exact notice from the source-pinned LLVM
release. Bundle production copies it to `share/molt/LLVM-LICENSE.TXT`, and the
platform wheel projects the same tree. The SBOM projects one SDK package per
release host from the admitted native-build v7 input record, including upstream
source digest, static link closure and location-neutral SDK byte identity.
Selected static system archives have separate SPDX package entries with
`NOASSERTION` license expressions. Linux release manufacturing requires
`dpkg-query` to observe each archive's installed owner, version and architecture;
unavailable or ambiguous ownership refuses the build. Package ownership does
not authenticate upstream bytes: the admitted link plan separately records the
exact selected archive hash and size. Full package copyright and referenced
[Debian common-license notices](https://www.debian.org/doc/debian-policy/ch-docs.html#copyright-information)
are embedded in the native receipt, copied under
`share/molt/system-dependencies/`, and indexed by
`share/molt/system-dependencies.json` in both bundle and platform wheel. Empty
static-system selections launch no package queries, and ordinary developer or
installed compilation performs none. Direct bundle production requires an
explicit `--native-build` receipt bound to its source, target and binary bytes.
This uses the existing candidate admission and signing path; a feature list or
self-reported summary cannot replace native-build and installed-consumer receipts.
Consumer proof v8 and sealed replay v2 carry complete logical lane records.
The six-host native/LLVM/WASM execution and performance matrix must still be
qualified on the exact final candidate; the implemented delivery path does not
establish those results or resolve the separate release-evidence production cycle.

## CPU wheel variants (HF-1037): unreviewed design

Status: design only, never reviewed or landed. A Codex worker wrote it on
2026-11-30 (commit `7c21da85ff`, `artifacts/design.md`) and stopped at its
usage limit during the implementation (`62b06581f5`, marked "unreviewed, do
not land as is"). Both commits lived only in hidden refs
(`refs/preserved/dangling-20261208/named/7c21da85ffd1` and `.../named/62b06581f538`).
The text below is the design as written, with headings moved down one level.
It cites main at `b0f7b61eb2`; recheck each named file before using it.

### Problem and scope

At `b0f7b61eb2`, neither of Molt's two wheel producers emits `variant.json` or a variant label. `write_platform_wheel` combines the Python payload, launcher, compiler and runtime cells into one wheel per bundle. `extension_build` wraps a compiled static extension in a wheel, and the source-extension-set producer can rewrite that wheel. Their filenames identify the platform or Molt target triple and ABI. An installer cannot distinguish two CPU builds with the same wheel tags. This is a source census of two producers and one rewrite path. There is no runtime speed claim or claim that a release wheel has already been built with an elevated CPU floor.

`SourceExtensionTargetPlan` carries an admitted `NativeTargetSpec` and toolchain triple. Neither represents an instruction-set floor. The generated `target_feature_manifest` covers browser and runtime capability profiles. Its `native.vector` row requires a probe and cannot certify the minimum CPU of a distribution. `RustCpuPolicy` in `src/molt/cli/rust_cpu_policy.py` offers baseline and host-native for Molt's compiler and runtime. Host-native flags bind build identity but do not reveal a portable requirement for the whole wheel. `_cpu_baseline` in `extension_manifest.py` provides a descriptive string and cannot serve as evidence of compiler settings. `native_build.py` pins tools and release flags, and the platform audit derives OS and binary compatibility from the assembled artifact. On Linux its ISA check is an additional refusal authority.

Add the PEP 825 preview format to both producers and keep standard platform wheels as the baseline fallback. Keep HF-1037 open in V1 family **T. Installed delivery and witnesses** under the release/packaging findings. The implementation change will record preview progress and the remaining qualification in the ledger and put the durable design in `packaging/PACKAGING.md`, the authority linked from `docs/spec/areas/tooling/0009-packaging.md`. HF-725 remains the separate PyPI availability finding. Production defaults to ordinary wheels. The preview has no public release or upload step.

### Format and prior art

PEP 825 defines the filename suffix, the one-label `variants` object in `.dist-info/variant.json`, the required versioned `$schema` and `default-priorities.namespace`, and metadata consistency across a package version. PEP 817 is an informational overview. The `pyproject.toml` build declarations described by Astral are forthcoming standards work. PEP 850 is the draft provider contract. Use one fixed namespace order across builds on both architectures. A property's value list means alternatives for that feature. Requirements on separate features are conjunctive. A level row represents the floor, so an x86 v4 build does not advertise v2 and v3 as alternative requirements. The installer applies platform compatibility and provider facts, and uses platform tag preference to break a tie between otherwise equivalent candidates. [Astral maintainer guide](https://astral.sh/blog/wheel-variants-for-maintainers), [PEP 825](https://peps.python.org/pep-0825/), [PEP 817](https://peps.python.org/pep-0817/), [PEP 850](https://peps.python.org/pep-0850/).

Use the provider vocabulary for requirements and the target compiler's vocabulary for switches. WheelNext's x86 provider defines `x86_64 :: level :: vN` and named features such as `avx2 :: on`. Its AArch64 provider defines `aarch64 :: version :: 8.1a` and named extensions. The version alone leaves many extensions optional. Clang and rustc have separate tuning and instruction selection options. A CPU model or its tuning name can be an input to resolve a plan. The exported properties must describe the instructions that the chosen compiler settings and payload require. [WheelNext x86-64 provider](https://github.com/wheelnext/x86_64-variant-provider), [WheelNext AArch64 provider](https://github.com/wheelnext/aarch64-variant-provider), [Clang target options](https://clang.llvm.org/docs/UsersManual.html), [GCC AArch64 architecture and model options](https://gcc.gnu.org/onlinedocs/gcc/AArch64-Options.html), [rustc codegen options](https://doc.rust-lang.org/rustc/codegen-options/index.html).

#### Alternatives considered

| Approach | Consequence |
| --- | --- |
| Repack existing wheels with `variant-repack` | The experimental tool can provide an interoperability comparison. A post-build production repack would need an independent CPU claim and would change bytes after Molt binds provenance, `RECORD` and wheel checksums. |
| Put the tuning model in the platform tag, version or package name | Standard platform tags express different facts. Using versions or package names would create independent resolver choices for the same release and require users to know which builds they can run. |
| Infer requirements from the build host, raw C/Rust flags or a binary header | Cross-builds can use a different target, individual flags have different compiler semantics, and headers cannot census all unguarded instructions. A publisher can opt into a controlled target plan whose commands and artifact closure supply the evidence. |
| Ship only a baseline with runtime CPU dispatch | Appropriate for optional kernels where both paths are shipped and guarded. Whole-program and release builds need a portable contract for instructions used unconditionally, and shouldn't require a runtime CPU probe to choose the wheel. |

### Target and output model

1. Admit one finite native CPU plan at target selection, before commands or output identities are built. The plan distinguishes OS/ABI baseline, explicit portable requirements, and host-native optimization with no portable floor. For the preview, an ordinary wheel from a baseline plan keeps its exact filename, members, timestamps, attributes and hashes. Trying to wrap a known elevated or host-only plan as an ordinary wheel through the new typed interface fails. Existing default build requests retain their behavior. WASM retains its current wheel behavior and has no native CPU variant.
2. Use one declarative native CPU authority, with `tools/gen_wheel_variants.py` registered in `tools/generator_manifest.toml`. The projection supplies closed architecture, level, feature and property types, implication and preference facts, normalized model aliases where verified, and compiler switch recipes. Packaging code consumes the admitted plan and generated requirements. The table must distinguish known hardware features from the narrower set with confirmed provider spellings and compiler recipes. Generation fails for duplicate identities, aliases, ambiguous or invalid property values, cycles and unclassified named target features. Each admitted elevated row needs an exact property projection or a typed reason emission is unavailable. Default-off generates no extra metadata or dependency.
3. Select the initial tiers around x86-64 v2, v3 and v4, and AArch64 versioned floors beginning with Armv8-A. x86 v4 already implies AVX-512F, BW, CD, DQ and VL. Independent requirements such as AVX-512 BF16 attach only when the compiler plan enables them unconditionally and the provider spelling is verified. Use distinct AArch64 extension properties such as `asimdhp`, `sha3` or `sve` when required beyond the floor. Apple M-series and Neoverse aliases must resolve to the exact architecture floor and extensions implied by the admitted compiler recipe, or remain ineligible for wheel emission with an explicit reason. A model used for tuning alone has no effect on compatibility. Complete the generator's classification for every CPU level or feature the new target plan exposes, including unavailable cases. A CPU level below or equal to an OS baseline adds no variant by itself. Unsupported compiler/OS cells fail before compilation. Start enabled compilation with the admitted LLVM C/C++ driver and one host-verifiable portable plan before widening other cells.
4. Use a stable readable label for level-only plans such as `x86_64_v3` or `aarch64_v8_1a`. Feature combinations append a digest of the sorted canonical property set to a bounded prefix. The digest is based on requirements, independent of user aliases, build machines and compiler flag ordering. Generated rows get a label-uniqueness check. The validator checks runtime compositions against the canonical label and property set. Use one explicit `WheelVariantMode` with `OFF` and `PREVIEW`. A baseline always has an unsuffixed name and no `variant.json`, including when preview is enabled. Reserve `null` for the PEP's distinct null-variant use case. Keep the wheel's `WHEEL` tags and the meaning of platform/ABI fields unchanged.
5. In the release projection, the wheel covers the maximum requirements of the native payload the installer can use. Bind the launcher, compiler/backend, executable helpers, bundled native libraries and every shipped runtime archive to the chosen plan through build receipts or independently verified bounds. The bundled standalone WASM files have no native CPU requirement. Exact artifact and command identities must bind the plan through native build, runtime cell, staged bundle and wheel. An unknown or incompatible constituent refuses variant emission. Preview can exercise the real wheel projection with a locally compiled, bounded fixture and an admitted payload. Full CPU production of Molt's launcher/backend/runtime, cross-platform audit policy for elevated artifacts and release qualification remain tracked under HF-1037 until the relevant cells prove them. Keep `.github/workflows/release.yml`, release evidence and public index assembly on the baseline path. Candidate admission explicitly checks that the current production wheel is baseline. Future admission of variant candidates requires their audit, signatures, independent builds, consumer trials and index metadata in one integration change.
6. For source extensions, one `--wheel-variant` request selects preview and an admitted CPU level or a host selection. Bind it to the existing `SourceExtensionTargetPlan` before computing wheel names, per-unit compile commands, artifact identity and output checksums. The admitted LLVM driver recipe must control the actual object compilation. Refuse preview inputs with external object or library dependencies, ISA-changing passthrough options, opaque response files, or compiler/source-plan paths outside the checked subset until their restrictions can be attested. Compiler flags alone cannot prove arbitrary inline assembly or function-level target attributes. Restrict the first qualified source case and record the wider closure obligation. Extend the filename reader and canonical wheel rewrite to check the filename label, embedded metadata and recorded CPU facts together. Preserve exact validated metadata through a rewrite and recompute `RECORD` and the wheel checksum. The existing extension wheel's `molt*` ABI and target-triple platform tags describe Molt-managed static artifacts. Giving it `none` or host platform tags for the uv demonstration would change that contract. Use a platform-wheel projection fixture for installer selection and the real extension producer/inspector for Molt's variant artifact proof.
7. Construct the label and serialized metadata once from the admitted plan, before staging the archive and before member digests. Write `variant.json` as deterministic UTF-8. Both archive builders use `wheel_record_bytes` so the new member follows the same SHA-256 and unpadded URL-safe base64 convention as all peers. Validate a staged wheel before atomic publication. Reject preexisting or contradictory metadata in inputs a writer owns, and refuse a label/metadata mismatch before writing. Keep extension filename grammar and platform audit handling at their admission boundaries. For preview audits, derive the platform tag from the admitted bundle and vet the exact written contents without relaxing machine, ABI, library or deployment-target checks. Where pinned third-party tooling cannot parse a variant suffix or honor a proved ISA overlay, that platform audit cell remains refused until its authoritative path supports it.

#### Host selection and installer availability

Host selection is a local build request resolved once from architecture and supported feature facts. Select the best admissible row using the same generated requirements and ordering facts as explicit plan admission. A portable cross-target uses the explicit plan. Missing features or an unsupported probe permit only the known baseline when selecting for the host. An explicit elevated request that cannot be represented fails. Host selection changes compilation as well as metadata. It must feed actual backend/runtime or C compiler commands and product/cache identities before claiming the stretch outcome. Molt's current Rust `-C target-cpu=native` and `TargetInfo` runtime vector probe solve different problems. Review the latter read-only since its Rust owner is reserved. For an installed build, packaged runtime lookup still admits only cells provided by the distribution. Never request a cell above the wheel's attested requirements without selecting and verifying a separately admitted runtime product.

Providers and project build declarations wait for their normative contracts, trusted provider availability on the same index, and verified behavior on each OS and translated process. The preview PEP 825 emitter produces format metadata only. If uv 0.13.9 needs draft PEP 850 fields for actual selection, feed the proof a local installer configuration supported by that version or use a locally pinned WheelNext provider from a scratch index and its published preview schema through existing tooling. Keep draft provider integration out of production wheels and record exactly any difference between the generated wheel and the resolver input. Do not count a repacked wheel as proof that uv selected unchanged Molt output. Reject unresolved format/provider disagreements and retain the actual uv error if selection cannot be exercised. An installer can run provider code, so the local experiment uses a trusted, explicitly supplied provider and no index network access. Public delivery waits on final provider semantics, project declarations, version-wide `{name}-{version}-variants.json` consistency, registry support and provider qualification. [WheelNext preview index](https://wheelnext.github.io/variants-index/v0.2.0/), [uv 0.13.8 release](https://github.com/astral-sh/uv/releases/tag/0.13.8).

### Invariants and implementation skeleton

1. One generated CPU table owns plan identities, instruction requirements, compiler recipes, compatibility properties and their implication rules. Both wheel producers and host selection consume that table through typed plan admission. Filename, package tags and metadata originate from the same admitted output.
2. A variant is valid only when the whole wheel payload is within the advertised floor and all additional requirements. An input whose CPU requirements cannot be proved cannot generate a CPU compatibility claim. Baseline and preview use separate filenames and bound build identities.
3. An ordinary wheel is byte-identical at the same inputs and has no metadata member. A variant has exactly one filename label and a matching single metadata entry. All archive members other than `RECORD` itself are covered by the final `RECORD`.
4. Existing release and index admission remain baseline. The preview must be explicitly selected, and installing a wheel is separate evidence from building or publishing it.

The remaining strings are boundary data. Paths are `Path` or `PurePosixPath`, but a wheel basename, wheel tags, raw compiler argv tokens and the versioned schema URL use the spelling required by their external formats. `VariantLabel` is a newtype constructed at filename admission. Packages and versions are open values. Metadata uses a typed wire shape with fixed field names and enum-keyed property mappings. Raw TOML or JSON decoding is the only untyped boundary. No user-supplied property dictionary flows through a writer.

```python
## src/molt/_wheel_variant_cpu_generated.py
class CpuLevel(StrEnum): ...  # Generated, including architecture ownership.


class CpuFeature(StrEnum): ...  # Generated and classified for emission.


class VariantNamespace(StrEnum): ...


class VariantFeature(StrEnum): ...


class VariantValue(StrEnum): ...


## src/molt/wheel_variant_cpu.py
@dataclass(frozen=True, slots=True)
class PortableCpuRequirements:
    level: CpuLevel
    features: frozenset[CpuFeature]


class NativeCpuMode(Enum):
    BASELINE = auto()
    HOST_NATIVE = auto()


type NativeCpuPlan = NativeCpuMode | PortableCpuRequirements


@dataclass(frozen=True, slots=True)
class CompatibleHostCpu:
    target: NativeTargetSpec
    supported_levels: frozenset[CpuLevel]
    supported_features: frozenset[CpuFeature]


def select_host_cpu(host: CompatibleHostCpu) -> NativeCpuPlan:
    """Requires facts from the current host probe. Ensures the preferred supported
    plan or the target baseline under invariants 1 and 2. Raises ValueError
    for contradictory admitted facts. The selector performs no probing."""
    ...


## src/molt/wheel_variant.py
class WheelVariantMode(StrEnum):
    OFF = "off"
    PREVIEW = "preview"


@dataclass(frozen=True, slots=True)
class WheelVariant:
    label: VariantLabel
    metadata: bytes


def plan_wheel_variant(
    mode: WheelVariantMode,
    target: NativeTargetSpec | None,
    cpu_plan: NativeCpuPlan | None,
) -> WheelVariant | None:
    """Requires target and requirement facts admitted by the owning build plan.
    A non-native target passes None for both. Ensures the deterministic label
    and PEP 825 member, or None for a baseline under invariants 1–4. Raises
    ValueError for incompatible architecture, a host-only plan, an
    unrepresentable requirement, or an elevated plan with the mode off."""
    ...


def variant_wheel_filename(baseline_filename: str, variant: WheelVariant | None) -> str:
    """Requires the producer's baseline name. Ensures invariant 3, applying a
    label suffix only for a variant. Raises ValueError for a malformed name."""
    ...
```

The assembler and extension command retain control of the admitted payload. `plan_wheel_variant` maps target facts to metadata. It cannot validate a native binary's entire instruction closure by inspecting a wheel. A caller can obtain `PortableCpuRequirements` for a wheel only as a projection of its admitted build plan. The two writers take `WheelVariant | None` derived at that boundary. The extension rewriter checks the source name/member against the expected `WheelVariant` and sends the same typed value to its writer. A metadata mismatch stops the transaction. No changes are needed to `wheel_record_bytes`'s interface.

### Proof and rollout

| Obligation | Independent evidence and failure controls |
| --- | --- |
| Generated authority and exhaustive coverage | `tools/generators.py check` verifies freshness. Generation compares all declared plan keys, aliases, feature implications and target recipe coverage with the generated projection. Independently assert representative feature/level examples against the WheelNext providers, Clang and rustc, including x86 v4 implications, additional AVX-512 extensions and an AArch64 option beyond the base tier. Reject a missing/duplicate row, unknown spelling, cross-architecture property and a host missing one conjunctive feature. |
| PEP 825 shape and identity | Test each real wheel writer with an external, pinned PEP 825 schema shape or its published Appendix constraints and a typed instance check for the package's known namespace/property set. The schema grammar alone admits unknown future namespaces. Reject an unknown namespace, absent or empty required feature values, duplicate/malformed values, a mismatched label, and a metadata member smuggled into a baseline. Check same-package namespace priorities across architectures. |
| Default compatibility and RECORD | Before editing, capture reproducible baseline wheel bytes using each existing writer and fixed fixture bytes, source epoch and tool identity. Build after the patch with the same inputs and compare the complete ZIPs, including the existing extension rewrite. Independently read every ZIP member and recompute its RECORD path, digest and size. Require exactly one unhashed self row. Match the returned extension digest to the final wheel and exercise normal CLI manifest inspection. |
| Compiler and payload binding | Compile a portable fixture with a documented elevated requirement and a baseline control, capture effective compiler invocations and independently inspect the object attributes or instructions that exercise the feature. Reject unknown link inputs and contradictory compile switches. Hold the old name, version and platform tags fixed. Run supported reader tests through their ordinary paths. |
| Local uv install | Use the installed macOS arm64 uv 0.13.9, whose preview flag is accepted. Build an ordinary wheel and a locally compiled platform variant of one version. Install by package name from a scratch `--find-links` directory or local Simple index into separate selected environments, using `--offline`, exact provider/preview settings and isolated caches. For matching features inspect installed `.dist-info/variant.json` and a payload marker or hash. Repeat with the preview off and, if the tool supports deterministic target properties, a preview-on incompatible control. Record the selected filenames and effective provider facts. An explicit-path installation checks ingestion only. Capture the exact command and errors for any unverified cell. |

Inspect existing receipts before proofs. Run format and generator checks, the changed readers, consumer gate and worker handoff precheck in the landing runner's plain environment after implementation. The public candidate gate and its producer proofs remain owned by the integrator. Preserve the review commit in the lane. Move durable decisions to `packaging/PACKAGING.md` and use the integration workflow to keep the review artifact out of public source and history under `docs/ROOT_LAYOUT.md`.

### GoldfishContext

| Concern | Files and consumers to review |
| --- | --- |
| Existing build and proof authorities | `AGENTS.md`, `docs/spec/areas/tooling/0009-packaging.md`, `packaging/PACKAGING.md`, `docs/agent/V1_HANDOFF_FINDINGS.md`, `docs/spec/areas/compat/contracts/libmolt_extension_abi_contract.md`, `docs/agent/PROOF_QUEUE.md`, `docs/ops/INTEGRATION.md`, `docs/ROOT_LAYOUT.md` |
| Actual target facts and planned extension | `src/molt/native_target.py`, `src/molt/native_target_shape.py`, `src/molt/compilation_target.py`, `src/molt/cli/source_extension_target.py`, `src/molt/cli/rust_cpu_policy.py`, `src/molt/target_feature_manifest.toml`. Read-only comparison `runtime/molt-ir/src/tir/target_info.rs` |
| User build entrypoint, command, custody and rewrite | `src/molt/cli/entrypoint_parser.py`, `src/molt/cli/entrypoint_dispatch.py`, `src/molt/cli/extension_commands.py`, `src/molt/cli/extension_manifest.py`, `src/molt/cli/extension_wheel.py`, `src/molt/cli/source_extension_producer.py`, `src/molt/cli/source_extension_compiler_inputs.py`, `src/molt/cli/source_extension_invocation.py`, `src/molt/cli/source_extension_object_closure.py`, `src/molt/cli/source_extension_set_validation_target.py`, `src/molt/wheel_record.py` |
| Release composition and exact custody | `tools/release/native_build.py`, `tools/release/build_bundle.py`, `tools/release/platform_wheel.py`, `tools/release/binary_compatibility.py`, `tools/release/archive.py`, `tools/release/runtime_cells.py`, `tools/release/compiler_payload.py`, `tools/release/release_model.py`, `tools/release/release_authority.py`, `tools/release/verify_consumer.py`, `tools/release/release_evidence.py`, `tools/release/consumer_replay.py`, `src/molt/compiler_distribution.py`, `src/molt/cli/installed_runtime.py`, `.github/workflows/release.yml` |
| Generated and package closure inventories | `tools/generator_manifest.toml`, `tools/generators.py`, `tools/proof_plan.toml`, `.github/proof-plan.generated.json`, `tests/test_proof_plan.py`, `pyproject.toml`. Inspect `src/molt/cli/runtime_source_closure.py` and `src/molt/cli/runtime_build_identity.py` before changing compiled input identities. Inspect `src/molt/environment_registry.toml` and its existing `MOLT_PERF_PROFILE` readers only if adopting host selection at that boundary. The preview introduces no environment variable. |
| Existing fixtures and consumers | `tests/cli/test_extension_wheel.py`, `tests/cli/test_extension_wheel_retained_inputs.py`, `tests/cli/test_cli_extension_commands.py`, `tests/cli/test_source_extension_producer.py`, `tests/cli/test_source_extension_target.py`, `tests/cli/test_source_extension_reproducibility.py`, `tests/tools/test_release_installed_distribution.py`, `tests/tools/test_release_binary_compatibility.py`, `tests/tools/test_release_native_build.py`, `tests/tools/test_release_supply_chain.py`. A changed release receipt also reaches `tests/release_lane_fixtures.py`. Use the existing proof-plan extension reproducibility, installed-required and release-artifact cells. |

The review should resolve the first qualified C and release payload boundaries and which host feature source can safely drive local automatic selection. Neither `platform.machine()` nor a CPU brand name is evidence of OS-enabled vector state. The existing release allowlists and Python-lock filename readers remain baseline-only while preview wheels are confined to their local writers and extension inspector.
