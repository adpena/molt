"""Run Monty conformance suite through Molt compilation.

Unlike run_monty_conformance.py (which runs against CPython), this runner
compiles each .py file through Molt's internal batch build server and runs the
resulting binary.

Usage:
    python3 tests/harness/run_molt_conformance.py [--limit N] [--category PREFIX] [--verbose]
"""

from __future__ import annotations

import argparse
import os
import shlex
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path

# Ensure the harness directory is on sys.path so the import works
# regardless of the caller's working directory.
_HARNESS_DIR = Path(__file__).resolve().parent
if str(_HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(_HARNESS_DIR))
REPO_ROOT = _HARNESS_DIR.parent.parent
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))
SRC_ROOT = REPO_ROOT / "src"
if str(SRC_ROOT) not in sys.path:
    sys.path.insert(0, str(SRC_ROOT))

from molt.harness_conformance import (  # noqa: E402
    build_molt_conformance_env,
    conformance_exit_code,
    load_molt_conformance_suite,
    write_molt_conformance_summary,
)
from molt.temporary_artifacts import execution_scratch  # noqa: E402
from molt.cli.build_request import (  # noqa: E402
    BuildRequest,
    build_request_to_payload,
)
from run_monty_conformance import parse_expectation  # noqa: E402
from tools.batch_compile_client import BatchCompileServerClient  # noqa: E402
from tools import harness_memory_guard  # noqa: E402
from tests import process_guard_common  # noqa: E402

CORPUS_DIR = _HARNESS_DIR / "corpus" / "monty_compat"
SMOKE_MANIFEST = CORPUS_DIR / "SMOKE.txt"

COMPILE_TIMEOUT = 30  # seconds per file (after warmup)
WARMUP_TIMEOUT = 300  # seconds per build until one succeeds (runtime may recompile)
RUN_TIMEOUT = 5  # seconds per binary
PING_TIMEOUT = 10.0


# ---------------------------------------------------------------------------
# Result tracking
# ---------------------------------------------------------------------------


@dataclass
class Stats:
    passed: int = 0
    failed: int = 0
    compile_error: int = 0
    timeout: int = 0
    skipped: int = 0
    failures: list[tuple[str, str]] = field(default_factory=list)
    compile_errors: list[tuple[str, str]] = field(default_factory=list)
    timeouts: list[str] = field(default_factory=list)
    items: list[dict[str, object]] = field(default_factory=list)


@dataclass(frozen=True)
class CompileResult:
    ok: bool
    detail: str = ""
    timed_out: bool = False


class BatchBuildServerError(RuntimeError):
    """Raised when the shared batch build server cannot honor the protocol."""


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------


def _normalize_molt_cmd(cmd: str | list[str]) -> list[str]:
    if isinstance(cmd, list):
        return cmd
    return shlex.split(cmd)


def find_molt() -> list[str] | None:
    """Return the command used to invoke the Molt CLI, or None."""
    if os.environ.get("MOLT_CONFORMANCE_MOLT_CMD"):
        return _normalize_molt_cmd(os.environ["MOLT_CONFORMANCE_MOLT_CMD"])
    if (SRC_ROOT / "molt" / "cli" / "__init__.py").exists():
        return [sys.executable, "-m", "molt.cli"]
    for candidate in ("molt", "/opt/homebrew/bin/molt", "/usr/local/bin/molt"):
        found = shutil.which(candidate)
        if found:
            return [found]
    return None


def _molt_build_env(repo_root: Path = REPO_ROOT) -> dict[str, str]:
    """Return canonical build env defaults for conformance runs."""
    env = os.environ.copy()
    session_id = env.get("MOLT_SESSION_ID") or "monty-conformance"
    env.update(build_molt_conformance_env(repo_root, session_id, env, create_dirs=True))
    return env


def _batch_server_cmd(molt_cmd: list[str]) -> list[str]:
    return [*molt_cmd, "internal-batch-build-server"]


