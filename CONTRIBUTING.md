# Contributing

To report a compiler bug, include the smallest failing Python program, its expected
CPython output, the Molt command and output, the commit or version, and the target.
For a build or installation failure, include relevant fields from `molt doctor --json`
and remove private paths or credentials before sharing. Use the
[issue tracker](https://github.com/adpena/molt/issues). For a security issue, use
the [security reporting procedure](docs/SECURITY.md).

For a local change, start with the [source checkout guide](docs/getting-started.md).
Run the test that exercises the changed behavior and include its output with the
patch. Maintainers use the [integration workflow](docs/ops/INTEGRATION.md) to
select the remaining checks and land the change.

## Workflow

1. Read [AGENTS.md](AGENTS.md), [docs/CANONICALS.md](docs/CANONICALS.md), and [docs/ROOT_LAYOUT.md](docs/ROOT_LAYOUT.md) before changing behavior, structure, or docs.
2. Keep work on `main` unless explicit user approval says otherwise.
3. Use canonical artifact roots only. Public users may compile in place, use
   default Molt/Cargo locations, or pass explicit output/target flags; the
   external artifact-root policy is for maintainer/agent development and proof
   lanes only.
   - `<artifact root>/target` for Cargo and build state. `molt.dx.artifact_root`
     chooses the artifact root: `MOLT_EXT_ROOT` when set, else the checkout
     family root (`<root>` for `<root>/molt-src`), or the clone itself for a
     plain clone.
   - `bench/results/` for benchmark outputs
   - `logs/` for durable logs
   - Run scratch from `molt.dx.scratch_dir` or `scratch_root`:
     `<artifact root>/tmp`, or a per-checkout folder under the host temp root
     for a plain clone. Scratch never lands in the checkout; the structural
     audit (`scratch_authority_bypasses`) rejects a new `<root>/tmp`
     derivation or a direct `MOLT_EXT_ROOT` read.
4. Update docs in the same change when structure, workflow, or semantics move.
   Follow the [public source boundary](docs/ROOT_LAYOUT.md#review-rule): do not
   commit logs, scratch plans, agent handoffs, or machine-specific state. Keep
   durable user/contributor documentation in its existing canonical home.
5. Remove dead files, duplicate paths, and stale references instead of preserving legacy layout.
6. Start every nontrivial change by naming one narrow aperture: the invariant,
   command family, file cluster, authority surface, or failing execution path
   that exposes the real structure. The aperture is the entry point, not the
   deliverable, commit size, or smallest-next-chip plan.
7. If a maintainer says "tiny slice", "rip it open", or says the work is being
   sliced too small, treat that as a binding scope correction: finish the live
   structural rip exposed by the aperture instead of converting it into
   checkpoint commits.

## Quality Bar

- Prefer canonical homes over ad hoc files or directories.
- No silent fallback paths for missing features or missing infrastructure.
- No test-only hacks, compatibility shims, or narrow fixes that leave structural debt behind.
- Do not optimize for tiny visible progress. Use the tiny slice only as the
  opening aperture, then identify the whole bug class or duplicated-authority
  cluster behind it and land an end-state subsystem cut that removes every
  sibling source of truth in that boundary.
- Once structure is exposed, choose the bold coherent unit over the comfortable
  checkpoint: no local minima, no smallest-next-chip progress, and no excessive
  test/conformance/proof apparatus as a substitute for changing the
  architecture.
- Convenient tiny-chip progress is a project failure mode: it preserves scattered
  authority while pretending to create velocity. When a maintainer says a change
  is too narrow, widen the work to the coherent structural class instead of
  defending or renaming the narrow cut.
- **Structural aperture, full rip.** The legitimate bounded unit is a
  complete structural rip through one invariant, authority cluster, or execution
  path: the missing IR fact, the one authority, the ownership boundary, and the
  whole bug class it exposes inside that boundary, with zero workarounds. A plan
  is not a deliverable. Narrow the entry point only to expose the structure; once
  exposed, widen to every sibling authority and consumer needed to delete the old
  lane. Never patch the surface, never boil the ocean, and never mistake a
  checkpoint chip for engineering progress.
- **Tiny slice and rip it open.** This is binding operator policy. A tiny slice
  is the entry aperture, not the deliverable or work-size limit. It means one
  concrete invariant, command family, file cluster, authority surface, or failing
  execution path that exposes the real structure; then rip through all sibling
  consumers needed to delete or unify the duplicate lane before moving on.
- **No god files by default.** `tools/structural_audit.py --check` is the
  automated ratchet for god-file count, maximum god-file size,
  structural-god-file region pressure, duplicate-authority drift, and
  structural-debt markers. Every landing and the
  `repository.structural-debt` proof-plan row run it. New
  packages/modules should keep one authority per file cluster; do not repin
  `tools/structural_audit_baseline.json` unless a maintainer explicitly accepts
  the debt and records the retirement path.
- Crash recovery is the exception that proves the rule: after Codex, Claude,
  Desktop, WSL bridging, process custody, subagent orchestration, or a guarded
  command crashes, stalls, disappears, or gets manually killed, stabilize the
  control plane by reducing concurrency and recording death-capsule evidence.
  Recovery does not authorize tiny chips; the landing still has to delete or
  unify a real authority without leaving duplicate paths behind.
- In recovery mode, keep exactly one active structural arc and one bounded proof
  lane. Use subagents only for disjoint mapping or migration inside that arc,
  not for parallel proof storms or status traffic.
- Process cleanup is allowed only for live-proved Molt-owned workers: build,
  test, bench, backend-daemon, runtime-child, or guard-owned process groups whose
  current identity proves they belong to this repo's Molt work. Codex, Claude,
  app-server, renderer, node-repl, MCP/plugin helpers, shell hosts, Git pollers,
  and ancestor/control-plane processes are never cleanup targets.
- The cleanup classifier authority is `src/molt/process_model.py`.
  If a change touches process cleanup, process sampling, or kill eligibility for
  Codex/Claude/app-server/node-repl boundaries, update that classifier and its
  host-control tests instead of adding one-off process-name matches elsewhere.
- Only Molt processes should ever be cleaned for Molt work. Do not clean, kill,
  restart, rewrite, or repair Codex/Claude/app control-plane state as a side
  effect of recovering a Molt command unless the operator explicitly asks for
  Codex or Claude app repair.
- Keep repo-facing docs and examples accurate after every move or rename.
- Verify only the claims you make. Fresh command output is required for
  correctness/performance/support claims, but broad proof lanes are not a
  substitute for finishing the structural change.

## Required Verification

- Use a bounded evidence budget: run one static or targeted check that can catch
  integration mistakes for the complete structural work class you touched. Do
  not shrink the implementation to match an easier proof lane.
- After syncing the development environment, install the configured hooks with
  `uv run pre-commit install`. They validate staged changes on
  commit, including the public-source artifact boundary.
- Install Molt's managed Git hooks once per clone with
  `uv run python tools/install_git_hooks.py`: the `commit-msg`
  attribution policy. `tools/molt_dev.py lane start` refreshes them for each
  new lane.
- Commit messages and pull requests carry no AI attribution: no
  `Co-Authored-By: Claude` trailer and no "Generated with Claude Code" footer.
  The `commit-msg` hook and CI's `repository_policy` family
  (`tools/check_commit_attribution.py`) reject them.
- Keep pre-commit hooks read-only. Formatting and automatic fixes must be run
  explicitly before staging so commit hooks cannot rewrite files mid-commit.
- Use the canonical CLI DX surface for repo-wide proof only when making a
  repo-wide claim, preparing release/merge evidence, or responding to an
  explicit maintainer request:
  - `molt setup`
	  - `molt doctor`
	  - `molt validate --suite smoke`
	  - `molt validate --suite custody-proof`
	  - `molt validate`
- For repo-structure changes, verify:
  - moved paths are updated everywhere relevant
  - canonical docs link to live files
  - no stale references remain to removed directories
  - artifact and cache locations follow policy

## Documentation Contract

- `docs/` is canonical, reader-facing documentation only.
- Internal planning, agent memory, scratch notes, and quarantine bundles stay outside the repo.
- Root should stay limited to stable entrypoints, manifests, and approved top-level directories.
