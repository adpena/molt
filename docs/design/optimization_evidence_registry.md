# Optimization evidence registry (HF-460)

Status: design, 2026-10-22. Not implemented.

## Problem

Molt repeats measured work. Its verdicts on optimizations live in prose: doc 75 §4, ledger rows
such as HF-263's measured test-result cache, lane notes and session memory. A prose verdict cannot
say when it stops holding.

An optimization's outcome depends on its whole context: the code around it, the representations,
carriers and protocols it touches, the pass pipeline, the target and the workload. When one of
those changes, a rejected idea can start to pay, and a landed one can stop paying. A static
"do not redo" list cannot see that.

## Prior art

- tsrs keeps a "measured and rejected (do not redo)" list in `notes/perf-round2-followups.md` and
  tells contributors to read it before an experiment [1]. An idea returns only with new evidence.
  The list is free text, and its revisit conditions are prose.
- Interpretable machine learning as the Pact project applies it [2]:
  - a SLIM scorer whose `explain()` reads as arithmetic [3];
  - falling rule lists: the autopilot's rules each carry a predicted score band, and the preflight
    gate's rules each carry a recommended fix [4];
  - a Rashomon set of near-optimal models whose disagreement chooses the next measurement [5];
  - GOSDT decision trees for dispatch [6];
  - continual updates from new anchors.

  Pact's rule "preflight failure messages must cite the rule chain" makes each explanation a
  contract.
- Schmidhuber's Success-Story Algorithm keeps a self-modification only while the reward rate
  measured since that modification stays higher than before it; it undoes the others [7]. His
  curiosity work rewards compression progress, so the next experiment is the one the model expects
  to learn most from [8]. History compression passes on only what a model failed to predict [9].

### 2025–2026 work and adjacent prior art (researched 2026-11-14)

Each entry names what it changes in this design.

- **Metaproductivity (Huxley-Gödel Machine, Wang, ..., Schmidhuber, ICLR 2026) [10].** A
  self-modification's benchmark score is a poor proxy for the gains of its descendants; HGM ranks
  a change by its clade's metaproductivity (CMP), the aggregated scores of the changes built on it.
  Molt has the same mismatch: typed `FunctionId` (HF-847 slice 1) changes instructions by zero by
  design, yet slices 2–6 depend on it. *Change:* an anchor records the typed `enables` edges to the
  changes that consume its facts, and the lifecycle credits a change with its clade's measured
  gains, not only its own.
- **Empirical in place of formal proof (Darwin Gödel Machine, Zhang, Hu, Lu, Lange, Clune, 2025)
  [11]; the Gödel Machine (Schmidhuber 2003–2007) [12].** The Gödel Machine rewrites itself only
  with a proof of benefit; DGM replaces the proof with measured benchmark evidence and keeps an
  archive of all variants, so a weak variant can seed a later strong one. *Change:* correctness
  keeps the proof discipline (translation validation, below), benefit is measured; rejected
  variants stay in the registry as reopenable anchors, never deleted.
- **Airtight metrics (AlphaEvolve, Google DeepMind, 2025) [13].** An evolutionary coding agent
  found a 23% faster matmul tiling heuristic and up to 32.5% on XLA-generated FlashAttention IR,
  because every candidate was scored by an automatic evaluator. *Change:* the deterministic axis
  (instructions retired, HF-459) is the registry's evaluator; wall time is a measured axis with its
  spread, never a verdict alone.
- **Many good models (Rudin et al., ICML 2024 position paper) [14]; Rashomon-set enumeration
  (SORTeD anytime enumeration, 2025 [15]; Rashomon ensemble active learning, 2026 [16]).** Where
  near-optimal sparse models disagree, the data does not decide; the disagreement is the next
  measurement. *Change:* the Rashomon queue (Phase 3) uses anytime enumeration, so a partial set
  can already rank the queue.
- **Sparse recovery and multiscale analysis (Daubechies) [17, 18, 19].** Iterative soft
  thresholding recovers a sparse coefficient vector from few linear measurements; iteratively
  reweighted least squares does the same with guarantees; wavelets separate a signal by scale.
  Performance work has the same shape: a few context features drive most of an outcome, and a
  measurement series mixes slow drift, step regressions and noise. *Change:* fit each family's
  feature weights with an ℓ1-sparse solver before SLIM rounds them to integers, so the score
  names few features; analyze each benchmark's per-commit instruction series by scale, so a step
  regression is told apart from drift. Pact's `wavelet_multi_scale_ranker` and
  `compressive_sensing_lattice_recovery` are the local precedents.
