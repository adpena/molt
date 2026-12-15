from __future__ import annotations

import argparse
import os
import sys
from typing import TYPE_CHECKING
from molt.cli.output import emit_json as _emit_json


if TYPE_CHECKING:
    from molt.dx import DxProject


def _dx_project_from_cwd() -> DxProject:
    from molt.dx import DxProject
    from molt.source_root import compiler_source_root

    root = compiler_source_root()
    return DxProject(root)


def _handle_env(args: argparse.Namespace) -> int:
    from molt.dx import DX_ENV_KEYS, dx_env_payload, render_env

    project = _dx_project_from_cwd()
    env = project.dx_env(os.environ, create_dirs=args.create_dirs)
    keys = tuple(key for key in DX_ENV_KEYS if key in env)
    if args.json:
        _emit_json(dx_env_payload(env, keys), json_output=True)
        return 0
    sys.stdout.write(render_env(env, keys, args.format))
    sys.stdout.write("\n")
    return 0


def _handle_run(args: argparse.Namespace) -> int:
    command = list(args.child_command)
    if command and command[0] == "--":
        command = command[1:]
    if not command:
        print("molt dx run: command required after --", file=sys.stderr)
        return 2
    from molt.cli.command_runtime import (
        _CLI_MEMORY_GUARD_PREFIX,
        _run_completed_command,
    )

    from molt.cargo_execution_policy import cargo_command_options, cargo_compiles

    project = _dx_project_from_cwd()
    env = project.dx_env(os.environ, create_dirs=True)
    if cargo_compiles(command):
        from molt.wasi_sdk_identity import SDK_CARGO_TARGETS

        target, _ = cargo_command_options(command)
        target = target or env.get("CARGO_BUILD_TARGET")
        if target in SDK_CARGO_TARGETS:
            from molt.llvm_toolchain import apply_provisioned_wasm_toolchain
            from molt.process_environment import (
                ProcessEnvironment,
                ProcessEnvironmentBuilder,
            )

            projected = ProcessEnvironmentBuilder(env)
            if not apply_provisioned_wasm_toolchain(
                project.root, projected, rust_target=target
            ):
                print(
                    f"molt dx run: {target} requires the provisioned WASI SDK",
                    file=sys.stderr,
                )
                return 2
            env = ProcessEnvironment(projected)
    result = _run_completed_command(
        command,
        cwd=project.root,
        env=env,
        capture_output=False,
        memory_guard_prefix=_CLI_MEMORY_GUARD_PREFIX,
    )
    from molt.dx import collect_checkout_state_after_result

    if not env.get("MOLT_PROOF_QUEUE"):
        collect_checkout_state_after_result(env, cwd=project.root)
    return result.returncode


def _handle_check(args: argparse.Namespace) -> int:
    # The toolchain report imports the setup and runtime machinery; the parser
    # imports this module, so only the check command pays for it.
    from molt.cli.setup_readiness import (
        _build_toolchain_report,
        _toolchain_report_data,
        _toolchain_report_status,
    )

    project = _dx_project_from_cwd()
    report = _build_toolchain_report(project.root)
    payload = {
        "kind": "molt_dx_check",
        "status": _toolchain_report_status(report),
        **_toolchain_report_data(report),
        "warnings": report.warnings,
        "errors": report.errors,
    }
    if args.json:
        _emit_json(payload, json_output=True)
    else:
        for check in report.checks:
            marker = "ok" if check.get("ok") else str(check.get("level", "error"))
            sys.stdout.write(f"{marker}: {check.get('name')}: {check.get('detail')}\n")
            for advice in check.get("advice", []):
                sys.stdout.write(f"  - {advice}\n")
    if report.errors:
        return 1
    if args.strict and report.warnings:
        return 1
    return 0


def handle_dx_command(args: argparse.Namespace) -> int:
    if args.dx_command == "env":
        return _handle_env(args)
    if args.dx_command == "run":
        return _handle_run(args)
    if args.dx_command == "check":
        return _handle_check(args)
    print("molt dx: subcommand required", file=sys.stderr)
    return 2


def add_dx_parser(
    subparsers: argparse._SubParsersAction[argparse.ArgumentParser],
) -> argparse.ArgumentParser:
    dx_parser = subparsers.add_parser(
        "dx",
        help="Inspect and run with canonical cross-platform developer environment facts",
        description=(
            "Resolve Molt developer-environment facts from the current checkout. "
            "The command syntax is the same on Windows, macOS, and Linux; OS and "
            "architecture differences are resolved by the tool."
        ),
    )
    dx_subparsers = dx_parser.add_subparsers(dest="dx_command", title="dx commands")

    env_parser = dx_subparsers.add_parser(
        "env",
        help="Print canonical developer environment facts",
        description=(
            "Print the canonical Molt developer environment: artifact roots, "
            "session id, daemon socket directory, and "
            "cache-retention defaults."
        ),
    )
    env_parser.add_argument(
        "--format",
        choices=("dotenv", "posix", "powershell", "cmd", "json"),
        default="dotenv",
        help="Output format (default: dotenv, the shell-neutral form).",
    )
    env_parser.add_argument(
        "--create-dirs",
        action="store_true",
        help="Create resolved artifact/cache/socket directories before printing.",
    )
    env_parser.add_argument("--json", action="store_true", help="Emit JSON output.")

    run_parser = dx_subparsers.add_parser(
        "run",
        help="Run a command under the canonical developer environment",
        description=(
            "Run a child command with the same canonical Molt DX environment that "
            "`molt dx env` prints. Use `--` before the child command."
        ),
    )
    run_parser.add_argument("child_command", nargs=argparse.REMAINDER)
    check_parser = dx_subparsers.add_parser(
        "check",
        help="Check canonical developer toolchain facts",
        description=(
            "Check the same cross-platform developer toolchain facts used by "
            "setup validation, including LLVM backend llvm-config discovery."
        ),
    )
    check_parser.add_argument("--json", action="store_true", help="Emit JSON output.")
    check_parser.add_argument(
        "--strict",
        action="store_true",
        help="Exit nonzero for warnings as well as errors.",
    )
    return dx_parser