def _batch_env_overrides(env: dict[str, str]) -> dict[str, str]:
    """Return per-request env overrides that must stay canonical."""
    keys = (
        "MOLT_EXT_ROOT",
        "CARGO_TARGET_DIR",
        "MOLT_DIFF_CARGO_TARGET_DIR",
        "MOLT_CACHE",
        "MOLT_DIFF_ROOT",
        "MOLT_DIFF_TMPDIR",
        "UV_CACHE_DIR",
        "TMPDIR",
        "PYTHONPATH",
        "MOLT_SESSION_ID",
    )
    return {key: env[key] for key in keys if key in env}


def _molt_batch_build_params(
    src: Path, out: Path, env: dict[str, str]
) -> dict[str, object]:
    """Build-server params matching the previous native `molt build` contract."""
    request = BuildRequest(
        file_path=str(src),
        output=str(out),
    )
    return build_request_to_payload(request)


def _response_text(response: dict[str, object], key: str) -> str:
    value = response.get(key)
    return value if isinstance(value, str) else ""


def _compile_failure_detail(response: dict[str, object], *, limit: int = 300) -> str:
    returncode = response.get("returncode")
    rc = returncode if isinstance(returncode, int) else 1
    parts = [
        text.strip()
        for text in (
            _response_text(response, "stderr"),
            _response_text(response, "stdout"),
            _response_text(response, "error"),
        )
        if text.strip()
    ]
    detail = "\n".join(parts)
    if len(detail) > limit:
        detail = detail[-limit:]
    return f"compile failed (rc={rc})" + (f": {detail}" if detail else "")


class ConformanceBatchCompiler:
    """Own the native batch client; validate the first build before startup."""

    def __init__(
        self,
        molt_cmd: list[str],
        env: dict[str, str],
        *,
        repo_root: Path = REPO_ROOT,
    ) -> None:
        self._molt_cmd = list(molt_cmd)
        self._env = dict(env)
        self._repo_root = repo_root
        self._client: BatchCompileServerClient | None = None

    @property
    def command(self) -> list[str]:
        return _batch_server_cmd(self._molt_cmd)

    def __enter__(self) -> "ConformanceBatchCompiler":
        return self

    def __exit__(self, exc_type: object, exc: object, tb: object) -> None:
        self.close(force=exc_type is not None)

    def start(self) -> None:
        if self._client is not None:
            return
        guard_context = harness_memory_guard.HarnessExecutionContext.from_env(
            "MOLT_CONFORMANCE",
            self._env,
            repo_root=self._repo_root,
        )
        try:
            self._client = BatchCompileServerClient(
                self.command,
                cwd=self._repo_root,
                env=self._env,
                guard_context=guard_context,
                reader_name="molt-conformance-batch-server-reader",
            )
        except OSError as exc:
            raise BatchBuildServerError(
                f"failed to start batch compile server: {exc}"
            ) from exc

    def close(self, *, force: bool = False) -> None:
        client = self._client
        self._client = None
        if client is not None:
            client.close(force=force, timeout=5.0)

    def restart(self) -> None:
        self.close(force=True)
        self.start()

    def _request(
        self,
        op: str,
        *,
        params: dict[str, object] | None = None,
        env_overrides: dict[str, str] | None = None,
        timeout: float,
    ) -> dict[str, object]:
        self.start()
        if self._client is None:
            raise BatchBuildServerError("batch compile server did not start")
        try:
            return self._client.request(
                op, params=params, env_overrides=env_overrides, timeout=timeout
            )
        except TimeoutError:
            self.close(force=True)
            raise
        except RuntimeError as exc:
            self.close(force=True)
            raise BatchBuildServerError(f"batch compile server failed: {exc}") from exc

    def _ping(self, *, timeout: float) -> None:
        response = self._request("ping", timeout=timeout)
        if response.get("ok") is not True or response.get("pong") is not True:
            raise BatchBuildServerError(
                f"batch compile server ping failed: {response!r}"
            )

    def ping(self, *, timeout: float = PING_TIMEOUT) -> None:
        try:
            self._ping(timeout=timeout)
        except TimeoutError as exc:
            raise BatchBuildServerError("batch compile server ping timed out") from exc

    def build(self, src: Path, out: Path, *, timeout: float) -> dict[str, object]:
        deadline = time.monotonic() + timeout
        try:
            params = _molt_batch_build_params(src, out, self._env)
        except ValueError as exc:
            return {"ok": False, "returncode": 2, "stderr": str(exc)}

        def remaining_timeout() -> float:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                self.close(force=True)
                raise TimeoutError("batch build budget exhausted before dispatch")
            return remaining

        if self._client is None:
            remaining_timeout()
            self.start()
            self._ping(timeout=min(PING_TIMEOUT, remaining_timeout()))
        return self._request(
            "build",
            params=params,
            env_overrides=_batch_env_overrides(self._env),
            timeout=remaining_timeout(),
        )