- **Performance-influence models (Siegmund et al., ESEC/FSE 2015; Fourier learning, ASE 2015; Ha
  and Zhang, Fourier and Lasso, ICSME 2019) [20, 21, 22].** Configurable systems' performance is
  learned as a sparse sum of option and interaction terms from few sampled configurations.
  *Change:* pass and representation choices are the options; the registry samples configurations
  by expected learning (item 5), not exhaustively.
- **Correctness apart from heuristics (MLGO, Trofin et al., LLVM) [23].** LLVM's learned inlining
  and eviction policies decide only among correctness-preserving choices. *Change:* a model in
  this registry chooses among proven-correct options (a threshold, an order, a representation);
  it never decides a semantic fact. A bound it learns replaces a hand-picked constant and states
  its derivation.
- **Rewrite only with proof (translation validation).** Alive2 checks LLVM's peephole rewrites
  against their specifications [24]; egg produces proofs for equality-saturation rewrites [25];
  Cranelift's acyclic e-graphs apply rewrites as they match [26]. *Change:* an anchor's
  correctness verdict cites the formal-model check of its rewrite (AGENTS.md: rewrites prove
  themselves against the formal model), not only a passing differential suite.
- **Typed refusals as labeled data.** A pass that refuses an optimization records a closed-enum
  reason with the site's typed context (for example `GuardedCallRefusal`, call_anatomy.md 4.5a).
  *Change:* refusals are anchors with outcome "refused" and their reason as a feature, so a
  context change that removes a reason reopens exactly the sites it unblocks.

## Zerolang as an independent reader

