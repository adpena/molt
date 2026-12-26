# Molt v0.1: what it claims

v0.1 is the planned preview under the current acceptance contract. Both acceptance programs below still have open
findings. Run `uv run python -B tools/known_issues.py` from a checkout to see what holds
that revision. The [release contract](PUBLIC_CONTRACT_V1.md#versioning-and-release-gating)
defines how those findings and execution results determine eligibility.

## The claim

Both programs target Python 3.15 with the GIL runtime.

1. **Django offload on native.** A Django app running on CPython must send an endpoint
   request through `molt_accel` to one Linux x86_64 worker whose entrypoint Molt compiled
   with Cranelift in the release profile. HF-788 tracks execution of the compiled entrypoint.
   See the [offload example](areas/demos/0600_KILLER_DEMO_DJANGO_OFFLOAD.md),
   [client protocol](areas/demos/0912_MOLT_ACCEL_DJANGO_DECORATOR_SPEC.md) and
   [worker protocol](areas/runtime/0911_MOLT_WORKER_V0_SPEC.md).
2. **Falcon OCR on Cloudflare Workers.** The macOS arm64 build must produce a linked
   `wasm32-wasip1` model driver and exercise it in `workerd` with SIMD128. HF-790
   tracks the Workers execution requirement. The current OCR route selects JavaScript
   inference. The [Worker guide](../../deploy/cloudflare/README.md) describes its
   execution path and the procedure for building the compiled model.

**No performance claim.** v0.1 makes no performance claim, including the throughput target in spec
0600. A later performance claim will name the Tier 1 cell it was measured on.

## The support matrix

[`config/release_targets.toml`](../../config/release_targets.toml) is the one authority. Its two
`[[tier1_cell]]` rows are the Tier 1 cells; `molt.release_matrix.TIER1_CELLS` is their typed projection
and the [public contract](PUBLIC_CONTRACT_V1.md) snapshots them.

- **Tier 1** cells block the release. v0.1 publishes release artifacts only for their two build hosts,
  macOS arm64 and Linux x86_64. It publishes no sdist and no platform-independent wheel. On any other
  target, building from the git source is possible but unsupported in v0.1.
- **Tier 2** is every other cell: Python 3.12, 3.13 and 3.14, the native LLVM backend, the JIT tier, the browser and
  split-runtime WASM hosts, WebGPU, C extensions, and free-threaded builds. Coverage varies by configuration. The
  [status page](STATUS.md) describes the available execution evidence.
  The Tier 1 Falcon OCR witness uses LLVM to emit wasm32 and runs under `workerd`.
  That result cannot qualify a native LLVM program.
- The other four release targets are Tier 2 and **not published in v0.1**: macOS x86_64, Linux aarch64,
  Windows x86_64 and Windows arm64.
- **No experimental emitter remains:** the Luau and Rust source emitters were deleted on
  2026-11-12 and the MLIR emitter on 2026-12-06 (HF-830).

Tier 1 widens only by owner decision.

## Known issues

Never written by hand. Generate the list from the findings ledger:

    uv run python -B tools/known_issues.py

It lists the open rows that block v0.1 (including any row not yet classified), the Tier 2 rows and the
rows deferred past v0.1.

## Versions

The version rule is stated once, in the
[public contract](PUBLIC_CONTRACT_V1.md#versioning-and-release-gating).