def _exit_code_for_stats(stats: Stats) -> int:
    return conformance_exit_code(
        {
            "failed": stats.failed,
            "compile_error": stats.compile_error,
            "timeout": stats.timeout,
        }
    )


def _selected_test_files(
    *,
    suite: str,
    category: str,
    limit: int,
    corpus_dir: Path = CORPUS_DIR,
    smoke_manifest: Path = SMOKE_MANIFEST,
) -> list[Path]:
    test_files = load_molt_conformance_suite(corpus_dir, suite, smoke_manifest)
    if category:
        test_files = [f for f in test_files if f.name.startswith(category)]
    if limit > 0:
        test_files = test_files[:limit]
    return test_files


def _exact_test_files(
    selection_path: Path,
    *,
    corpus_dir: Path = CORPUS_DIR,
    smoke_manifest: Path = SMOKE_MANIFEST,
) -> list[Path]:
    """Load an exact, duplicate-free subset of the canonical full corpus."""
    canonical = {
        path.resolve(): path
        for path in load_molt_conformance_suite(corpus_dir, "full", smoke_manifest)
    }
    selected: list[Path] = []
    seen: set[Path] = set()
    for line_number, raw in enumerate(
        selection_path.read_text(encoding="utf-8").splitlines(), 1
    ):
        relative = raw.strip()
        if not relative or relative.startswith("#"):
            continue
        candidate = Path(relative)
        if (
            candidate.is_absolute()
            or ".." in candidate.parts
            or candidate.as_posix() != relative.replace("\\", "/")
        ):
            raise ValueError(
                f"{selection_path}:{line_number}: non-canonical corpus path {relative!r}"
            )
        resolved = (REPO_ROOT / candidate).resolve()
        admitted = canonical.get(resolved)
        if admitted is None:
            raise ValueError(
                f"{selection_path}:{line_number}: path is outside the canonical "
                f"conformance corpus: {relative!r}"
            )
        if resolved in seen:
            raise ValueError(
                f"{selection_path}:{line_number}: duplicate corpus path {relative!r}"
            )
        seen.add(resolved)
        selected.append(admitted)
    if not selected:
        raise ValueError(f"{selection_path}: exact conformance selection is empty")
    return selected


def _item_path(filepath: Path) -> str:
    try:
        return filepath.resolve().relative_to(REPO_ROOT.resolve()).as_posix()
    except ValueError:
        # Unit/integration harnesses may substitute an isolated corpus. Real
        # committed Nightly inputs always take the repository-relative branch.
        return filepath.name


def _stats_to_summary(
    stats: Stats,
    *,
    suite: str,
    manifest_path: Path | None,
    corpus_root: Path,
    duration_s: float,
    memory_guard: dict[str, object] | None = None,
) -> dict[str, object]:
    summary: dict[str, object] = {
        "suite": suite,
        "manifest_path": manifest_path.as_posix()
        if manifest_path is not None
        else None,
        "corpus_root": corpus_root.as_posix(),
        "duration_s": duration_s,
        "total": (
            stats.passed
            + stats.failed
            + stats.compile_error
            + stats.timeout
            + stats.skipped
        ),
        "passed": stats.passed,
        "failed": stats.failed,
        "compile_error": stats.compile_error,
        "timeout": stats.timeout,
        "skipped": stats.skipped,
        "failures": [
            {"path": path, "detail": detail} for path, detail in stats.failures
        ],
        "compile_errors": [
            {"path": path, "detail": detail} for path, detail in stats.compile_errors
        ],
        "timeouts": list(stats.timeouts),
        "item_results": list(stats.items),
    }
    if memory_guard is not None:
        summary["memory_guard"] = memory_guard
    return summary


