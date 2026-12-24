"""Drive the native launcher's build-record check from tests (HF-250).

The launcher's check (`molt_launcher::record::check`) is the one reader of a
build record. Tests write records through the real Python writer and judge
them through `molt-launcher-record-check`, built in the active checkout's
Cargo target and reused while its product exists.
"""

from __future__ import annotations

import functools
import json
import os
import shutil
import site
import sys
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

import pytest

from tests.process_guard_common import run_guarded_test_process

if TYPE_CHECKING:
    from molt.cli.build_request import BuildRequest

ROOT = Path(__file__).resolve().parents[1]
_BINARY = "molt-launcher-record-check"
_LAUNCHER_BINARIES: dict[tuple[Path, str], Path] = {}
# The launcher's miss kinds, spelled as the deleted Python reader reported
# them, so fixtures keep their established miss assertions.
_MESSAGES = {
    "NoRecord": "no record for this request",
    "KeyMismatch": "no record for this request",
    "SchemaMismatch": "no record for this schema",
    "Unreadable": "unreadable record",
    "MaintenanceDue": "maintenance due",
}
_PATH_PREFIXES = {
    "FileChanged": "file",
    "DirectoryChanged": "directory",
    "LookupChanged": "lookup",
    "ListingChanged": "listing",
    "PublicationResidue": "publication residue",
}
_PATH_SUFFIXES = {"OutputChanged": "output", "ProductChanged": "product"}


@dataclass(frozen=True)
class LauncherHit:
    """A current record: the product a user runs."""

    consumer: Path
    use_stamp: Path | None


def reported_launch_products(
    consumer: Path, products: dict[str, Path] | None = None
) -> dict[str, object]:
    """Model a structured build result using the real product reporter."""
    from molt.input_report import report_build_products, stat_token

    selected = products if products is not None else {"native": consumer}
    tokens = {}
    for path in selected.values():
        token = stat_token(path)
        assert token is not None, path
        tokens[path] = token
    return report_build_products(
        os.fspath(consumer),
        {role: os.fspath(path) for role, path in selected.items()},
        publication_tokens=tokens,
    )


def _launcher_binary(name: str) -> Path:
    """Build one launcher target once per test run, in the checkout's target.

    Every Cargo build re-links ``<target>/debug/<name>``, so a worker running
    it while another worker builds can find it missing. The first worker of a
    run builds under a lock and records the run; the others reuse its path.
    """
    if os.name == "nt":
        pytest.skip("the launcher record reader currently requires POSIX (HF-1040)")
    from molt import file_locks
    from molt.dx import project_cargo_target_dir

    target = project_cargo_target_dir(ROOT, os.environ)
    key = (target, name)
    previous = _LAUNCHER_BINARIES.get(key)
    if previous is not None and previous.is_file():
        return previous
    run = os.environ.get("PYTEST_XDIST_TESTRUNUID", str(os.getpid()))
    target.mkdir(parents=True, exist_ok=True)
    stamp = target / f".{name}.test-build"
    wait_s = file_locks.lock_wait_s(os.environ)
    lock = file_locks._acquire_file_lock(
        target / f".{name}.test-build.lock",
        timeout_s=wait_s,
        timeout_message=file_locks.lock_wait_timeout_message(
            wait_s or 0.0, f"the {name} test build"
        ),
    )
    try:
        recorded = (
            stamp.read_text(encoding="utf-8").split("\n") if stamp.exists() else []
        )
        if len(recorded) == 2 and recorded[0] == run and Path(recorded[1]).is_file():
            binary = Path(recorded[1])
        else:
            binary = _cargo_build_launcher(target, name)
            stamp.write_text(f"{run}\n{binary}", encoding="utf-8")
    finally:
        file_locks._release_file_lock(lock)
    _LAUNCHER_BINARIES[key] = binary
    return binary


def _cargo_build_launcher(target: Path, name: str) -> Path:
    environment = {**os.environ, "CARGO_TARGET_DIR": os.fspath(target)}
    completed = run_guarded_test_process(
        [
            "cargo",
            "build",
            "--locked",
            "-p",
            "molt-launcher",
            "--bin",
            name,
            "--message-format=json-render-diagnostics",
        ],
        cwd=ROOT,
        env=environment,
        check=True,
    )
    for line in completed.stdout.splitlines():
        message = json.loads(line)
        if (
            message.get("reason") == "compiler-artifact"
            and message.get("target", {}).get("name") == name
            and message.get("executable")
        ):
            return Path(message["executable"])
    raise AssertionError(f"cargo built no {name}")


def record_check_binary() -> Path:
    return _launcher_binary(_BINARY)