Decision for [Zerolang 0.20.0 at c2748309](https://github.com/vercel-labs/zerolang/tree/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546), reviewed against
Molt `75c505e218`. Use its unmodified source CLI on saved artifacts during
investigation. The highest-value piece to adopt in Rust is the **identity of
the exact code a claim covers**. A compiler request, a linked range and a
measurement each answer a different question. Sharing one key across all
three either invalidates too much work or admits stale observations.

### Direct reuse and limits

From that source root, Node 26.15.0 ran the following read-only operations
without package installation, a guest build or execution of the input. Use
an absolute path to an immutable sample. Keep Node outside the product,
normal build and landing gates.

~~~sh
node src/cli.ts validate-wasm --wasm "$module" --json
node src/cli.ts symbols --wasm "$module" --json
node src/cli.ts disassemble --wasm "$module" --func 0 --json
node src/cli.ts symbols --elf "$image" --json
node src/cli.ts disassemble --elf "$image" --symbol "$symbol" --json
node src/cli.ts verify-leaf --elf "$image" --symbol "$symbol" --json
node src/cli.ts profile --layout-check --layout-input "$samples" --threshold-pct 5 --json
~~~

**Wasm.** [Validation](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/src/wasm/validate.ts#L2876) can
cross-check two decoders. Inspect `oracle.used`, `checked` and disagreements
alongside the result. The [leaf verifier](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/src/wasm/verify-leaf.ts)
asks a stronger, profile-specific question. On Molt's tracked files,
`wasm-tools` 1.264.0 and default Zerolang validation agreed on all three.

| Input under `deploy/` | Bytes | Defined functions | Instructions checked by the second decoder |
| --- | ---: | ---: | ---: |
| `browser/simd-ops.wasm` | 5180 | 15 | 2137 |
| `cloudflare/simd-ops.wasm` | 3508 | 16 | 1588 |
| `cloudflare/matmul.wasm` | 686 | 2 | 316 |

On `matmul`, symbols and disassembly agree on function 0 (`matmul_f32`),
body offset 94 and length 279. The first instruction starts at 103 after
locals. All 151 decoded instruction byte slices matched the file and
covered `[103, 373)` exactly. An export spelling alone cannot identify that
body. Disabling SIMD rejects byte 200. `verify-wasm-leaf --func 0` refuses
the 4096-page maximum under its one-page default. Removing the final byte
instead produces `wasm-truncated` and a second rejection from `wasm-tools`.

Two archived linked outputs show where direct reuse ends. Both passed
`wasm-tools validate`. The default 1 MiB input bound stopped both. With
`--max-module-bytes` set to each file length, the first unknown opcode was
`0x12` (`return_call` confirmed with `wasm-tools print --print-offsets`).
Adding `--wasm-features tail-call` reached the
[million-instruction budget](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/src/wasm/decode.ts#L269)
before the second decoder ran. These are historical bytes, with no current
product qualification.

| Archived case | SHA-256 | Bytes | First tail call | Budget stop |
| --- | --- | ---: | ---: | ---: |
| `llvmK_fib` | `c995186e8422663f0ee1e1abecd615ff9ef26f355a7b1dc542d71838fe772b31` | 9118593 | 27203 | 2338420 |
| `wasm_bench_calls` | `7684459703076ac93481c9de9ad229bf422e5059415a97c8e7df8b16cc68804b` | 8129701 | 105218 | 2267307 |

Keep [Molt's wasmparser scan](../../runtime/molt-wasm-facts/src/scan.rs)
as the link-facts owner. Borrow the
[conformance partition](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/src/wasm/conformance-partition.ts#L73)
and [feature controls](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/test/wasm-feature-refusals.test.ts).
Record validator outcome, enabled features, profile refusal and executed
behavior independently. An unknown opcode with mismatched feature sets
remains unresolved. A budget stop gives no verdict. Conflicting results
under matched assumptions require reduction. Keep the original full module
in coverage even when a reduced case fits.

**Native.** Apple clang 21 and LLD 23.1.7 produced unstripped Linux
ELF64 controls from `unsigned zero(void){return 0;}` at `-O2`, linked with
`-e zero`. Symbols, disassembly and leaf checks succeeded on x86-64 (3 bytes)
and AArch64 (8 bytes), two instructions each. These check the reader only.
Try the [foreign ELF reader](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/src/foreign/elf-symbols.ts)
on a real Linux hot symbol before claiming coverage. Its foreign subject
supports ET_EXEC and ET_DYN. The separate
[sealed host table](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/src/xplat/host-abi.ts) belongs to
Zerolang apps. Its macOS and Windows shims give no foreign Mach-O or PE
validation and cannot replace Molt's callable registry or Python ABI.

**Sampling.** Directly replaying the [upstream perf fixture](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/test/profile.test.ts#L74)
with `profile --file` and `--perf-input` mapped 6 of 8 samples at
`--load-va 0x555555554000`, accounting for 356250 of 506250 cycles of
sample weight. Base zero mapped none. The first listed line had two
samples weighing 75000 and the second had one weighing 250000.
For cost, rank by period within each event. The donor sorts by count
first, so taking its top line would identify the wrong site. Reuse
[parsePerfScript](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/src/profile/perf-script.ts)
offline. Preserve `ipText` for addresses beyond JavaScript's exact integer
range and join with checked Rust addresses on the production side.

**Layout.** The [offline analyzer](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/src/profile/layout-sensitivity.ts#L285)
ran on `zero-layout-samples-v1` groups of `{offset, samples_ns}`. With
offset 0 fixed at `[999,1000,1001]` and offset 16 varied, `[1160,1161,1159]`
gave sensitive, `[1000,1001,999]` stable and `[700,1000,1300]` noisy at
5%. This classifies synthetic controls. The spread is relative to the
fastest median and noise uses the median within-group coefficient of
variation. Never promote the displayed speedup to a benchmark. Its live
sweep can substitute host elapsed time for zero guest microseconds and
compares return values. Require one clock, verified placement, unchanged
code and complete effects for Molt. Stop if relocation changed bytes.

### Native call attribution control

A source-checkout diagnostic on Apple ARM64 used the HF-908 candidate tree
`77d3c3176e2a94405066b7ff330005c3d1c4726c` and the dev profile. The
`dx_build_timer.py` native scenario built `bench_fib.py` cold, unchanged and
with the input changed from 30 to 36. The first two images were identical.
All three executions matched the CPython outputs (832040, 832040, 14930352).

The edited Mach-O had SHA-256
`2e573175691d82442b3e45f7fef383ccaac4448a0361cef619ba9aaa95bf911e`
and UUID `23BA30F9-88AA-3F5A-91F5-0AB02CF244F4`. The first sample had
no frames. A second warm sample attributed 197 of 199 self samples to
`py.bench_fib.fib__tf_i` with the image's context suffix. Subtracting the
slide (`0x100908000 - 0x100000000`) mapped two recursive **return PCs**
to `0x100006b2c` and `0x100006f5c`. The preceding four-byte instructions
both call `0x1000064e0`. Attribute inclusive weight to the outermost matching frame, even across
intervening helpers. Count sibling calls independently. The explorer
names an indirect ARM64 target only for an adjacent page definition,
address addition or GOT load, and call in the same decoded basic block.
Report other register calls as indirect, including a backedge into a call
that can bypass the definition.

For a repeat, match UUID, architecture and digest first. Map the selected
instruction run through the image section's address and file offset. Here
`__text` began at VA `0x100000840`, file offset `0x840`. Pass those exact
little-endian file bytes and the unslid start to the pinned reader.

~~~sh
node src/cli.ts disassemble --target linux-aarch64 --base 0x1000064e0 --hex "$hex" --json
~~~

On the contiguous 6004 bytes reported by LLVM, every one of the 1501
addresses, widths and byte strings matched. All 67 direct `bl` targets
agreed. Truncating the first recursive call to `6e fe ff` gave
`undecodable`. This checks AArch64 decoding only. The range gives no
authoritative Mach-O function extent, Linux ABI evidence or execution
count for any helper.

On the same build path, `bench_etl_orders.py` exposed two independent
failures. LLVM printed `<_setenv+0x100140378>` for the call at
`0x1000ba040`. The exact stub at `0x100140378` imports the context-qualified
`molt_module_get_global`. The old explorer counted 151 spurious `setenv`
sites in `parse_int`. Use the stub table and keep unmatched addresses
unresolved. Cold, unchanged and 800 to 801 row builds all linked, then
failed in the `dataclasses → annotationlib → ast → _ast → ast` import
cycle (HF-1336). None reached that loop. Keep this failure in the
application denominator and exclude it from speed rankings.

### Linked call identity

The [optional Rust call view](../../runtime/molt-backend/src/native_artifact_facts/calls.rs)
reads one thin linked Mach-O or ELF image with the existing object reader.
The scanner and LLVM inspect one private snapshot. A changed source or
snapshot invalidates the result. Exact entry addresses, Mach-O stubs and
supported chained fixups replace three text joins. Conflicting names and
unproved register targets stay unresolved. A printed label supplies no
identity. Only a sized symbol with complete contiguous decoding gives a
symbol extent. Observed ranges can include alignment.

On ARM64 macOS, compare the analyzer at `0abfa1cb87` and the new reader on
one symbolized dev build of `bench_fib.py` (SHA-256
`24493c313a8d4a6ece7687b369e6c2934ada280d247f2810d62ef38b69e37479`).
Both found 275 static calls across nine functions, including 67 calls
in the integer specialization and two recursive sites there. LLVM with
`--disassemble-zeroes` exposed 14 previously omitted zero words, bringing
the observed count to 5,916. Five alternating warm pairs, with the scanner
explicitly selected, gave median anatomy times of 164 and 114 ms. This
excludes building, process startup of the Python driver and guest execution.

For the same decoded functions, graph and loop analysis alone fell from
11.15 to 4.01 ms. A 2,048-block forward chain fell from 53.74 to 0.93 ms
and a cycle from 53.37 to 3.24 ms (seven alternating pairs, identical loop
sets). Forward edges alone need no dominator tree. Peak Python allocations
for the chain fell from 270.2 to 0.40 MB in separate tracemalloc runs.
The full command needs temporary storage for the snapshot and selected
disassembly. HF-686 still needs executed transitions per source site.

### What to carry into Molt

1. **Select work before decoding.** Carry the [assumptions used for
   reuse](discovery_value_flow.md#reuse-before-body-decoding) forward from
   typed decisions. A request may reuse relocatable code across placements.
   Never require final addresses or profiling input to compile.
2. **Identify the linked subject once.** Follow
   [ForeignSymbolSubject](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/src/foreign/subject.ts).
   Extend the optional [native facts reader](../../runtime/molt-backend/src/native_artifact_facts.rs)
   where attribution needs more than its existing section ranges and symbols.
   Bind image digest, target and slice, file and virtual ranges, relocation
   evidence, referenced immutable data, ABI and callee contracts. Resolve
   load bias per mapping. Deduplicate overlapping ranges by interval union.
   Keep ambiguous samples unattributed. For Wasm bind module digest, absolute
   function index including imports, type, body interval and feature set.
   Engine PCs need a separate engine mapping. Never equate them to bytecode
   offsets. Reuse [alias and relocation test cases](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/test/foreign-elf-symbols.test.ts)
   and [ambiguous Wasm selectors](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/test/wasm-symbols-disassemble-coverage.test.ts).
3. **Measure only on demand.** Join this subject to existing source and TIR
   decisions through `tools/opt_explorer.py` and retain the measurement
   context below. Borrow [sample accounting](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/src/profile/sample-map.ts#L151)
   by period and count, including unmapped totals. Its input maps hex lines.
   Molt needs linked ranges, inlining provenance and explicit unknowns.
   `tools/perf_instructions.py` counts retired instructions. Aggregate
   counts cannot supply a PC distribution.
4. **Replay claims independently.** The experimental
   [evidence reader](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/src/experimental/prove/evidence-cache.ts#L153)
   binds statement, verifier build, tool lock, verification conditions and
   payload to a caller-supplied certificate checker. Reuse its negative
   [replay cases](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/test/experimental/prove-evidence-cache-replay.test.ts).
   A stale assumption, missing checker or changed obligation prevents proof
   reuse even if object bytes match. Molt's
   [representation check](../../runtime/molt-passes/src/tir/translation_validator.rs)
   has a narrower scope than source equivalence. Neither an object hit nor
   a successful decoder comparison discharges guest differential checks.

No upstream code or fixtures are vendored. For direct copies, retain the
pin, applicable notices and [Apache 2.0 terms](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/LICENSE),
mark changes and check fixture provenance. Prefer the existing Rust readers
for permanent behavior. Drop a proposed adapter if it adds no independent
observation over the existing readers.

## Design

1. **Anchors.** One typed record per measured outcome:
   - the optimization, as a typed family: pass rule, representation, carrier, scheduler, build
     setting, or test selection;
   - the change: its Change-Id, commit or bundle;
   - the correctness verdict from an independent oracle: the differential suite, or byte-identical
     emitted programs;
   - the outcome per target cell: on deterministic axes, single-threaded instructions retired
     (HF-459) and code size; on measured axes, peak RSS and wall time, each with its run count and
     spread.

   Anchors cite existing evidence and add no measurement store of their own. They cite
   instruction-signal records (`tools/perf_instructions.py`: commit and run identity), landing
   receipts for gate wall time, and `perf_causality` attributions.
2. **Context fingerprint.** Typed features drawn from Molt's generated authorities, never prose:
   - the op-kind table and its facts;
   - the heap-kind, ABI, carrier and intrinsic manifests;
   - the pass pipeline's order and settings (doc 76);
   - the target cell: OS, architecture, backend, profile and Python version;
   - the toolchain identity;
   - the workload suite hash;
   - the digests of the code the optimization touches and reads.
3. **Models, interpretable only.** Each family has three models:
   - a SLIM score of expected gain over the context features, with an `explain()` that reads as
     arithmetic;
   - a falling rule list for the verdict (keep, reject or reopen), where each rule carries its
     action: the command that re-measures it, and its owner;
   - a Rashomon set of near-optimal models.

   No black-box model decides a verdict.
4. **Lifecycle (success story).** A landed optimization keeps its place only while its measured
   gain in the current context clears the landing bar. When a feature that drove its verdict
   changes, the registry queues a re-measurement. A gain that no longer pays reopens the entry
   with its evidence. A rejected optimization reopens in two cases: its predicted gain in the new
   context crosses the bar, or the Rashomon set disagrees about it.
5. **Experiment choice (curiosity).** A fixed re-measurement budget goes to the experiments with
   the highest expected learning progress per unit of measurement cost. Outcomes the models
   predict with confidence are not re-run. Each anchor stores its residual against the
   prediction, so surprises surface first.
6. **Contracts.** Every verdict cites its rule chain and its action. Agents query the registry
   before they design. A performance landing cites its entries. The ledger links to entries and
   does not restate them.
7. **Self-test.** A gate that cannot fail proves nothing. A planted context change must reopen a
   planted rejection, and a planted surprise must be flagged.

## Cost

| Path | Cost | Scaling |
|---|---|---|
| Anchor write | about 1 KiB of JSON per measured change (identifiers and digests) | linear in measurements |
| Fingerprint | digests the generated authorities already compute | constant per run |
| Model fit | sparse models over thousands of anchors, offline; an estimate of milliseconds to seconds that Phase 2 measures (SLIM is an integer program, and Rashomon enumeration grows with depth) | per family |
| Query | an index lookup by family or path | constant |
| Re-measurement | the scoreboard's existing cost, spent where expected learning is highest | bounded by the budget |

None of this enters the user's compile path.

## Phases

1. Anchors, the fingerprint and `query`, seeded from doc 75 §4, HF-263's measured rejection, the
   ledger's measured rejections, the gate-speed measurements (HF-457, HF-334), and the April
   compiler PGO verdict (de0c1b22b: about 0% while the backend was 1.5% of compile wall clock). Verdicts
   start as hand-written falling rules, each with its evidence.
2. Fit SLIM scores and learned rule lists for each family that has enough anchors. Add the
   reopen trigger on fingerprint changes.
3. Add the Rashomon disagreement queue and the curiosity budget.

## Sources

1. tsrs at commit 89ea430, `notes/README.md` and `notes/perf-round2-followups.md`:
   https://github.com/oxc-project/tsrs
2. Pact, `src/tac/autopilot_rudin_daubechies/`, `src/tac/preflight_rudin_daubechies/`
   (`PreflightFallingRule.recommended_fix`) and `AGENTS.md` ("Preflight failure messages must cite
   the rule chain"): https://github.com/adpena/comma-lab
3. Ustun, Rudin. Supersparse linear integer models for optimized medical scoring systems. Machine
   Learning 102, 2016.
4. Wang, Rudin. Falling Rule Lists. AISTATS 2015.
5. Semenova, Rudin, Parr. On the Existence of Simpler Machine Learning Models (the Rashomon
   ratio). ACM FAccT 2022.
6. Lin, Zhong, Hu, Rudin, Seltzer. Generalized and Scalable Optimal Sparse Decision Trees. ICML
   2020.
7. Schmidhuber, Zhao, Wiering. Shifting Inductive Bias with Success-Story Algorithm, Adaptive
   Levin Search, and Incremental Self-Improvement. Machine Learning 28(1):105–130, 1997.
8. Schmidhuber. Formal Theory of Creativity, Fun, and Intrinsic Motivation (1990–2010). IEEE
   Transactions on Autonomous Mental Development 2(3):230–247, 2010.
9. Schmidhuber. Learning Complex, Extended Sequences Using the Principle of History Compression.
   Neural Computation 4(2):234–242, 1992.
10. Wang, Piękos, Li, Laakom, Chen, Ostaszewski, Zhuge, Schmidhuber. Huxley-Gödel Machine:
    Human-Level Coding Agent Development by an Approximation of the Optimal Self-Improving
    Machine. ICLR 2026; arXiv:2510.21614. Code: https://github.com/metauto-ai/HGM
11. Zhang, Hu, Lu, Lange, Clune. Darwin Gödel Machine: Open-Ended Evolution of Self-Improving
    Agents. arXiv:2505.22954, 2025.
12. Schmidhuber. Gödel Machines: Fully Self-Referential Optimal Universal Self-Improvers. In
    Artificial General Intelligence, Springer, 2007 (arXiv:cs/0309048, 2003).
13. Novikov et al. (Google DeepMind). AlphaEvolve: A coding agent for scientific and algorithmic
    discovery. arXiv:2506.13131, 2025.
14. Rudin et al. Position: Amazing Things Come From Having Many Good Models. ICML 2024, PMLR
    235:42783–42795.
15. SORTeD Rashomon Sets of Sparse Decision Trees: Anytime Enumeration. arXiv:2511.03344, 2025.
16. REALITrees: Rashomon Ensemble Active Learning for Interpretable Trees. arXiv:2603.22750, 2026.
17. Daubechies, Defrise, De Mol. An iterative thresholding algorithm for linear inverse problems
    with a sparsity constraint. Communications on Pure and Applied Mathematics 57(11):1413–1457,
    2004.
18. Daubechies, DeVore, Fornasier, Güntürk. Iteratively reweighted least squares minimization for
    sparse recovery. Communications on Pure and Applied Mathematics 63(1):1–38, 2010.
19. Daubechies. Ten Lectures on Wavelets. SIAM, 1992.
20. Siegmund, Grebhahn, Apel, Kästner. Performance-influence models for highly configurable
    systems. ESEC/FSE 2015.
21. Zhang, Guo, Blais, Czarnecki. Performance prediction of configurable software systems by
    Fourier learning. ASE 2015.
22. Ha, Zhang. Performance-influence model for highly configurable software with Fourier learning
    and Lasso regression. ICSME 2019.
23. Trofin, Qian, Brevdo, Lin, Choromanski, Li. MLGO: a Machine Learning Guided Compiler
    Optimizations Framework. arXiv:2101.04808, 2021; https://llvm.org/docs/MLGO.html
24. Lopes, Lee, Hur, Liu, Regehr. Alive2: Bounded Translation Validation for LLVM. PLDI 2021.
25. Willsey, Nandi, Wang, Flatt, Tatlock, Panchekha. egg: Fast and Extensible Equality
    Saturation. POPL 2021.
26. Cranelift `cranelift-egraph` (acyclic e-graphs): https://docs.rs/cranelift-egraph