def _pick_preflight_files(test_files: list[Path], n: int = 5) -> list[Path]:
    """Choose files with 'success' expectations for the preflight check.

    We specifically avoid files that are *expected* to fail at compile
    time (e.g. args__* which test CPython error paths), because Molt
    legitimately rejects those at compile time.
    """
    success_files: list[Path] = []
    for f in test_files:
        kind, _ = parse_expectation(f)
        if kind in ("success", "refcount"):
            success_files.append(f)
            if len(success_files) >= n:
                break
    return success_files


def preflight(
    compiler: ConformanceBatchCompiler, test_files: list[Path], tmpdir: Path
) -> bool:
    """Compile a handful of trivial files to verify Molt works.

    The first build that reaches the backend may compile the Rust runtime.
    A file the frontend rejects returns before that, so every build keeps the
    warmup budget until one build has succeeded and the runtime is warm.
    """
    candidates = _pick_preflight_files(test_files)
    if not candidates:
        print(
            "ERROR: no success-expectation files found for preflight", file=sys.stderr
        )
        return False

    ok = 0
    for i, f in enumerate(candidates):
        timeout = WARMUP_TIMEOUT if ok == 0 else COMPILE_TIMEOUT
        out = tmpdir / f"preflight_{f.stem}"
        try:
            t0 = time.monotonic()
            result = compile_file(compiler, f, out, timeout=timeout)
            elapsed = time.monotonic() - t0
            if result.ok and out.exists():
                ok += 1
                print(
                    f"  preflight [{i + 1}/{len(candidates)}] "
                    f"{f.name}: OK ({elapsed:.1f}s)"
                )
            elif result.timed_out:
                print(
                    f"  preflight [{i + 1}/{len(candidates)}] "
                    f"{f.name}: TIMEOUT ({timeout}s)"
                )
            else:
                detail = result.detail.strip()[-200:]
                print(
                    f"  preflight [{i + 1}/{len(candidates)}] "
                    f"{f.name}: FAIL ({elapsed:.1f}s) {detail}"
                )
        except BatchBuildServerError as exc:
            print(
                f"ERROR: batch build preflight failed for {f.name}: {exc}",
                file=sys.stderr,
            )
            return False
        finally:
            out.unlink(missing_ok=True)

    print(f"Preflight: {ok}/{len(candidates)} compiled successfully")
    return ok > 0


def compile_file(
    compiler: ConformanceBatchCompiler,
    src: Path,
    out: Path,
    *,
    timeout: float = COMPILE_TIMEOUT,
) -> CompileResult:
    """Compile *src* to a native binary at *out* through the batch server."""
    try:
        response = compiler.build(src, out, timeout=timeout)
    except TimeoutError:
        compiler.restart()
        return CompileResult(False, "compile timeout", timed_out=True)
    if response.get("ok") is not True:
        return CompileResult(False, _compile_failure_detail(response))
    if not out.exists():
        return CompileResult(False, "binary not produced")
    return CompileResult(True)


def run_binary(binary: Path) -> tuple[int | None, str, str]:
    """Run *binary* and return (returncode, stdout, stderr).

    returncode is None on timeout.
    """
    try:
        r = process_guard_common.run_guarded_test_process(
            [str(binary)],
            prefix="MOLT_CONFORMANCE",
            capture_output=True,
            text=True,
            timeout=RUN_TIMEOUT,
        )
        return r.returncode, r.stdout, r.stderr
    except subprocess.TimeoutExpired as exc:
        # A timeout can also carry a guard closure failure. Do not unlink a
        # binary or close its helper scope while a descendant can still use it.
        outcome = getattr(exc, "guarded_result", None)
        if outcome is None or not outcome.descendants_closed:
            raise
        return None, "", "run timeout"


