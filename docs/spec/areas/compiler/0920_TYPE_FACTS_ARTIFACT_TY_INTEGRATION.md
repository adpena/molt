# Type Facts Artifact: `ty` Integration for Molt Optimization
**Spec ID:** 0920
**Status:** Draft (design + implementation plan)
**Audience:** Compiler engineers, tooling engineers

## Purpose
Define how Molt consumes static type analysis (via `ty`, a Rust-based Python type checker)
to produce a **Type Facts Artifact (TFA)** used for specialization, representation lowering,
and guard elimination.

## Core Idea
Types do not make Python fast by themselves.
They become valuable only when the compiler uses them to:
- specialize hot paths
- remove dynamic checks
- choose unboxed representations
- reduce deoptimization frequency

The TFA is the machine-readable contract that enables this.

## Inputs
- Python source type hints (PEP 484/526)
- `.pyi` stubs
- typeshed
- project configuration (strict vs permissive)
- optional runtime profiling hints (future) (TODO(tooling, owner:tooling, milestone:TL2, priority:P2, status:planned): runtime profiling hints in TFA).

## Output: Type Facts Artifact
A deterministic artifact emitted by `molt check`:
- `type_facts.json` (or MsgPack)
- keyed by source hash, lockfile hash, target triple, compiler version

### Example facts
- symbol kind (function/class/value)
- declared type
- inferred type
- trust level: advisory | guarded | trusted
- justification (why trusted)

### Schema (v1, JSON)
```json
{
  "schema_version": 1,
  "created_at": "2026-01-04T02:22:19.734771+00:00",
  "tool": "molt-check+ty",
  "strict": false,
  "modules": {
    "example": {
      "globals": {
        "nums": { "type": "list[int]", "trust": "guarded" }
      },
      "functions": {
        "foo": {
          "params": { "x": { "type": "int", "trust": "guarded" } },
          "locals": { "total": { "type": "int", "trust": "guarded" } },
          "returns": { "type": "int", "trust": "guarded" }
        }
      }
    }
  }
}
```

### Consumption Rules
- `molt build --type-facts <path>` loads TFA facts for specialization.
- New exports use the compiler's qualified module names. A package initializer's facts belong to the package. Each module records the SHA-256 of the source bytes used to extract its annotations. The compiler compares this digest with its admitted source before using the facts. An edited source requires a new export. Earlier v1 files without the optional digest retain their explicit-input behavior.
- Function lookups use the Python qualified name. An inner function has its own key even when it shares a name with a module-level function. Positional-only and keyword-only parameters follow the same annotation rules as positional-or-keyword parameters.
- `--type-hints=check` consumes `guarded` or `trusted` facts with runtime guards.
- `--type-hints=trust` consumes only `trusted` facts (no guards).
- Without an explicit artifact, source annotations are lowered in their lexical
  context by the frontend. Ordinary `check` and `ignore` builds do not invoke a
  type checker, synthesize a TFA, or inspect a type-checker's environment.
- An explicit `trust` build without an artifact validates the source first and
  fails if validation fails or cannot complete. The result is not cached across
  builds: a source-only key cannot identify the checker's configuration and
  dependency environment.

## Trust Model
- **Advisory:** hints only, no semantic changes
- **Guarded:** optimized with runtime guards + deopt
- **Trusted:** no guards; only allowed in strict tier

## Compiler Usage
- MIR specialization
- unboxed locals and fields
- struct-like layouts for closed shapes
- reduced guard density
- element-type-driven fast paths (e.g., `list[int]` enables `VecSumIntTrusted` reductions)

## Tooling
- `molt check` generates TFA
- `molt build` consumes it
- cacheable and reproducible
- when `ty` is available, `molt check` runs it as a validator before trusting facts
- current `ty` CLI does not expose inferred types; TFA is sourced from annotations

The checker is Molt's installed dependency, executed by the same interpreter in
isolated mode. Neither compilation nor `molt check` runs `uv` to resolve, install,
or synchronize the user's project. Explicit validation reads the target project's
configuration and dependencies. A failed non-strict check reports diagnostics and
exports guarded annotations. Strict validation gives ty every source selected for
export in one request, including explicitly selected files covered by project
exclusions. A diagnostic or a change in a selected file’s digest across validation
preserves the previous artifact.

Literal assignments are not annotations. The artifact exporter does not infer a
scope-wide type from an assignment, including assignments in conditional branches
or before a rebinding. Flow-sensitive inference and optimization legality belong
to the compiler's shared analysis, independent of whether validation succeeds.

## Non-Goals
- Full soundness of Python typing
- Global inference for dynamic programs
- IDE replacement

The TFA exists purely to unlock performance safely.

A parameter annotation describes its entry value. A compiled closure prepends a hidden object word before the Python parameters. At function entry, Python binds starred positional arguments to a tuple and starred keyword arguments to a dict. Their annotations describe the supplied elements and remain visible through Python reflection. A subsequent assignment to a parameter binds a new value. Machine representations require exact provenance and any necessary range proof.
