# Documentation Index

Molt targets **Python 3.12+** semantics only. Documentation is navigation and
status memory; the live codebase, executable tests, and generated evidence are
the source of truth.

## Start Here

- Project overview: [README.md](../README.md)
- [Compile and run your first program](getting-started.md)
- [CLI commands and options](cli-reference.md)
- Current V1.0 burndown, priorities and blockers: [agent/V1_HANDOFF_FINDINGS.md](agent/V1_HANDOFF_FINDINGS.md)
- Current supported state: [spec/STATUS.md](spec/STATUS.md)
- The v0.1 public claim and its Tier 1 matrix: [spec/PUBLIC_CLAIM_V0_1.md](spec/PUBLIC_CLAIM_V0_1.md)
- Forward plan: [../ROADMAP.md](../ROADMAP.md)

## Core Navigation

- Canonical reading list: [CANONICALS.md](CANONICALS.md)
- Developer guide: [DEVELOPER_GUIDE.md](DEVELOPER_GUIDE.md)
- Operations: [OPERATIONS.md](OPERATIONS.md)
- Multi-agent verification coordination: [ops/MULTI_AGENT_COORDINATION.md](ops/MULTI_AGENT_COORDINATION.md)
- Spec index: [spec/README.md](spec/README.md)
- Compatibility architecture: [spec/areas/compat/README.md](spec/areas/compat/README.md)
- Import/bootstrap, external package admission, native extension sidecar custody, backend-IR direct-call closure, shared-stdlib cache, and public importlib transaction authority: [spec/areas/compat/contracts/import_system_contract.md](spec/areas/compat/contracts/import_system_contract.md)
- WASM optimization and import-retention authority: [spec/areas/wasm/WASM_OPTIMIZATION_PLAN.md](spec/areas/wasm/WASM_OPTIMIZATION_PLAN.md)
- Browser numeric kernel host contract: [spec/areas/wasm/0970_BROWSER_NUMERIC_KERNEL_EMBED.md](spec/areas/wasm/0970_BROWSER_NUMERIC_KERNEL_EMBED.md)
- Capability policy, manifest, CLI-adapter, and runtime-enforcement ownership: [CAPABILITIES.md](CAPABILITIES.md)

## Debugging

- Canonical debug operations and artifact roots: [OPERATIONS.md](OPERATIONS.md)
- Memory-guard custody for tests, current-test incident diagnostics, and cleanup diagnostics: [OPERATIONS.md](OPERATIONS.md)
- Backend daemon identity custody and verified signal authority (`src/molt/backend_daemon_custody.py`): [OPERATIONS.md](OPERATIONS.md)
- Architecture and ownership map for the debug surface: [DEVELOPER_GUIDE.md](DEVELOPER_GUIDE.md)
- Public debug command family: `molt debug repro|ir|verify|trace|reduce|bisect|diff|perf`

## Product And Proof