def check_result(
    filepath: Path,
    rc: int | None,
    stdout: str,
    stderr: str,
) -> tuple[bool | None, str]:
    """Compare actual output against the expectation for *filepath*."""
    kind, expected = parse_expectation(filepath)

    if kind == "skip":
        return None, expected

    if rc is None:
        return False, "run timeout (5s)"

    if kind == "raise":
        if rc == 0:
            return False, f"expected {expected}, but exited 0"
        if expected in stderr:
            return True, f"correctly raised {expected}"
        return False, f"expected {expected}, got stderr: {stderr.strip()[-200:]}"

    if kind in ("success", "refcount"):
        if rc == 0:
            return True, "exited 0"
        return False, f"expected exit 0, got rc={rc}: {stderr.strip()[:200]}"

    return False, f"unknown expectation kind: {kind}"


# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--files-from",
        type=Path,
        default=None,
        help="Run exactly the canonical repo-relative paths listed in this file.",
    )
    parser.add_argument(
        "--suite",
        choices=("smoke", "full"),
        default="full",
        help="Which committed conformance suite to run.",
    )
    parser.add_argument(
        "--limit", type=int, default=0, help="Only test the first N files (0 = all)"
    )
    parser.add_argument(
        "--category",
        type=str,
        default="",
        help="Only test files whose name starts with PREFIX",
    )
    parser.add_argument(
        "--json-out",
        type=Path,
        default=None,
        help="Write the canonical JSON summary artifact to this path.",
    )
    parser.add_argument("--verbose", "-v", action="store_true")
    args = parser.parse_args(argv)

    molt = find_molt()
    if molt is None:
        print(
            "ERROR: molt CLI not found. Install Molt or set MOLT_CONFORMANCE_MOLT_CMD.",
            file=sys.stderr,
        )
        return 1
    molt_cmd = _normalize_molt_cmd(molt)
    print(f"Using Molt at: {shlex.join(molt_cmd)}")

    if not CORPUS_DIR.exists():
        print(f"ERROR: corpus not found: {CORPUS_DIR}", file=sys.stderr)
        return 1

    # Collect test files
    if args.files_from is not None and (args.category or args.limit):
        parser.error("--files-from is mutually exclusive with --category and --limit")
    try:
        test_files = (
            _exact_test_files(args.files_from)
            if args.files_from is not None
            else _selected_test_files(
                suite=args.suite,
                category=args.category,
                limit=args.limit,
                corpus_dir=CORPUS_DIR,
                smoke_manifest=SMOKE_MANIFEST,
            )
        )
    except (OSError, ValueError) as exc:
        parser.error(str(exc))

    if not test_files:
        print("No test files match the selection criteria.", file=sys.stderr)
        return 1

    print(f"Selected {len(test_files)} test files\n")

    env = _molt_build_env()
    limits = harness_memory_guard.limits_from_env("MOLT_CONFORMANCE", env)
    tmp_root = execution_scratch(env)
    tmp_root.mkdir(parents=True, exist_ok=True)
    with process_guard_common.guarded_temporary_directory(
        prefix="molt_conform_"
    ) as tmp:
        try:
            with harness_memory_guard.repo_process_sentinel(
                repo_root=REPO_ROOT,
                artifact_root=tmp_root,
                label="conformance",
                limits=limits,
            ):
                with ConformanceBatchCompiler(
                    molt_cmd, env, repo_root=REPO_ROOT
                ) as compiler:
                    print(
                        f"Using Molt batch build server: {shlex.join(compiler.command)}"
                    )
                    # Preflight -- also warms up the runtime build cache
                    print(
                        "Running preflight (first build may take minutes if runtime "
                        "needs recompilation)..."
                    )
                    if not preflight(compiler, test_files, tmp):
                        print(
                            "ERROR: preflight failed -- Molt cannot compile any files.",
                            file=sys.stderr,
                        )
                        return 1
                    print()

                    stats = Stats()
                    t0 = time.monotonic()

                    for i, filepath in enumerate(test_files, 1):
                        item_started = time.monotonic()
                        relative_path = _item_path(filepath)
                        kind, _ = parse_expectation(filepath)
                        if kind == "skip":
                            stats.skipped += 1
                            stats.items.append(
                                {
                                    "path": relative_path,
                                    "status": "skipped",
                                    "duration_s": time.monotonic() - item_started,
                                }
                            )
                            if args.verbose:
                                print(f"  [{i:3d}] SKIP   {filepath.name}")
                            continue

                        binary = tmp / filepath.stem
                        compile_result = compile_file(compiler, filepath, binary)

                        if not compile_result.ok:
                            detail = compile_result.detail
                            if compile_result.timed_out:
                                stats.timeout += 1
                                stats.timeouts.append(filepath.name)
                                if args.verbose:
                                    print(
                                        f"  [{i:3d}] TMOUT  {filepath.name}: {detail}"
                                    )
                            else:
                                stats.compile_error += 1
                                stats.compile_errors.append((filepath.name, detail))
                                if args.verbose:
                                    print(
                                        f"  [{i:3d}] CERR   {filepath.name}: {detail}"
                                    )
                            stats.items.append(
                                {
                                    "path": relative_path,
                                    "status": "timeout"
                                    if compile_result.timed_out
                                    else "compile_error",
                                    "duration_s": time.monotonic() - item_started,
                                }
                            )
                            continue

                        rc, stdout, stderr = run_binary(binary)
                        passed, detail = check_result(filepath, rc, stdout, stderr)

                        if passed is None:
                            stats.skipped += 1
                            if args.verbose:
                                print(f"  [{i:3d}] SKIP   {filepath.name}: {detail}")
                        elif passed:
                            stats.passed += 1
                            if args.verbose:
                                print(f"  [{i:3d}] PASS   {filepath.name}: {detail}")
                        else:
                            if rc is None:
                                stats.timeout += 1
                                stats.timeouts.append(filepath.name)
                                if args.verbose:
                                    print(
                                        f"  [{i:3d}] TMOUT  {filepath.name}: {detail}"
                                    )
                            else:
                                stats.failed += 1
                                stats.failures.append((filepath.name, detail))
                                if args.verbose:
                                    print(
                                        f"  [{i:3d}] FAIL   {filepath.name}: {detail}"
                                    )

                        stats.items.append(
                            {
                                "path": relative_path,
                                "status": "skipped"
                                if passed is None
                                else "passed"
                                if passed
                                else "timeout"
                                if rc is None
                                else "failed",
                                "duration_s": time.monotonic() - item_started,
                            }
                        )

                        # Clean up binary between runs to save disk space
                        binary.unlink(missing_ok=True)
        except BatchBuildServerError as exc:
            print(f"ERROR: {exc}", file=sys.stderr)
            return 1

    elapsed = time.monotonic() - t0
    total_run = stats.passed + stats.failed
    pct = (stats.passed / total_run * 100) if total_run > 0 else 0

    print(f"\n{'=' * 60}")
    print(f"Molt conformance results  ({elapsed:.1f}s)")
    print(f"{'=' * 60}")
    print(f"  Passed:        {stats.passed:4d}")
    print(f"  Failed:        {stats.failed:4d}")
    print(f"  Compile error: {stats.compile_error:4d}")
    print(f"  Timeout:       {stats.timeout:4d}")
    print(f"  Skipped:       {stats.skipped:4d}")
    if total_run > 0:
        print(
            f"  Pass rate:     {pct:.0f}% "
            f"({stats.passed}/{total_run} of those that compiled & ran)"
        )

    if stats.failures:
        print(f"\nFailed ({len(stats.failures)}):")
        for name, detail in stats.failures:
            print(f"  {name}: {detail}")

    if stats.compile_errors and args.verbose:
        print(f"\nCompile errors ({len(stats.compile_errors)}):")
        for name, detail in stats.compile_errors:
            print(f"  {name}: {detail}")

    if stats.timeouts:
        print(f"\nTimeouts ({len(stats.timeouts)}):")
        for name in stats.timeouts:
            print(f"  {name}")

    summary = _stats_to_summary(
        stats,
        suite=args.suite,
        manifest_path=args.files_from
        if args.files_from is not None
        else SMOKE_MANIFEST
        if args.suite == "smoke"
        else None,
        corpus_root=CORPUS_DIR,
        duration_s=elapsed,
        memory_guard=harness_memory_guard.limits_summary(limits),
    )
    if args.json_out is not None:
        write_molt_conformance_summary(args.json_out, summary)

    return _exit_code_for_stats(stats)


if __name__ == "__main__":
    sys.exit(main())
