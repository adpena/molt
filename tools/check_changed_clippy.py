#!/usr/bin/env python3
"""Lint every Cargo package a change reaches with the proof plan's clippy cells.

CI runs Clippy with Cargo-owned warning denial in all integration tiers, but no
landing gate did, so lints reached main unseen (HF-318). This gate closes that
path. The pre-push lint commands in tools/proof_plan.toml and their canonical Cargo
operations stay the authority for features, targets and profiles; the gate runs
each registered command whose packages the change reaches. An equivalent declared host cell supplies its own
identity and execution budget; commands without one remain unchanged:

* a changed path inside a workspace member touches that member, and the change
  reaches every member that depends on it (any dependency kind), since an API
  change can raise a lint in a dependent;
* lock and understood local-patch changes reach consumers in the union of the
  base and current locked graphs; policy changes and unproven identities reach
  the whole workspace, as does shared Rust source outside Cargo projects;
* a path inside a separate Cargo project (excluded or standalone) reaches that
  project, as does a reached member the project path-depends on, read from its
  own manifests; rust-toolchain.toml, clippy.toml and .cargo/ reach them all;
* a `--workspace` command covers every member, a `-p` command its packages,
  and a Cargo command with its own `cwd` or `--manifest-path` the separate
  project there, whatever its subcommand.

Each selected command runs with its declared toolchains projected exactly as
tools/toolchain_env.py projects them, so the gate and CI lint the same cells.
The declared `--config build.warnings="deny"` rejects emitted lint warnings,
including cached diagnostics, without changing Clippy compiler arguments.
Cargo replays cached results for unchanged crates; a warm target pays only for
the reached crates. Presubmit (`--mode presubmit`, HF-1047) defers to
postsubmit each lint built in a profile whose root is `release` or with
`--no-default-features` (the stdlib-tier and release backend cells): each is
printed by command id, and postsubmit runs every selected command. A successful gate runs every selected cell; the first
failed cell stops the gate without launching later cells.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from collections.abc import Iterable, Mapping
from pathlib import Path, PurePosixPath

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

ROOT = bind_repository_imports(__file__)

from molt.cargo_execution_policy import (  # noqa: E402
    admit_cargo_build,
    load_ci_cargo_policy,
)
from molt.cargo_workspace import (  # noqa: E402
    cargo_profile_root,
    require_cargo_workspace_root,
)
from tools.command_execution import CommandExecutor  # noqa: E402
from tools.proof_command_argv import _basename  # noqa: E402
from tools.proof_queue_pkg import command_admission  # noqa: E402
from tools.runtime_test_gate_plan import lint_cargo_operation  # noqa: E402
from tools.proof_plan import (  # noqa: E402
    LANDING_MODES,
    LandingModeName,
    ProofCommand,
    ProofPlan,
    _normalized_arch,
    _normalized_os,
)
from tools.cargo_reach import (  # noqa: E402
    base_reader,
    changed_paths,
    consuming_projects,
    Reach,
    Workspace,
    dependency_reach,
)
from tools.toolchain_env import (  # noqa: E402
    ToolchainNotProvisioned,
    toolchain_environment,
)

COMMANDS = CommandExecutor.for_file(__file__, stem="MOLT_DEV")
LOCAL_TIER = "pre-push"


def clippy_argv(command: ProofCommand) -> tuple[str, ...] | None:
    """Project lint scope while keeping the registered execution command intact."""
    argv = command.argv
    if _basename(argv[0]) in {"cargo", "cargo.exe"}:
        invocation = command_admission.parse_cargo_invocation(argv)
        return argv if invocation.subcommand == "clippy" else None
    if "cargo" not in command.toolchains:
        return None
    envelope = command_admission.envelope_for_command(argv)
    arguments = command_admission.runtime_gate_arguments(envelope)
    if arguments is None:
        return None
    operation = lint_cargo_operation(arguments.policy, arguments.profile, cargo="cargo")
    if operation is None:
        return None
    invocation = command_admission.parse_cargo_invocation(operation.command)
    if invocation.subcommand != "clippy":
        raise ValueError(f"{command.id}: lint operation does not invoke Cargo clippy")
    return operation.command


def project_of(command: ProofCommand) -> str | None:
    """The separate Cargo project a Cargo command runs in (`cwd` or
    `--manifest-path`); None for the root workspace or a non-Cargo command."""
    if _basename(command.argv[0]) not in {"cargo", "cargo.exe"}:
        return None
    if (cwd := command.data.get("cwd")) is not None:
        return PurePosixPath(cwd).as_posix()
    invocation = command_admission.parse_cargo_invocation(command.argv)
    manifests = [
        value for name, value in invocation.option_values if name == "--manifest-path"
    ]
    directory = PurePosixPath(manifests[-1]).parent.as_posix() if manifests else "."
    return None if directory == "." else directory


def clippy_packages(command: ProofCommand) -> frozenset[str] | None:
    """Packages a workspace clippy operation lints; None means every member."""
    argv = clippy_argv(command)
    if argv is None:
        raise ValueError(f"{command.id}: command has no Cargo clippy operation")
    invocation = command_admission.parse_cargo_invocation(argv)
    if "--workspace" in invocation.flags:
        return None
    packages = {
        value for name, value in invocation.option_values if name == "--package"
    }
    if not packages:
        raise ValueError(
            f"{command.id}: a clippy command must name --workspace, -p or a cwd"
        )
    return frozenset(packages)


def _execution_contract(command: ProofCommand) -> str:
    """Ignore only scheduling coordinates; new execution fields must match too."""
    return json.dumps(
        {
            key: value
            for key, value in command.data.items()
            if key
            not in {
                "id",
                "family",
                "cell",
                "tiers",
                "timeout_budget",
                "timeout_seconds",
            }
        },
        sort_keys=True,
    )


def local_clippy_commands(plan: ProofPlan) -> tuple[ProofCommand, ...]:
    host = (_normalized_os(), _normalized_arch())
    host_cells = {
        cell.id
        for cell in plan.matrix_cells
        if (cell.data["os"], cell.data["arch"]) == host
    }
    clippy = tuple(
        command
        for command in plan.commands
        if clippy_argv(command) is not None or project_of(command) is not None
    )
    host_commands: dict[str, list[ProofCommand]] = {}
    for command in clippy:
        if command.data["cell"] in host_cells:
            host_commands.setdefault(_execution_contract(command), []).append(command)
    selected: dict[str, ProofCommand] = {}
    for command in clippy:
        if LOCAL_TIER not in command.data.get("tiers", ()):
            continue
        if command.data["cell"] not in host_cells:
            equivalent = host_commands.get(_execution_contract(command), ())
            if len(equivalent) > 1:
                raise ValueError(
                    f"{command.id}: multiple equivalent clippy cells for "
                    f"{host[0]}/{host[1]}: "
                    + ", ".join(candidate.id for candidate in equivalent)
                )
            if equivalent:
                command = equivalent[0]
        selected[command.id] = command
    return tuple(selected.values())


def select(
    commands: Iterable[ProofCommand],
    change: Reach,
    consumers: Mapping[str, frozenset[str]] | None = None,
) -> tuple[tuple[ProofCommand, str], ...]:
    """Commands the change reaches, each with the reason it was selected.
    `consumers` maps a separate project to the reached members it
    path-depends on (`cargo_reach.consuming_projects`)."""
    selected: list[tuple[ProofCommand, str]] = []
    for command in commands:
        project = project_of(command)
        if project is not None:
            if change.toolchain:
                selected.append((command, "Rust toolchain or clippy configuration"))
            elif project in change.projects:
                selected.append((command, f"changed project {project}"))
            elif reached := (consumers or {}).get(project):
                members = ", ".join(sorted(reached))
                selected.append((command, f"{project} path-depends on {members}"))
            continue
        covered = clippy_packages(command)
        if not change.packages:
            continue
        if change.whole_workspace:
            selected.append((command, "whole workspace"))
        elif covered is None:
            selected.append((command, ", ".join(sorted(change.packages))))
        elif reached := sorted(covered & change.packages):
            selected.append((command, ", ".join(reached)))
    return tuple(selected)


def presubmit_deferral(command: ProofCommand, *, root: Path = ROOT) -> str | None:
    """Why presubmit leaves ``command`` to postsubmit, or None to run it.

    A lint in a profile whose root is `release` repeats the dev lint without
    debug assertions; a `--no-default-features` lint proves a feature tier
    builds clean. Both are feature-gating proofs postsubmit owns. A
    separate project has only its own cell, so it always runs.
    """
    if project_of(command) is not None:
        return None
    argv = clippy_argv(command)
    if argv is None:
        raise ValueError(f"{command.id}: command has no Cargo clippy operation")
    invocation = command_admission.parse_cargo_invocation(argv)
    profiles = [
        value for name, value in invocation.option_values if name == "--profile"
    ]
    profile = (
        profiles[-1]
        if profiles
        else ("release" if "--release" in invocation.flags else "dev")
    )
    if cargo_profile_root(root, profile) == "release":
        return f"release profile ({profile})"
    if "--no-default-features" in invocation.flags:
        return "feature tier (--no-default-features)"
    return None


def run(command: ProofCommand, plan: ProofPlan) -> int:
    env = dict(os.environ)
    env.update(
        toolchain_environment(plan, plan.required_toolchains(command), environ=env)
    )
    cwd = ROOT / str(command.data.get("cwd", "."))
    operation = command.argv if project_of(command) else clippy_argv(command)
    if operation is None:
        raise ValueError(f"{command.id}: command has no Cargo clippy operation")
    if operation == command.argv:
        admit_cargo_build(operation, cwd=cwd, env=env)
    # A registered driver admits its actual Cargo operation after resolving
    # its managed C ABI; do not feed Python argv to Cargo admission here.
    # The plan's timeout is CI's, which starts from a restored warm cache. A
    # landing's first clippy in a checkout target is cold, so the gate takes
    # the Cargo execution policy's cold budget when it is the larger one.
    cold = load_ci_cargo_policy().execution_budgets.timeout_seconds("cold")
    result = COMMANDS.run(
        command.argv,
        cwd=cwd,
        env=env,
        timeout=float(max(int(command.data["timeout_seconds"]), cold)),
    )
    return result.returncode


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    parser.add_argument(
        "--base",
        default="origin/main",
        help="compare against the merge base with this ref (default: origin/main)",
    )
    parser.add_argument(
        "--mode",
        choices=LANDING_MODES,
        required=True,
        help="presubmit defers release-profile and feature-tier lints to "
        "postsubmit; postsubmit runs every selected command",
    )
    parser.add_argument(
        "--dry-run", action="store_true", help="print the selection; run nothing"
    )
    args = parser.parse_args(argv)
    mode: LandingModeName = args.mode
    plan = ProofPlan.load()
    paths = changed_paths(args.base)
    workspace = Workspace.load(ROOT)
    change = dependency_reach(workspace, paths, base_reader(args.base))
    commands = local_clippy_commands(plan)
    projects = {project for command in commands if (project := project_of(command))}
    try:
        # A project's manifests are read only once its boundary is admitted.
        for project in sorted(projects):
            require_cargo_workspace_root(ROOT / project / "Cargo.toml")
        consumers = consuming_projects(workspace, projects, change.packages)
    except ValueError as exc:
        print(f"changed-clippy: {exc}", file=sys.stderr)
        return 1
    selected = select(commands, change, consumers)
    if mode == "presubmit":
        kept: list[tuple[ProofCommand, str]] = []
        for command, reason in selected:
            if (deferral := presubmit_deferral(command)) is not None:
                print(
                    f"changed-clippy: deferred to postsubmit: {command.id} ({deferral})"
                )
            else:
                kept.append((command, reason))
        selected = tuple(kept)
    if not selected:
        print("changed-clippy: no Cargo package reached; nothing to lint")
        return 0
    try:
        # Admit every selected project before compiling any of them. A later
        # standalone failure must not follow a full workspace clippy build.
        for command, _reason in selected:
            require_cargo_workspace_root(
                ROOT / (project_of(command) or ".") / "Cargo.toml"
            )
    except ValueError as exc:
        print(f"changed-clippy: {exc}", file=sys.stderr)
        return 1
    for command, reason in selected:
        print(f"changed-clippy: {command.id} ({reason})")
    if args.dry_run:
        return 0
    for command, _reason in selected:
        print(f"changed-clippy: running {' '.join(command.argv)}", flush=True)
        try:
            returncode = run(command, plan)
        except ToolchainNotProvisioned as exc:
            print(f"changed-clippy: {command.id}: {exc}", file=sys.stderr)
            return 2
        if returncode != 0:
            print(f"changed-clippy: FAILED {command.id}", file=sys.stderr)
            return 1
    print(f"changed-clippy: OK ({len(selected)} command(s))")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
