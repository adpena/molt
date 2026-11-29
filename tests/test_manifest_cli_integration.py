"""Tests for CLI flag -> manifest -> env var integration."""

import os
import sys
from pathlib import Path

import pytest

from molt.cli import backend_cache as cli_backend_cache
from molt.cli import cargo_execution as cli_cargo_execution

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "src"))


def test_parse_audit_log_flag():
    from molt.cli.build_inputs import _parse_audit_log_flag

    env = _parse_audit_log_flag("jsonl:stderr")
    assert env["MOLT_AUDIT_ENABLED"] == "1"
    assert env["MOLT_AUDIT_SINK"] == "jsonl"
    assert env["MOLT_AUDIT_OUTPUT"] == "stderr"


def test_parse_audit_log_flag_default_output():
    from molt.cli.build_inputs import _parse_audit_log_flag

    env = _parse_audit_log_flag("stderr")
    assert env["MOLT_AUDIT_ENABLED"] == "1"
    assert env["MOLT_AUDIT_SINK"] == "stderr"
    assert env["MOLT_AUDIT_OUTPUT"] == "stderr"


def test_parse_audit_log_flag_rejects_invalid_sink():
    from molt.cli.build_inputs import _parse_audit_log_flag

    try:
        _parse_audit_log_flag("../../../etc/passwd:stderr")
        assert False, "Should have raised ValueError for invalid sink"
    except ValueError as e:
        assert "Invalid audit sink" in str(e)


def test_parse_audit_log_flag_accepts_all_valid_sinks():
    from molt.cli.build_inputs import _VALID_AUDIT_SINKS, _parse_audit_log_flag

    for sink in _VALID_AUDIT_SINKS:
        env = _parse_audit_log_flag(f"{sink}:stderr")
        assert env["MOLT_AUDIT_SINK"] == sink


def test_build_slot_dir_never_lands_in_the_checkout(
    monkeypatch, tmp_path: Path, developer_host_context: None
):
    from molt import custody_layout, dx
    from molt.cli import cargo_execution

    monkeypatch.setattr(cargo_execution, "compiler_source_root", lambda: tmp_path)
    # The synthetic checkout is a plain clone, not explicit host scratch.
    monkeypatch.setattr(
        dx, "_host_scratch_roots", lambda: ((tmp_path / "ambient").resolve(),)
    )

    slots = cargo_execution._build_slot_dir()

    assert slots == custody_layout.out_of_tree_scratch_root(tmp_path) / (
        "molt-build-slots"
    )
    assert not slots.is_relative_to(tmp_path.resolve())


def test_build_slot_dir_follows_the_artifact_root_not_tmpdir(
    monkeypatch, tmp_path: Path
):
    from molt.cli import cargo_execution

    ext_root = tmp_path / "external"
    monkeypatch.setenv("MOLT_EXT_ROOT", str(ext_root))
    monkeypatch.setenv("MOLT_DIFF_TMPDIR", str(tmp_path / "guest"))
    monkeypatch.setenv("TMPDIR", str(tmp_path / "control"))

    assert cargo_execution._build_slot_dir() == (
        ext_root.resolve() / "tmp" / "molt-build-slots"
    )


def test_build_slot_dir_stays_on_disk_under_memory_scratch(monkeypatch, tmp_path: Path):
    from molt.cli import cargo_execution

    ram = tmp_path / "ram"
    ram.mkdir()
    monkeypatch.setenv("MOLT_EXT_ROOT", str(tmp_path / "external"))
    monkeypatch.setenv("MOLT_SCRATCH_STORAGE", str(ram))

    assert not cargo_execution._build_slot_dir().is_relative_to(ram.resolve())


def test_build_slot_acquires_cross_platform_lock(monkeypatch, tmp_path: Path):
    from molt.cli import cargo_execution

    monkeypatch.setenv("MOLT_EXT_ROOT", str(tmp_path))
    monkeypatch.setenv("MOLT_DIFF_TMPDIR", str(tmp_path / "guest-output"))
    monkeypatch.setenv("MOLT_MAX_CONCURRENT_BUILDS", "1")

    with cargo_execution._build_slot() as slot:
        assert slot == 0
        assert (tmp_path / "tmp" / "molt-build-slots" / "slot-0.lock").exists()


def test_build_lock_creates_cross_platform_lock_file(monkeypatch, tmp_path: Path):
    from molt.cli import build_locks

    state_root = tmp_path / "state"
    monkeypatch.setattr(
        build_locks, "_build_state_root", lambda _project_root, _target=None: state_root
    )
    monkeypatch.delenv("MOLT_BUILD_LOCK_TIMEOUT", raising=False)

    with build_locks._build_lock(tmp_path, "unit"):
        assert (state_root / "build_locks" / "unit.lock").exists()


def test_shared_locks_create_cross_platform_lock_files(tmp_path: Path):

    cache_root = tmp_path / "cache"
    stdlib_object = tmp_path / "stdlib.o"

    from molt.file_locks import _shared_cache_lock

    with _shared_cache_lock("unit", cache_root=cache_root):
        assert (cache_root / "locks" / "unit.lock").exists()

    with cli_backend_cache._shared_stdlib_cache_lock(stdlib_object):
        assert (tmp_path / "stdlib.o.publish.lock").exists()


def test_cargo_build_env_does_not_select_a_python_generator(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, developer_host_context: None
) -> None:
    from tests.kache_test_support import isolate_compiler_cache_environment

    isolate_compiler_cache_environment(monkeypatch, tmp_path)
    monkeypatch.delenv("MOLT_BUILD_PYTHON", raising=False)
    assert "MOLT_BUILD_PYTHON" not in cli_cargo_execution._cargo_build_env()
    monkeypatch.setenv("MOLT_BUILD_PYTHON", "missing-poison")
    assert (
        cli_cargo_execution._cargo_build_env()["MOLT_BUILD_PYTHON"] == "missing-poison"
    )


def test_runtime_staticlib_names_are_target_platform_specific():
    from molt.cli import runtime_paths

    assert (
        runtime_paths._runtime_lib_archive_name("micro", "x86_64-pc-windows-msvc")
        == "molt_runtime.stdlib_micro.lib"
    )
    assert (
        runtime_paths._runtime_cargo_scratch_lib_name("x86_64-pc-windows-msvc")
        == "molt_runtime.lib"
    )
    assert runtime_paths._runtime_lib_archive_name(
        "micro", "x86_64-unknown-linux-gnu"
    ) == ("libmolt_runtime.stdlib_micro.a")
    assert (
        runtime_paths._runtime_cargo_scratch_lib_name("x86_64-unknown-linux-gnu")
        == "libmolt_runtime.a"
    )


def test_parse_io_mode_flag_virtual():
    from molt.cli.build_inputs import _parse_io_mode_flag

    env = _parse_io_mode_flag("virtual")
    assert env["MOLT_IO_MODE"] == "virtual"


def test_parse_io_mode_flag_real():
    from molt.cli.build_inputs import _parse_io_mode_flag

    env = _parse_io_mode_flag("real")
    assert "MOLT_IO_MODE" not in env  # real is default, no env var needed


def test_parse_io_mode_flag_invalid():
    from molt.cli.build_inputs import _parse_io_mode_flag

    try:
        _parse_io_mode_flag("invalid")
        assert False, "Should have raised ValueError"
    except ValueError:
        pass
