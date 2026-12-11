# Axiom Inventory

**Updated:** 2026-12-11 (HF-1120)
**Total axioms:** 0

This file lists every `axiom` declaration in the Lean model. Count them with:

```bash
grep -rn '^axiom ' --include='*.lean' formal/lean/ | wc -l
```

## Rule

An axiom may state a fact about the toolchain or the hardware: something Lean cannot
see. An axiom may not state a property of every program, function or environment.
Such a property is a premise of the theorem that needs it, or a theorem proved from
the definitions. An axiom of that shape asserts that no counterexample exists, and
`formal/lean/MoltTIR/Tests/AxiomRegressions.lean` shows one for each axiom of that
shape this model held.

A toolchain axiom must state something a proof uses. An axiom that concludes `True`
or `x = x` is prose; write it as a comment.

## Current axioms

None. Every theorem depends at most on Lean's standard axioms (`propext`,
`Classical.choice`, `Quot.sound`). Check a theorem with `#print axioms`.

## Deleted axioms (HF-1120, 2026-12-11)

Four axioms proved `False`:

| Axiom | Introduced | Why it was false | Replacement |
|-------|------------|------------------|-------------|
| `ssa_of_wellformed_tir : ∀ f, FuncSSA f` | 2f586c2aee, 2026-03-14 | `x0 := 1; x0 := 2` is well-formed and not SSA. | `FuncSSA` premise on CSE and every pipeline theorem; constFold, SCCP and DCE preserve it. |
| `instrRhsTotal_of_welltyped` | 5e0a20eb55, 2026-03-17 | `x0 := 1; x1 := x0` always executes, but `x0` does not evaluate in the empty environment. | None. Its only consumer was the guard-hoisting simulation, deleted with the model. |
| `guardHoistInstrs_correct` | 5e0a20eb55, 2026-03-17 | True only because its premise excluded every guard. Its consumer, `guardHoistSim`, was false: on `x0 := true; x1 := not x0; x2 := not x0; return x2`, the source returns `false` and the hoisted function returns `true`. | None. The guard-hoisting model was deleted: it changed results, and no Rust pass implements it. |
| `sccpWorklist_env_sound` | 598fc88321, 2026-03-29 | The worklist records `x3 ↦ 5` at a block; the empty environment does not bind x3. | None. Multi-block SCCP has no function-level theorem until it states execution-relative soundness. |

Five axioms concluded `True` or a reflexive equality. No proof used them. Each is now
a comment beside the definitions it described:

| Axiom | File |
|-------|------|
| `ieee754_basic_ops_deterministic` | `MoltTIR/Determinism/CrossPlatform.lean` |
| `no_timestamp_in_artifact` | `MoltTIR/Determinism/CompileDeterminism.lean` |
| `cache_hit_correct` | `MoltTIR/Determinism/BuildReproducibility.lean` |
| `cranelift_deterministic` | `MoltTIR/Determinism/BuildReproducibility.lean` |
| `linker_deterministic` | `MoltTIR/Determinism/BuildReproducibility.lean` |

The intrinsic contracts in `MoltTIR/Runtime/IntrinsicContracts.lean` are theorems
over definitions, not axioms.
