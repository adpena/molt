#!/usr/bin/env python3
from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
from pathlib import Path
from collections.abc import Mapping

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

ROOT = Path(__file__).resolve().parents[1]
RUST_NIGHTLY = (
    (ROOT / "config" / "rust_nightly_toolchain.txt").read_text(encoding="utf-8").strip()
)
RUNTIME_DIR = ROOT / "runtime/molt-runtime"
ROOT_FUZZ_DIR = ROOT / "fuzz"
RUNTIME_FUZZ_DIR = RUNTIME_DIR / "fuzz"

from tools import harness_memory_guard  # type: ignore  # noqa: E402

from molt.cargo_execution_policy import admit_cargo_build  # noqa: E402
from molt.dx import scratch_dir  # noqa: E402

SANITIZERS = {
    "asan": "address",
    "tsan": "thread",
    "ubsan": "undefined",
}
MIRI_CANARY = "miri_canary::an_address_from_a_word_is_not_a_pointer"
MIRI_STRICT_REPORT = "unsupported operation: integer-to-pointer casts"


def _miri_tmp_root(env: Mapping[str, str] | None = None) -> Path:
    env_view = os.environ if env is None else env
    explicit = env_view.get("MOLT_DIFF_TMPDIR") or env_view.get("TMPDIR")
    if explicit:
        return Path(explicit).expanduser()
    return scratch_dir(ROOT, "runtime_safety/miri", env_view)


def _run(
    cmd: list[str],
    env: dict[str, str] | None = None,
    cwd: Path | None = None,
    log_path: Path | None = None,
    capture: bool = False,
) -> None:
    run_env = harness_memory_guard.canonical_harness_env(
        env if env is not None else os.environ,
        repo_root=ROOT,
    )
    admit_cargo_build(cmd, cwd=cwd or ROOT, env=run_env)
    capture = capture or log_path is not None
    result = harness_memory_guard.guarded_completed_process(
        cmd,
        prefix="MOLT_RUNTIME_SAFETY",
        cwd=cwd or ROOT,
        env=run_env,
        capture_output=capture,
        text=True,
    )
    if capture:
        output = (result.stdout or "") + (result.stderr or "")
        sys.stdout.write(output)
        if log_path is not None:
            log_path.parent.mkdir(parents=True, exist_ok=True)
            log_path.write_text(output, encoding="utf-8")
    if result.returncode != 0:
        raise subprocess.CalledProcessError(
            result.returncode,
            cmd,
            output=result.stdout,
            stderr=result.stderr,
        )


def _require_tool(name: str) -> None:
    if shutil.which(name) is None:
        raise SystemExit(f"{name} not found in PATH")


def _fuzz_workspace_for_target(target: str) -> Path:
    runtime_manifest = RUNTIME_FUZZ_DIR / "Cargo.toml"
    if runtime_manifest.exists():
        text = runtime_manifest.read_text(encoding="utf-8")
        if f'name = "{target}"' in text:
            return RUNTIME_FUZZ_DIR
    root_manifest = ROOT_FUZZ_DIR / "Cargo.toml"
    if root_manifest.exists():
        text = root_manifest.read_text(encoding="utf-8")
        if f'name = "{target}"' in text:
            return ROOT_FUZZ_DIR
    raise SystemExit(f"unknown fuzz target: {target}")


def run_sanitizer(kind: str, log_dir: Path | None) -> None:
    sanitizer = SANITIZERS[kind]
    env = os.environ.copy()
    env["RUSTFLAGS"] = f"-Z sanitizer={sanitizer}"
    env["RUSTDOCFLAGS"] = env["RUSTFLAGS"]
    log_path = log_dir / f"runtime_{kind}.log" if log_dir else None
    _run(
        [
            "cargo",
            f"+{RUST_NIGHTLY}",
            "test",
            "-p",
            "molt-runtime",
            "--all-targets",
        ],
        env=env,
        log_path=log_path,
    )


def run_miri(packages: list[str], log_dir: Path | None) -> None:
    """Run the lib tests of ``packages`` under Miri with strict provenance."""
    env = os.environ.copy()
    # Set, never inherited: an ambient flag could turn a check off.
    env["MIRIFLAGS"] = "-Zmiri-strict-provenance -Zmiri-disable-isolation"
    miri_tmp = _miri_tmp_root(env)
    miri_tmp.mkdir(parents=True, exist_ok=True)
    env.setdefault("TMPDIR", str(miri_tmp))
    miri = ["cargo", f"+{RUST_NIGHTLY}", "miri", "test", "--locked", "--lib"]
    canary = ["-p", "molt-codegen-abi", "--", "--ignored", "--exact", MIRI_CANARY]
    try:
        _run([*miri, *canary], env=env, capture=True)
    except subprocess.CalledProcessError as error:
        report = f"{error.stdout}{error.stderr}"
    else:
        raise SystemExit(f"miri: {MIRI_CANARY} ran, so strict provenance is off")
    if MIRI_STRICT_REPORT not in report:
        raise SystemExit(f"miri: {MIRI_CANARY} failed without the strict report")
    _run(
        [*miri, "--no-fail-fast", *(f"--package={name}" for name in packages)],
        env=env,
        log_path=log_dir / "runtime_miri.log" if log_dir else None,
    )


def run_fuzz(target: str, runs: int, log_dir: Path | None) -> None:
    cmd = ["cargo", f"+{RUST_NIGHTLY}", "fuzz", "run", target]
    if runs > 0:
        cmd.extend(["--", f"-runs={runs}"])
    log_path = log_dir / f"runtime_fuzz_{target}.log" if log_dir else None
    _run(cmd, cwd=_fuzz_workspace_for_target(target), log_path=log_path)


def run_clippy(log_dir: Path | None) -> None:
    log_path = log_dir / "runtime_clippy.log" if log_dir else None
    _run(
        [
            "cargo",
            "clippy",
            "--config",
            'build.warnings="deny"',
            "-p",
            "molt-runtime",
            "--all-targets",
        ],
        log_path=log_path,
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="Runtime safety entrypoints")
    sub = parser.add_subparsers(dest="command", required=True)

    for name in SANITIZERS:
        sub.add_parser(name, help=f"run {name} sanitizer")

    miri = sub.add_parser("miri", help="run lib tests under Miri, strict provenance")
    miri.add_argument("packages", nargs="+", metavar="PACKAGE")

    fuzz = sub.add_parser("fuzz", help="run cargo-fuzz target")
    fuzz.add_argument("--target", default="string_ops", help="fuzz target name")
    fuzz.add_argument(
        "--runs",
        type=int,
        default=10_000,
        help="number of fuzz iterations (0 for unlimited)",
    )
    sub.add_parser("clippy", help="run clippy on molt-runtime")
    parser.add_argument(
        "--log-dir",
        default=str(ROOT / "logs"),
        help="write command output to log files (disable with --log-dir=)",
    )

    args = parser.parse_args()

    log_dir = None if args.log_dir == "" else Path(args.log_dir)

    _require_tool("cargo")
    if args.command == "fuzz":
        _require_tool("cargo-fuzz")

    if args.command in SANITIZERS:
        run_sanitizer(args.command, log_dir)
    elif args.command == "miri":
        run_miri(args.packages, log_dir)
    elif args.command == "fuzz":
        run_fuzz(args.target, args.runs, log_dir)
    elif args.command == "clippy":
        run_clippy(log_dir)
    else:
        parser.print_help()
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