- Pact stable acceptance and per-kernel intake contract: [../collab/pact/README.md](../collab/pact/README.md)
- Pact runtime capability and evidence matrix: [PACT_SUPPORT_MATRIX.md](PACT_SUPPORT_MATRIX.md)
- Compatibility corpus manifest: [COMPATIBILITY_CORPUS_MANIFEST.md](COMPATIBILITY_CORPUS_MANIFEST.md)
- Ordinary class constructor and `__new__` parity status: [spec/STATUS.md](spec/STATUS.md)
- Standalone binary proof workflow: [proofs/STANDALONE_BINARY_PROOF_WORKFLOW.md](proofs/STANDALONE_BINARY_PROOF_WORKFLOW.md)
- Benchmarking guide: [BENCHMARKING.md](BENCHMARKING.md)
- Performance authority rule: [../tools/PERF_AUTHORITY.md](../tools/PERF_AUTHORITY.md)
- Optimization evidence registry (measured verdicts tied to their typed context, reopened when the context changes; after tsrs's rejected list, Rudin's interpretable models and Schmidhuber's Success-Story Algorithm; HF-460): [design/optimization_evidence_registry.md](design/optimization_evidence_registry.md)
- Agent proof queue custody, append-only notes, proof DAG lineage, and marimo
  lab notebooks:
  [agent/PROOF_QUEUE.md](agent/PROOF_QUEUE.md)
- Detailed benchmark report: [benchmarks/bench_summary.md](benchmarks/bench_summary.md)
- Ecosystem compatibility matrix and NumPy source-recompiled extension package/native artifact publication custody: [spec/areas/compat/surfaces/ecosystem/ecosystem_compat_matrix.generated.md](spec/areas/compat/surfaces/ecosystem/ecosystem_compat_matrix.generated.md)
- Source-recompiled extension ABI contract for NumPy/SciPy-style ecosystem
  packages: [spec/areas/compat/contracts/libmolt_extension_abi_contract.md](spec/areas/compat/contracts/libmolt_extension_abi_contract.md)
- GPU primitive stack architecture, public tinygrad shim custody, and runtime-handle surface: [architecture/gpu-primitive-stack.md](architecture/gpu-primitive-stack.md)
- DFlash fidelity contract and provenance:
  [spec/areas/perf/0520_DFLASH_CONTRACT.md](spec/areas/perf/0520_DFLASH_CONTRACT.md)
- Active GPU parallelism, MLIR, runtime-handle integration, and tinygrad off-the-shelf friend-suite driver: [spec/areas/perf/0513_GPU_PARALLELISM_AND_MLIR.md](spec/areas/perf/0513_GPU_PARALLELISM_AND_MLIR.md)
- Backend representation evidence: [spec/areas/compiler/backend_representation.generated.md](spec/areas/compiler/backend_representation.generated.md)
- Stdlib intrinsic audit and platform availability: [spec/areas/compat/surfaces/stdlib/stdlib_intrinsics_audit.generated.md](spec/areas/compat/surfaces/stdlib/stdlib_intrinsics_audit.generated.md), [spec/areas/compat/surfaces/stdlib/stdlib_platform_availability.generated.md](spec/areas/compat/surfaces/stdlib/stdlib_platform_availability.generated.md)
- Stdlib intrinsic loading/default metadata contract: [spec/areas/runtime/0031_STDLIB_INTRINSICS_LOADING.md](spec/areas/runtime/0031_STDLIB_INTRINSICS_LOADING.md)
- `sysconfig` build values read from the running binary (HF-273): [design/sysconfig_build_values.md](design/sysconfig_build_values.md)

## Compiler Foundation Routing

- Integrated foundation program: [design/foundation/00_integrated_parallel_program.md](design/foundation/00_integrated_parallel_program.md)
- Architecture convergence (one typed IR, one runtime boundary, typed identity): [design/foundation/77_architecture_convergence.md](design/foundation/77_architecture_convergence.md)
- Whole-program type flow and specialization (the P0 compiler program, HF-847): [design/foundation/78_whole_program_type_flow.md](design/foundation/78_whole_program_type_flow.md)
- RC ownership and drop insertion: [design/foundation/20_rc-ownership-drop-insertion.md](design/foundation/20_rc-ownership-drop-insertion.md)
- Implemented generational cycle-collector authority: [design/foundation/generational_gc_authority.md](design/foundation/generational_gc_authority.md)
- Perceus-style borrow inference: [design/foundation/27_perceus_borrow_inference.md](design/foundation/27_perceus_borrow_inference.md)
- Native target, linker-capability, function-identity, strip, and BOLT policy: [design/foundation/native_link_plan.md](design/foundation/native_link_plan.md)
- ExceptionRegion ownership, shared TIR facts, shared drop artifacts, backend parity evidence, and HandlerState frontier: [design/foundation/45_exception_region_ownership.md](design/foundation/45_exception_region_ownership.md)
- Current module-scope control-flow binding status: [spec/STATUS.md](spec/STATUS.md)
- Codebase decomposition program: [design/foundation/21_decomposition_program.md](design/foundation/21_decomposition_program.md), including the crate-graph per-move execution spec [21f](design/foundation/21f_crate_graph_smove_execution_specs.md)
- Parallel build, crate extraction, incremental cache, and compiler-throughput architecture: [design/parallel_build_architecture.md](design/parallel_build_architecture.md), [architecture/compilation-model.md](architecture/compilation-model.md)
- Verified namespace premises (binding-flow precision across callbacks: `TYPE_CHECKING`, relative-import metadata, canonical members; HF-226): [design/verified_namespace_premises.md](design/verified_namespace_premises.md)
- Discovery as one value-flow analysis (the shape that replaces the demand solver; no product reads it yet; HF-938, HF-718, HF-872): [design/discovery_value_flow.md](design/discovery_value_flow.md)
- Typed identity, state machines and formalization (the standing rule AGENTS.md points to): [design/foundation/typed_identity_state_machines.md](design/foundation/typed_identity_state_machines.md)
- Call anatomy (why compiled calls cost 4-8x CPython's instructions; execution context, frame records and compile-time binding, staged with instruction budgets; HF-185, HF-561): [design/foundation/call_anatomy.md](design/foundation/call_anatomy.md)
- Typed runtime imports in the native backends (one generated `RuntimeFn` record per runtime entry; dense typed import caches; HF-821): [design/foundation/typed_runtime_imports.md](design/foundation/typed_runtime_imports.md)
- Typed suspension state machines (generator/coroutine frames as typed, liveness-sized slots; leading practice from Rust, LLVM, CPython, V8, Kotlin, C#, Swift, WasmFX; HF-229, HF-230): [design/typed_suspension_state_machines.md](design/typed_suspension_state_machines.md)
- Backend compile daemon (concurrent requests, request-scoped settings, single flight, retirement): [design/backend_compile_daemon.md](design/backend_compile_daemon.md)
- Host capacity and scheduling (one CPU and memory authority, declared per-unit needs, one scheduler; HF-334): [design/host_capacity.md](design/host_capacity.md)
- Flag strings (one authority for argument vectors in Cargo and cc-rs environment strings, ported from each consumer's split rule; after Cargo `CARGO_ENCODED_RUSTFLAGS` and Go `cmd/internal/quoted`; HF-362): [design/flag_strings.md](design/flag_strings.md)
- Memory guard custody sampling (a poll reads its tree's rows through kernel filters, not the host table; after Windows job members, systemd/Bazel cgroups and subreapers; HF-358): [design/memory_guard_custody_sampling.md](design/memory_guard_custody_sampling.md)
- Linux VM apparatus (one definition for the Lima VMs, which mount no host path; drift check, `push` over Lima's SSH, release of host files a mounting guest pins through Apple's 64-forget batch, idle-only apply that starts the VM as a service launch; after Lima, virtiofsd file handles and Docker Desktop's synchronized file shares; HF-463, HF-471): [design/linux_vm_apparatus.md](design/linux_vm_apparatus.md)
- Landing queue (main advances only to a commit that passed its selected proofs on every cell; rollups on the owner's machines; HF-334): [design/landing_queue.md](design/landing_queue.md)
- Presubmit test strategy (gate design, result reuse, the approved landing design and the apparatus exit): [design/presubmit_test_strategy.md](design/presubmit_test_strategy.md)
- Trunk loop (farm hosts, routing by purpose, remote landing gates; `tools/cross_hosts.toml` owns the inventory): [design/trunk_loop.md](design/trunk_loop.md)
- State machines (catalog, invariants and transition tables of every lifecycle; reachable invalid states with evidence): [design/state_machines.md](design/state_machines.md)
- v0.1 support matrix (one typed Tier 1 authority in `config/release_targets.toml`, the v0.1 ledger class and the release-line slice; after Rust target tiers, Go first-class ports and PEP 11; HF-620): [design/v0_1_support_matrix.md](design/v0_1_support_matrix.md)
- Target frontend selection (a differential cell compiles under the oracle's exact CPython release, from a managed per-release image; after Nuitka, tox, cibuildwheel and rustup; HF-726): [design/target_frontend_selection.md](design/target_frontend_selection.md)
- Process environment (one Windows/POSIX name-rule authority for child environments, after Rust `EnvKey`, Cargo `Env` and Go `dedupEnvCase`; HF-355): [design/process_environment.md](design/process_environment.md)
- [Development JIT tier](design/dev_jit_tier.md), with in-memory application code and shared runtime and stdlib images (HF-371, HF-634).
- Observed inputs and content identity (the only authority for content digests, observed input sets, two-level action keys, verdict reuse and selection; every cache, selection and freshness check consumes it; after Go action IDs and test cache, Bazel action keys, Build Systems à la Carte, racy-git and TAP presubmit/postsubmit; family F, HF-605, HF-604): [design/observed_inputs.md](design/observed_inputs.md)
- Toolchain fact cache (one host store of toolchain probe answers keyed by tool identity, argv, cwd, typed environment and file inputs, after Cargo `.rustc_info.json` and Go tool IDs; HF-357): [design/toolchain_fact_cache.md](design/toolchain_fact_cache.md)
- Frontend semantic fingerprint (the declared producer set that keys lowering records; rustc tracked options; HF-254, HF-182): [design/frontend_semantic_fingerprint.md](design/frontend_semantic_fingerprint.md)
- User compile latency (the sealed witness measured for provisioning, cold, unchanged, edit, link and start on WASM and native; WASM no-op builds finish from the build record): [design/user_compile_latency.md](design/user_compile_latency.md)
- Op-kind registry and generated dispatch/classifier direction: [design/foundation/25_op_kind_registry.md](design/foundation/25_op_kind_registry.md)
- Typed exception identity (`runtime/exception_kinds.toml`, `BuiltinExc`/`ModuleExc`): [design/foundation/exception_kinds.md](design/foundation/exception_kinds.md)
- One SimpleIR optimization pipeline for every target: [design/foundation/76_simple_ir_pass_pipeline.md](design/foundation/76_simple_ir_pass_pipeline.md)
- Generator fusion and deforestation routing: [design/generator_fusion.md](design/generator_fusion.md)
- Frontend hot-pass profiling contract and first Rust candidate:
  [design/foundation/44b_frontend_hot_pass_profile.md](design/foundation/44b_frontend_hot_pass_profile.md)
- Import bedrock PR2 one-store cutover map:
  [design/foundation/import_bedrock_pr2_sys_modules_view_cutover.md](design/foundation/import_bedrock_pr2_sys_modules_view_cutover.md)
- Function-level imports in a closed-world build (HF-557):
  [design/foundation/function_level_imports.md](design/foundation/function_level_imports.md)
- Findings prior art (sourced precedent for each ledger family A to T, what to adopt or refuse, and the cheapest confirming experiment):
  [design/findings_prior_art.md](design/findings_prior_art.md)

## Workspace Guides

- Examples: [../examples/README.md](../examples/README.md)
- Demo app: [../demo/README.md](../demo/README.md)
- Bench harnesses: [../bench/README.md](../bench/README.md), [../bench/friends/README.md](../bench/friends/README.md)
- Packaging and release: [../packaging/README.md](../packaging/README.md), [../packaging/templates/linux/README.md](../packaging/templates/linux/README.md)

## Planning

- Active roadmap: [../ROADMAP.md](../ROADMAP.md)
- Planning authority manifest: [design/foundation/authority_manifest.toml](design/foundation/authority_manifest.toml)
- Product vision: [spec/areas/core/0000-vision.md](spec/areas/core/0000-vision.md)
- Long-horizon engineering plan and phase exits: [design/CENTURY_SYSTEMS_PLAN.md](design/CENTURY_SYSTEMS_PLAN.md)
- Autonomous operating doctrine and 5/10/50-year gap map: [design/foundation/52_autonomous_operating_charter.md](design/foundation/52_autonomous_operating_charter.md)
- 100-year portfolio route cluster: throughput and async [54](design/foundation/54_throughput_concurrency_async.md), ownership lattice [55](design/foundation/55_memory_safety_ownership_lattice.md), DX/build speed [56](design/foundation/56_dx_buildspeed_tooling.md), UX/diagnostics [57](design/foundation/57_ux_cli_errors_onboarding.md), killer demos [58](design/foundation/58_killer_demos.md), semantic fact plane [59](design/foundation/59_semantic_fact_plane.md), whole-program DCE [60](design/foundation/60_tree_shaking_whole_program_dce.md), size plane [61](design/foundation/61_binary_size_and_output_optimization.md), cold start [62](design/foundation/62_startup_cold_start.md), deforestation/fusion [63](design/foundation/63_deforestation_fusion.md), scoreboards [64](design/foundation/64_perf_scoreboards_and_harness.md), perf compression [65](design/foundation/65_perf_compression_ladder.md), CPython parity [66](design/foundation/66_compat_cpython_parity.md), tinygrad/DFlash fidelity [67](design/foundation/67_compat_tinygrad_dflash.md), and ShapeFacts class layout [68](design/foundation/68_shapefacts_rung4_class_layout.md).
- WASM, WebGPU, WebNN, BLAS/LAPACK/GSL, and tensor interchange acceleration plan: [71](design/foundation/71_wasm_webgpu_numeric_acceleration.md); binding determinism-first lowering contract: [WEBGPU_LOWERING](design/foundation/WEBGPU_LOWERING.md).
- Open findings and the v1.0 burn-down order: [agent/V1_HANDOFF_FINDINGS.md](agent/V1_HANDOFF_FINDINGS.md)