def stage_cli_launcher(root: Path) -> tuple[Path, str]:
    """Use the test interpreter and dependencies in an isolated site layout.

    The dependencies remain on the import path. The test environment's own
    startup extensions do not run in this user-command witness.
    """
    launcher = _launcher_binary("molt")
    scripts = root / "bin"
    scripts.mkdir(parents=True)
    (root / "pyvenv.cfg").write_text(
        f"home = {Path(sys._base_executable).parent}\ninclude-system-site-packages = false\n",
        encoding="utf-8",
    )
    (scripts / "python3").symlink_to(sys.executable)
    staged = scripts / launcher.name
    shutil.copy2(launcher, staged)
    pythonpath = os.pathsep.join((os.fspath(ROOT / "src"), *site.getsitepackages()))
    return staged, pythonpath


def launcher_verdict(
    record: Path, key: bytes | str, *, cwd: Path | None = None
) -> dict[str, object]:
    """The check binary's raw verdict (one JSON object)."""
    key_hex = key.hex() if isinstance(key, bytes) else key
    completed = run_guarded_test_process(
        [
            os.fspath(record_check_binary()),
            os.fspath(record),
            key_hex,
            os.fspath(cwd or Path.cwd()),
        ],
        check=True,
    )
    verdict = json.loads(completed.stdout)
    for field in ("consumer", "use_stamp", "path"):
        if verdict.get(field) is not None:
            verdict[field] = os.fsdecode(bytes(verdict[field]))
    if not verdict["hit"]:
        _log_miss(record, verdict)
    return verdict


def _log_miss(record: Path, verdict: dict[str, object]) -> None:
    """Name every miss in the failing test's report (pytest shows captured
    log records, which `capsys` does not consume), so a count or currency
    assert that fails says why the launcher missed (HF-1118)."""
    import logging
    import time

    # repr: a POSIX path may hold non-UTF-8 bytes, which xdist cannot ship.
    detail = (
        f"launcher miss: {verdict['miss']} {verdict['path']!r} ({os.fspath(record)!r})"
    )
    if verdict["miss"] == "MaintenanceDue":
        import msgspec

        from molt import build_record_schema_generated as schema

        decoded = msgspec.msgpack.decode(record.read_bytes(), type=schema.BuildRecord)
        detail += (
            f": now_ns={time.time_ns()} maintained_at_ns={decoded.maintained_at_ns}"
        )
    logging.getLogger("molt.tests.launcher").warning(detail)


def launcher_check(
    record: Path, key: bytes | str, *, cwd: Path | None = None
) -> LauncherHit | str:
    """The launcher's verdict: a hit, or the miss as `<kind> <path>`."""
    verdict = launcher_verdict(record, key, cwd=cwd)
    if verdict["hit"]:
        stamp = verdict["use_stamp"]
        return LauncherHit(
            Path(verdict["consumer"]),
            None if stamp is None else Path(stamp),
        )
    kind, path = verdict["miss"], verdict["path"]
    if kind in _MESSAGES:
        return _MESSAGES[kind]
    if kind in _PATH_PREFIXES:
        return f"{_PATH_PREFIXES[kind]} {path}"
    return f"{_PATH_SUFFIXES[kind]} {path} changed"


def emulate_launcher(
    build: Callable[[BuildRequest], int],
) -> Callable[[BuildRequest], int]:
    """Stand in for the native launcher in front of a Python build function.

    The launcher keys argv and the environment; a test keys the resolved
    request, the environment and the working directory, which distinguish the
    same requests. A hit prints the success line when the request in front of
    it shows one, and skips the build; a miss hands the build the launcher's
    handoff, as the real launcher's exec does.
    """
    import hashlib
    import re
    import sys

    from molt import build_record
    from molt import build_record_schema_generated as schema
    from molt.cli import progress
    from molt.cli.build_command import recording_launcher_build
    from molt.cli.build_request import build_request_values
    from molt.default_paths import _default_molt_cache

    @functools.wraps(build)
    def launched(request: BuildRequest) -> int:
        material = repr(
            (
                sorted(build_request_values(request).items(), key=repr),
                sorted(os.environ.items()),
                os.getcwd(),
            )
        )
        key = hashlib.sha256(material.encode("utf-8", "surrogateescape")).digest()
        record = build_record.record_path(_default_molt_cache(), key.hex())
        verdict = launcher_verdict(record, key)
        if verdict["hit"]:
            if progress.success_is_visible():
                print(
                    f"Successfully built {verdict['consumer']} (inputs unchanged)",
                    file=sys.stderr,
                )
            return 0
        kind = re.sub(r"(?<!^)(?=[A-Z])", "_", str(verdict["miss"])).upper()
        path = verdict["path"]
        handoff = schema.Handoff(
            schema_digest=schema.SCHEMA_DIGEST,
            key=key,
            record_path=os.fsencode(record),
            miss=schema.MissKind[kind],
            miss_detail=b"" if path is None else os.fsencode(str(path)),
        )
        with recording_launcher_build(build, handoff) as recorded_build:
            return recorded_build(request)

    return launched
