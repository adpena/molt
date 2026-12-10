"""One Rust compiler cache for every Molt Cargo launch (kache, design I1-I7).

The oracle is the environment a Cargo child actually receives from the shared
Cargo boundary (``normalize_cargo_environment`` and the subprocess launchers
built on it), never a mirror of the selection code.
"""

from __future__ import annotations

from collections.abc import Iterator
import os
from pathlib import Path
import re
import shutil
import tempfile
from threading import Event

import pytest

from molt import default_paths
from molt.disk_capacity import (
    DISK_GUARD_HIGH_WATER_ENV,
    DISK_GUARD_TARGET_ENV,
    VolumeUnresponsiveError,
    reclaim_target_bytes,
)
from molt.cargo_execution_policy import (
    KACHE_ENV_NAMES,
    RUST_COMPILER_CACHE_ENV,
    RustCompilerCacheRefusal,
    cargo_subprocess_environment,
    normalize_cargo_environment,
)
from tests.kache_test_support import (
    isolate_compiler_cache_environment,
    provision_fixture_kache,
)

ROOT = Path(__file__).resolve().parents[1]


@pytest.fixture
def artifact(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Iterator[Path]:
    """A short artifact root: kache's daemon socket lives in its store."""
    isolate_compiler_cache_environment(monkeypatch, tmp_path)
    monkeypatch.setenv(RUST_COMPILER_CACHE_ENV, "kache")
    root = Path(
        tempfile.mkdtemp(prefix="mk-", dir="/tmp" if os.name != "nt" else None)
    ).resolve()
    monkeypatch.setenv("MOLT_EXT_ROOT", str(root))
    try:
        yield root
    finally:
        shutil.rmtree(root, ignore_errors=True)


def test_farm_caches_share_the_small_device_budget(
    artifact: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.dx import RunContext
    from molt.process_environment import ProcessEnvironment
    from tools import trunk_loop

    tools, _ = provision_fixture_kache(monkeypatch, tmp_path)
    gib = 1024**3
    disk = shutil.disk_usage(tmp_path)._replace(total=196 * gib)
    monkeypatch.setattr(default_paths, "disk_usage", lambda _path: disk)

    def dx_env(
        _run: RunContext, baseline: ProcessEnvironment
    ) -> ProcessEnvironment:
        return baseline.updated(
            {
                "MOLT_EXT_ROOT": str(artifact),
                "MOLT_CACHE": str(artifact / ".molt_cache"),
                "MOLT_TARGET_ROOT": str(tools),
                "MOLT_RUST_COMPILER_CACHE": "kache",
            }
        )

    monkeypatch.setattr(RunContext, "dx_env", dx_env)
    monkeypatch.setattr(trunk_loop, "record_host", lambda _record: None)
    monkeypatch.setattr(trunk_loop, "host_uv", lambda _host: "/usr/bin/uv")
    env = trunk_loop.worker_environment(
        {"checkout": str(tmp_path), "host": {"custody_root": str(artifact)}}, 0
    )
    cargo, _ = normalize_cargo_environment(env, cwd=tmp_path)
    assert float(env["MOLT_CACHE_MAX_GB"]) == 10.5
    assert int(cargo["KACHE_MAX_SIZE"]) == 14 * gib


def _environment(**extra: str) -> dict[str, str]:
    return {**os.environ, **extra}


def test_cache_budget_refuses_an_unresponsive_device(
    artifact: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import disk_capacity

    release = Event()
    finished = Event()
    usage = shutil.disk_usage(artifact)

    def stalled(_path: Path) -> tuple[int, int, int]:
        release.wait()
        finished.set()
        return usage

    monkeypatch.setattr(default_paths, "disk_usage", stalled)
    monkeypatch.setattr(disk_capacity, "VOLUME_RESPONSE_DEADLINE_SECONDS", 0.1)
    try:
        with pytest.raises(VolumeUnresponsiveError, match="device capacity unavailable"):
            default_paths.device_build_cache_budget(artifact)
    finally:
        release.set()
        assert finished.wait(timeout=2)


def test_selection_names_the_attested_pin_and_the_store_beside_targets(
    artifact: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    tools, executable = provision_fixture_kache(monkeypatch, tmp_path)
    env, policies = normalize_cargo_environment(
        _environment(MOLT_TARGET_ROOT=str(tools)), cwd=tmp_path
    )
    assert env["RUSTC_WRAPPER"] == str(executable)
    assert Path(env["KACHE_CACHE_DIR"]) == artifact / ".kache"
    assert env["KACHE_CONFIG"] == os.devnull
    assert env["KACHE_HOST_CONFIG"] == ""
    assert env["KACHE_LOCAL_ONLY"] == "1"
    assert int(env["KACHE_AUTO_RECOVER_MIN_FREE_BYTES"]) == reclaim_target_bytes(env)
    assert int(env["KACHE_MAX_SIZE"]) > 0
    for name in (
        "KACHE_AUTO_CLEAN_ORPHANED_TARGETS",
        "KACHE_AUTO_CLEAN_UNUSED_UNITS_DAYS",
        "KACHE_AUTO_RECOVER_TARGETS",
        "KACHE_AUTO_SHARE_TARGET_FILES",
        "KACHE_SEED_NEW_TARGETS",
    ):
        assert env[name] == "0", name
    assert policies == ("rust-compiler-cache-kache",)
    again, _ = normalize_cargo_environment(env, cwd=tmp_path)
    assert dict(again) == dict(env)


# kache recovers to the reclaim target (40 GiB by default), never below the
# build floor (high water 25 GiB or the hot reserve); a set target wins.
@pytest.mark.parametrize(
    "reserve_gib, target_gib, expected_gib",
    [(10, None, 40), (50, None, 50), (10, "60", 60), (50, "30", 50)],
)
def test_store_follows_the_hot_state_root(
    artifact: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    reserve_gib: int,
    target_gib: str | None,
    expected_gib: int,
) -> None:
    tools, _executable = provision_fixture_kache(monkeypatch, tmp_path)
    monkeypatch.setenv(DISK_GUARD_HIGH_WATER_ENV, "25")
    if target_gib is None:
        monkeypatch.delenv(DISK_GUARD_TARGET_ENV, raising=False)
    else:
        monkeypatch.setenv(DISK_GUARD_TARGET_ENV, target_gib)
    hot = artifact / "hot"
    (artifact / default_paths.HOT_STATE_RECORD).write_text(
        '{"schema": "%s", "root": "%s", "budget_bytes": 1073741824, "reserve_bytes": %d}'
        % (default_paths.HOT_STATE_SCHEMA, hot.as_posix(), reserve_gib * 1024**3),
        encoding="utf-8",
    )
    default_paths.forget_hot_state(artifact)
    try:
        env, _ = normalize_cargo_environment(
            _environment(MOLT_TARGET_ROOT=str(tools)), cwd=tmp_path
        )
    finally:
        default_paths.forget_hot_state(artifact)
    assert Path(env["KACHE_CACHE_DIR"]) == hot / ".kache"
    assert int(env["KACHE_AUTO_RECOVER_MIN_FREE_BYTES"]) == expected_gib * 1024**3


def test_every_cargo_launcher_inherits_the_selection(
    artifact: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    tools, executable = provision_fixture_kache(monkeypatch, tmp_path)
    base = _environment(MOLT_TARGET_ROOT=str(tools))
    for command in (
        ["cargo", "build"],
        ["cargo", "clippy"],
        ["rustup", "run", "stable", "cargo", "test"],
    ):
        env, _ = cargo_subprocess_environment(command, base, cwd=tmp_path)
        assert env is not None and env["RUSTC_WRAPPER"] == str(executable), command
    env, policies = cargo_subprocess_environment(["git", "status"], base, cwd=tmp_path)
    assert env is not None and "RUSTC_WRAPPER" not in env and policies == ()


def test_requested_epoch_reaches_the_compiler_unchanged(
    artifact: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    tools, _executable = provision_fixture_kache(monkeypatch, tmp_path)
    env, _ = normalize_cargo_environment(
        _environment(MOLT_TARGET_ROOT=str(tools), SOURCE_DATE_EPOCH="315532800"),
        cwd=tmp_path,
    )
    assert env["SOURCE_DATE_EPOCH"] == "315532800"
    assert "RUSTC_WRAPPER" in env


def test_off_selects_nothing_and_admits_an_operator_wrapper(
    artifact: Path, tmp_path: Path
) -> None:
    env, policies = normalize_cargo_environment(
        _environment(**{RUST_COMPILER_CACHE_ENV: "off", "RUSTC_WRAPPER": "/opt/w"}),
        cwd=tmp_path,
    )
    assert env["RUSTC_WRAPPER"] == "/opt/w"
    assert not any(name in env for name in KACHE_ENV_NAMES if name != "RUSTC_WRAPPER")
    assert policies == ()


def test_no_artifact_root_is_direct_rustc(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    isolate_compiler_cache_environment(monkeypatch, tmp_path)
    monkeypatch.setenv(RUST_COMPILER_CACHE_ENV, "kache")
    monkeypatch.delenv("MOLT_EXT_ROOT", raising=False)
    outside = tmp_path / "outside"
    outside.mkdir()
    env, policies = normalize_cargo_environment(_environment(), cwd=outside)
    assert not any(name in env for name in KACHE_ENV_NAMES)
    assert policies == ()


@pytest.mark.parametrize(
    ("extra", "message"),
    [
        ({}, "provision kache"),
        ({RUST_COMPILER_CACHE_ENV: "sccache"}, "not a compiler cache mode"),
    ],
)
def test_unusable_selection_refuses_before_cargo(
    artifact: Path, tmp_path: Path, extra: dict[str, str], message: str
) -> None:
    with pytest.raises(RustCompilerCacheRefusal, match=message):
        normalize_cargo_environment(_environment(**extra), cwd=tmp_path)


@pytest.mark.parametrize(
    "name", ["RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER"]
)
def test_foreign_wrapper_refuses_instead_of_bypassing_the_cache(
    artifact: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, name: str
) -> None:
    tools, _executable = provision_fixture_kache(monkeypatch, tmp_path)
    with pytest.raises(RustCompilerCacheRefusal, match=name):
        normalize_cargo_environment(
            _environment(MOLT_TARGET_ROOT=str(tools), **{name: "/usr/bin/sccache"}),
            cwd=tmp_path,
        )


def test_only_the_selection_writes_compiler_cache_names() -> None:
    """I1: no other production module assigns the wrapper or a KACHE_ name."""
    writes = re.compile(
        r"""(\[\s*["'](?:RUSTC_WRAPPER|KACHE_[A-Z_]+)["']\s*\]\s*=(?!=))"""
        r"""|setdefault\(\s*["'](?:RUSTC_WRAPPER|KACHE_[A-Z_]+)["']"""
    )
    owner = ROOT / "src" / "molt" / "cargo_execution_policy.py"
    offenders = [
        f"{path.relative_to(ROOT)}:{number}"
        for top in (ROOT / "src", ROOT / "tools")
        for path in top.rglob("*.py")
        if path != owner
        for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1)
        if writes.search(line)
    ]
    assert offenders == []


@pytest.mark.skipif(os.name == "nt", reason="kache uses a named pipe on Windows")
def test_store_whose_socket_cannot_fit_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    isolate_compiler_cache_environment(monkeypatch, tmp_path)
    monkeypatch.setenv(RUST_COMPILER_CACHE_ENV, "kache")
    tools, _executable = provision_fixture_kache(monkeypatch, tmp_path)
    root = tmp_path / ("deep-" * 20) / "artifact"
    root.mkdir(parents=True)
    with pytest.raises(RustCompilerCacheRefusal, match="Unix socket limit"):
        normalize_cargo_environment(
            _environment(MOLT_EXT_ROOT=str(root), MOLT_TARGET_ROOT=str(tools)),
            cwd=tmp_path,
        )
