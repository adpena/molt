from __future__ import annotations
from tests.process_guard_common import run_guarded_test_process

import importlib
import os
import subprocess
from pathlib import Path

import pytest

COMPILER_METADATA = importlib.import_module("molt.cli.compiler_metadata")


def _git(repo: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return run_guarded_test_process(
        ["git", *args],
        cwd=repo,
        check=True,
        text=True,
        capture_output=True,
    )


def test_pathspec_clean_source_state_uses_unguarded_git_status_and_listing(
    monkeypatch, tmp_path: Path
) -> None:
    calls: list[dict[str, object]] = []

    def fake_run(
        cmd: list[str],
        **kwargs: object,
    ) -> subprocess.CompletedProcess[str]:
        calls.append({"cmd": cmd, **kwargs})
        if "status" in cmd:
            return subprocess.CompletedProcess(cmd, 0, "", "")
        if "ls-files" in cmd:
            return subprocess.CompletedProcess(
                cmd,
                0,
                "100644 abc123 0\tsrc/molt/frontend/cfg_analysis.py\0",
                "",
            )
        raise AssertionError(f"unexpected git command: {cmd}")

    monkeypatch.setattr(
        COMPILER_METADATA, "_run_completed_command", fake_run, raising=True
    )

    paths = (
        str(tmp_path / "src" / "molt" / "frontend"),
        str(tmp_path / "src" / "molt" / "cli" / "module_source.py"),
    )
    state = COMPILER_METADATA._compiler_clean_pathspec_source_state(tmp_path, paths)
    again = COMPILER_METADATA._compiler_clean_pathspec_source_state(tmp_path, paths)

    assert state is not None
    assert again == state
    assert state["kind"] == "git-clean-pathspec"
    assert state["pathspec_count"] == 2
    assert state["tracked_entry_count"] == 1
    assert len(calls) == 4
    assert calls[:2] == calls[2:]
    assert calls[0]["cmd"] == [
        "git",
        "-C",
        str(tmp_path.resolve()),
        "status",
        "--porcelain=v2",
        "--untracked-files=all",
        "--",
        "src/molt/cli/module_source.py",
        "src/molt/frontend",
    ]
    assert calls[1]["cmd"] == [
        "git",
        "-C",
        str(tmp_path.resolve()),
        "ls-files",
        "-s",
        "-z",
        "--",
        "src/molt/cli/module_source.py",
        "src/molt/frontend",
    ]
    assert calls[0]["memory_guard_prefix"] is None
    assert calls[1]["memory_guard_prefix"] is None
    assert calls[0]["timeout"] == 5.0
    assert calls[1]["timeout"] == 5.0


def test_pathspec_clean_source_state_ignores_dirty_files_outside_scope(
    tmp_path: Path,
) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    _git(repo, "init")
    _git(repo, "config", "user.email", "molt-test@example.invalid")
    _git(repo, "config", "user.name", "Molt Test")
    scoped = repo / "src" / "molt" / "frontend" / "cfg_analysis.py"
    outside_scope = repo / "README.md"
    scoped.parent.mkdir(parents=True, exist_ok=True)
    scoped.write_text("MARKER = 1\n", encoding="utf-8")
    outside_scope.write_text("clean\n", encoding="utf-8")
    _git(repo, "add", ".")
    _git(repo, "commit", "-m", "init")

    clean = COMPILER_METADATA._compiler_clean_pathspec_source_state(
        repo,
        (str(scoped.parent),),
    )
    assert clean is not None

    outside_scope.write_text("dirty\n", encoding="utf-8")
    still_clean = COMPILER_METADATA._compiler_clean_pathspec_source_state(
        repo,
        (str(scoped.parent),),
    )
    assert still_clean == clean

    # No cache_clear or new process: each operation must observe scoped edits.
    scoped.write_text("dirty\n", encoding="utf-8")
    dirty = COMPILER_METADATA._compiler_clean_pathspec_source_state(
        repo,
        (str(scoped.parent),),
    )
    assert dirty is None


def test_pathspec_clean_source_state_fails_closed_for_paths_outside_root(
    tmp_path: Path,
) -> None:
    root = tmp_path / "repo"
    root.mkdir()
    outside = tmp_path / "outside.py"
    outside.write_text("MARKER = 1\n", encoding="utf-8")

    assert (
        COMPILER_METADATA._compiler_clean_pathspec_source_state(root, (str(outside),))
        is None
    )


def test_clean_git_cannot_mask_an_explicit_compiler_input(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import file_hashing
    from molt.cli.backend_binary import _backend_fingerprint
    from tests.compiler_identity_helper import (
        compiler_build_admission,
        write_compiler_lock,
    )

    # The manifest declares this input even when the user's Git excludes it.
    write_compiler_lock(tmp_path)
    spec = "src/molt/backend_cache_layout.json"
    source = tmp_path / spec
    (tmp_path / ".gitignore").write_text(spec + "\n", encoding="utf-8")
    _git(tmp_path, "init")
    _git(tmp_path, "add", ".")
    _git(
        tmp_path,
        "-c",
        "user.name=Molt Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-m",
        "compiler inputs",
    )

    def fingerprint(stored: dict[str, object] | None = None) -> dict[str, object]:
        return _backend_fingerprint(
            tmp_path,
            cargo_profile="dev-fast",
            build_admission=compiler_build_admission(),
            backend_features=(),
            stored_fingerprint=stored,
        )

    source.write_bytes(b'{"layout":1}')
    first = fingerprint()
    with monkeypatch.context() as warm:

        def no_rehash(*args: object) -> None:
            raise AssertionError("unchanged compiler bytes were rehashed")

        warm.setattr(file_hashing, "_hash_source_tree_file", no_rehash)
        assert fingerprint(first) == first
    stamp = source.stat()
    source.write_bytes(b'{"layout":2}')
    os.utime(source, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
    assert not _git(tmp_path, "status", "--porcelain").stdout
    assert fingerprint(first)["hash"] != first["hash"]
