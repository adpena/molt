from __future__ import annotations

import hashlib
import json
import os
import shutil
import socket
import subprocess
import sys
import time
from itertools import product
from contextlib import contextmanager
from pathlib import Path

import pytest

from molt.cli.wasm_link_cache import (
    _locked_wasm_link_cache_entry,
    _publish_wasm_link_cache_entry,
    _read_wasm_link_cache_entry,
    _wasm_link_cache_entry,
)
from tests.process_guard_common import (
    close_owned_multiprocessing_child,
    close_owned_test_process,
    install_module_view,
    run_custody_subject_process,
    start_owned_test_process,
)

REPO_ROOT = Path(__file__).resolve().parents[2]
MOLT_CACHE_PRUNE = REPO_ROOT / "tools" / "molt_cache_prune.py"
WASM_BYTES = b"\x00asm\x01\x00\x00\x00cache-entry"


def _load_molt_cache_prune():
    from molt import cache_eviction

    return cache_eviction


def _cache_key(label: str) -> str:
    """A real SHA-256 cache key; an `xx-` label prefix pins the lock stripe."""
    digest = hashlib.sha256(label.encode("utf-8")).hexdigest()
    stripe, _, _rest = label.partition("-")
    if len(stripe) == 2 and all(char in "0123456789abcdef" for char in stripe):
        return stripe + digest[2:]
    return digest


@pytest.mark.parametrize("dry_run", [True, False])
def test_symbol_facts_retention_owns_only_completed_known_schema_records(
    tmp_path: Path, dry_run: bool
) -> None:
    from molt.default_paths import (
        TOOLCHAIN_SYMBOL_FACTS_CACHE_SCHEMA_VERSION,
        toolchain_symbol_facts_cache_entry,
    )

    cache_root = tmp_path / "cache"
    old_records = [
        toolchain_symbol_facts_cache_entry(
            cache_root, version, _cache_key(str(version))
        )
        for version in (1, TOOLCHAIN_SYMBOL_FACTS_CACHE_SCHEMA_VERSION)
    ]
    recent = old_records[-1].with_name(f"{_cache_key('recent')}.json")
    for path in (*old_records, recent):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b'{"facts":"independent retained bytes"}')
    preserved = [
        recent,
        recent.with_name(".publisher.json.tmp"),
        recent.with_name("unknown.json"),
        recent.parents[1]
        / f"v{TOOLCHAIN_SYMBOL_FACTS_CACHE_SCHEMA_VERSION + 1}"
        / recent.name,
        recent.parents[1] / "v06" / recent.name,
    ]
    for path in preserved[1:]:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"outside completed known-schema ownership")
    outside = tmp_path / "outside.json"
    outside.write_bytes(b"unrelated source")
    link = recent.with_name(f"{_cache_key('symlink')}.json")
    link.symlink_to(outside)
    old = time.time() - 10 * 86400
    for path in (*old_records, *preserved[1:]):
        os.utime(path, (old, old))

    result = _load_molt_cache_prune()._prune(
        cache_root, max_bytes=None, max_age_days=1, dry_run=dry_run
    )

    assert result["entries_before"] == 3
    assert result["entries_removed"] == 2
    assert all(path.exists() == dry_run for path in old_records)
    assert all(path.is_file() for path in preserved)
    assert link.is_symlink() and outside.read_bytes() == b"unrelated source"


def _cache_entry(cache_root: Path, label: str):
    return _wasm_link_cache_entry(
        "runtime_tree_shake",
        "runtime-tree-shake-test",
        _cache_key(label),
        cache_root=cache_root / "wasm_link",
    )


def test_pruner_treats_wasm_link_content_keys_as_independent_entries(
    tmp_path: Path,
) -> None:
    module = _load_molt_cache_prune()
    cache_root = tmp_path / "cache"
    first = _cache_entry(cache_root, "first")
    second = _cache_entry(cache_root, "second")
    for entry in (first, second):
        with _locked_wasm_link_cache_entry(entry):
            _publish_wasm_link_cache_entry(entry, WASM_BYTES)

    entries = module._collect_entries(cache_root)

    assert {entry.path for entry in entries} == {first.root, second.root}
    assert all(entry.lock_path is not None for entry in entries)


def test_pruner_preserves_locked_wasm_link_entry_then_removes_it(
    tmp_path: Path,
) -> None:
    module = _load_molt_cache_prune()
    cache_root = tmp_path / "cache"
    entry = _cache_entry(cache_root, "active")
    with _locked_wasm_link_cache_entry(entry):
        _publish_wasm_link_cache_entry(entry, WASM_BYTES)
        old = time.time() - 86400
        os.utime(entry.root, (old, old))
        active_result = module._prune(
            cache_root, max_bytes=None, max_age_days=0, dry_run=False
        )
        assert active_result["entries_removed"] == 0
        assert entry.artifact.is_file()

    old = time.time() - 86400
    os.utime(entry.root, (old, old))
    released_result = module._prune(
        cache_root, max_bytes=None, max_age_days=0, dry_run=False
    )
    assert released_result["entries_removed"] == 1
    assert not entry.root.exists()


def test_pruner_default_root_reuses_canonical_molt_cache(
    tmp_path: Path, monkeypatch
) -> None:
    module = _load_molt_cache_prune()
    cache_root = tmp_path / "canonical-cache"
    monkeypatch.setenv("MOLT_CACHE", str(cache_root))

    assert module._default_cache_root() == cache_root


def test_wasm_link_cache_locks_use_bounded_stable_stripes(tmp_path: Path) -> None:
    cache_root = tmp_path / "cache"
    first = _cache_entry(cache_root, "aa-first")
    same_stripe = _cache_entry(cache_root, "aa-second")
    other_stripe = _cache_entry(cache_root, "bb-third")

    assert first.lock == same_stripe.lock
    assert first.lock != other_stripe.lock
    assert first.lock.name == "aa.lock"
    assert first.key not in first.lock.name
    assert (
        first.lock.parent == cache_root / "wasm_link" / "runtime_tree_shake" / ".locks"
    )


def test_pruner_breaks_equal_mtime_ties_by_normalized_key_path(tmp_path: Path) -> None:
    module = _load_molt_cache_prune()
    cache_root = tmp_path / "cache"
    first = _cache_entry(cache_root, "aa-first")
    second = _cache_entry(cache_root, "bb-second")
    for entry in (second, first):
        with _locked_wasm_link_cache_entry(entry):
            _publish_wasm_link_cache_entry(entry, WASM_BYTES)
    tied_mtime = time.time() - 60
    for entry in (first, second):
        os.utime(entry.root, (tied_mtime, tied_mtime))

    result = module._prune(
        cache_root,
        max_bytes=max(
            module._entry_size_bytes(first.root),
            module._entry_size_bytes(second.root),
        ),
        max_age_days=None,
        dry_run=False,
    )

    assert result["entries_removed"] == 1
    assert not first.root.exists()
    assert second.root.exists()


def test_budget_comes_from_flags_then_projected_env_then_canonical_defaults() -> None:
    from molt import default_paths

    assert default_paths.resolve_budget(None, None, {}) == (
        float(default_paths.DEFAULT_MOLT_CACHE_MAX_GB),
        int(default_paths.DEFAULT_MOLT_CACHE_MAX_AGE_DAYS),
    )
    projected = {"MOLT_CACHE_MAX_GB": "7.5", "MOLT_CACHE_MAX_AGE_DAYS": "3"}
    assert default_paths.resolve_budget(None, None, projected) == (7.5, 3)
    assert default_paths.resolve_budget(2.0, 1, projected) == (2.0, 1)


def test_pruner_never_evicts_the_selected_home_or_bin(
    tmp_path: Path, monkeypatch
) -> None:
    module = _load_molt_cache_prune()
    for name in ("MOLT_HOME", "MOLT_BIN"):
        monkeypatch.delenv(name, raising=False)
    cache_root = tmp_path / "cache"
    tools = cache_root / "home" / "target-root" / "toolchains" / "tool"
    tools.parent.mkdir(parents=True)
    tools.write_bytes(b"provisioned tool state")
    from molt.default_paths import shared_stdlib_cache_entry

    stale, _lock = shared_stdlib_cache_entry(cache_root, "a" * 64)
    stale.mkdir(parents=True)
    (stale / "payload").write_bytes(b"evictable")
    old = time.time() - 30 * 86400
    for path in (tools, tools.parent, cache_root / "home", stale / "payload", stale):
        os.utime(path, (old, old))

    summary = module._prune(cache_root, max_bytes=0, max_age_days=0, dry_run=False)

    assert not stale.exists()
    assert tools.read_bytes() == b"provisioned tool state"
    assert set(summary["protected_state"]) == {
        str((cache_root / name).resolve()) for name in ("home", "locks")
    }


def test_pruner_preserves_unowned_native_names_and_does_not_follow_links(tmp_path):
    module = _load_molt_cache_prune()
    cache = tmp_path / "cache"
    namespace = cache / "shared-stdlib"
    namespace.mkdir(parents=True)
    (namespace / "_molt_generated_old.py").write_bytes(b"old flat namespace")
    (namespace / ".DS_Store").write_bytes(b"unknown metadata")
    (namespace / "unknown-directory").mkdir()
    outside = tmp_path / "unrelated"
    outside.mkdir()
    protected = outside / "owner-data"
    protected.write_bytes(b"outside cache")
    try:
        (namespace / "link").symlink_to(outside, target_is_directory=True)
        (namespace / "dangling").symlink_to(tmp_path / "absent")
    except OSError as exc:
        pytest.skip(f"symlink creation is unavailable: {exc}")
    result = module._prune(cache, max_bytes=0, max_age_days=0, dry_run=False)
    assert result["entries_removed"] == 0
    assert result["entries_failed"] == 0
    assert len(list(namespace.iterdir())) == 5
    assert protected.read_bytes() == b"outside cache"


def test_pruner_accepts_entries_vanished_after_directory_listing(tmp_path, monkeypatch):
    module = _load_molt_cache_prune()
    cache = tmp_path / "cache"
    namespace = cache / "shared-stdlib"
    stale = namespace / ("a" * 64)
    stale.mkdir(parents=True)
    real_children = module._children

    def race(path):
        children = real_children(path)
        if path == namespace:
            stale.rmdir()
        return children

    monkeypatch.setattr(module, "_children", race)
    result = module._prune(cache, max_bytes=0, max_age_days=0, dry_run=False)
    assert result["entries_removed"] == result["entries_failed"] == 0
    assert (cache / "locks" / "prune.lock").is_file()


def _snapshot_tree(root: Path):
    from molt.default_paths import cache_control_root
    from molt.file_hashing import content_change_time_ns

    control_root = cache_control_root(root)
    result = {}
    for path in [root, *sorted(root.rglob("*"))]:
        info = path.lstat()
        # Windows byte-range locks prevent data reads, including by this
        # observer. The control owner is observed through native metadata;
        # logical cache payloads retain the independent byte-content oracle.
        control_file = (
            os.name == "nt" and path.is_relative_to(control_root) and path.is_file()
        )
        if control_file:
            change_time = content_change_time_ns(path, info)
            assert change_time is not None, f"cannot observe cache control: {path}"
        payload = (
            ("symlink", os.readlink(path))
            if path.is_symlink()
            else ("control", (info.st_size, change_time))
            if control_file
            else ("file", path.read_bytes())
            if path.is_file()
            else ("directory", None)
        )
        result[str(path.relative_to(root))] = (
            info.st_dev,
            info.st_ino,
            info.st_mtime_ns,
            payload,
        )
    return result


def _run_pruner(cache: Path, *, dry_run: bool = False):
    command = [
        sys.executable,
        "-B",
        str(MOLT_CACHE_PRUNE),
        "--cache-dir",
        str(cache),
        "--max-gb",
        "0",
        "--max-age-days",
        "0",
    ]
    if dry_run:
        command.append("--dry-run")
    completed = run_custody_subject_process(
        command, capture_output=True, text=True, timeout=30
    )
    assert completed.returncode == 0, completed.stdout + completed.stderr
    return completed.stdout


@pytest.mark.parametrize("existing_locks", [False, True])
def test_real_pruner_dry_run_creates_no_locks_or_other_files(tmp_path, existing_locks):
    from molt.default_paths import (
        native_stdlib_archive_cache_entry,
        native_stdlib_object_cache_entry,
        shared_stdlib_cache_entry,
    )

    cache = tmp_path / "cache"
    stdlib, stdlib_lock = shared_stdlib_cache_entry(cache, "b" * 64)
    wasm = _cache_entry(cache, "cc-dry-run")
    native, native_lock = native_stdlib_object_cache_entry(cache, "d" * 64)
    content, content_lock = native_stdlib_archive_cache_entry(cache, "e" * 64)
    for root in (stdlib, wasm.root, native, content):
        root.mkdir(parents=True)
        (root / "payload").write_bytes(b"reclaimable")
    # Idle beyond the shared-stdlib reader grace, so a byte budget reclaims it.
    idle = time.time() - 30 * 86400
    os.utime(stdlib, (idle, idle))
    if existing_locks:
        for lock in (
            stdlib_lock,
            wasm.lock,
            native_lock,
            content_lock,
        ):
            lock.parent.mkdir(parents=True, exist_ok=True)
            lock.write_bytes(b"unchanged advisory contents")
    before = _snapshot_tree(cache)
    output = _run_pruner(cache, dry_run=True)
    assert "removed.entries=4" in output
    assert _snapshot_tree(cache) == before


def test_pruner_cli_imports_only_light_cache_authorities(tmp_path):
    code = r"""import builtins, json, runpy, sys, time
# Guard bootstrap may already own heavy modules before the subject starts.
baseline = set(sys.modules)
def forbidden(name):
    return name in ('molt.cli', 'molt.frontend', 'molt.dx') or name.startswith(
        ('molt.cli.', 'molt.frontend.', 'molt.dx.'))
original_import = builtins.__import__
def light_import(name, globals=None, locals=None, fromlist=(), level=0):
    requested = [name] + [name + '.' + item for item in (fromlist or ())]
    assert not any(forbidden(item) for item in requested), requested
    return original_import(name, globals, locals, fromlist, level)
builtins.__import__ = light_import
# Sensitivity includes cached imports: preloading dx must not conceal a new dependency.
for statement in ('import molt.dx', 'from molt import dx', 'import molt.cli'):
    try:
        exec(statement, {})
    except AssertionError:
        pass
    else:
        raise AssertionError('import oracle missed ' + statement)
started = time.perf_counter()
sys.argv = [sys.argv[1], '--cache-dir', sys.argv[2], '--dry-run']
try:
    runpy.run_path(sys.argv[0], run_name='__main__')
except SystemExit as exit:
    assert exit.code == 0
finally:
    builtins.__import__ = original_import
unexpected = [name for name in set(sys.modules) - baseline if forbidden(name)]
assert unexpected == [], unexpected
print(json.dumps({'elapsed_seconds': time.perf_counter() - started,
                  'loaded_modules': len(sys.modules)}))
"""
    cache = tmp_path / "nonexistent"
    completed = run_custody_subject_process(
        [sys.executable, "-B", "-c", code, str(MOLT_CACHE_PRUNE), str(cache)],
        capture_output=True,
        text=True,
        timeout=15,
    )
    assert completed.returncode == 0, completed.stdout + completed.stderr
    measurement = json.loads(completed.stdout.splitlines()[-1])
    assert measurement["elapsed_seconds"] >= 0
    assert not cache.exists()


_CACHE_OWNER_CODE = r"""
import json, os, socket, sys
from pathlib import Path
cache, port = sys.argv[1:]
cache = Path(cache)
os.environ['MOLT_CACHE'] = str(cache)
from molt.default_paths import shared_stdlib_publish_lock_path

def barrier(entry, lock):
    # The OS lock is held before the child announces readiness. The release
    # wait has no deadline: the parent's test body takes as long as the host
    # allows, and a dead parent closes the socket, so recv returns b''.
    with socket.create_connection(('127.0.0.1', int(port)), timeout=20) as channel:
        channel.sendall((json.dumps({'entry': str(entry) if entry else None,
                                    'lock': str(lock)}) + '\n').encode())
        channel.settimeout(None)
        assert channel.recv(1) == b'R'

from molt.cli.backend_cache import _stdlib_object_cache_path, _shared_stdlib_cache_lock
from molt.file_publication import staged_file_path
archive = _stdlib_object_cache_path(cache / 'program.o', 'a' * 64)
with _shared_stdlib_cache_lock(archive):
    archive.parent.mkdir(parents=True, exist_ok=True)
    archive.write_bytes(b'shared archive generation')
    for suffix in ('.count', '.key', '.manifest.json', '.partition.json',
                   '.sha256', '.symbol-contract.json', '.symbols.json'):
        archive.with_suffix(suffix).write_bytes(suffix.encode())
    staged_file_path(archive).write_bytes(b'in-flight publication')
    barrier(archive.parent, shared_stdlib_publish_lock_path(archive))
print('RELEASED')
"""


_OWNER_START_DEADLINE_S = 300.0


def _accept_owner(
    server: socket.socket, process: subprocess.Popen[str]
) -> socket.socket:
    """Wait for the owner's connection while the owner is alive.

    Its start imports the CLI, which a loaded host can delay for tens of
    seconds; liveness, not a short deadline, decides. An owner that exits
    first fails the test with its output.
    """
    server.settimeout(0.5)
    deadline = time.monotonic() + _OWNER_START_DEADLINE_S
    while True:
        try:
            channel, _address = server.accept()
            return channel
        except TimeoutError:
            if process.poll() is not None:
                stdout, stderr = process.communicate()
                raise AssertionError(
                    f"cache owner exited {process.returncode} before readiness: "
                    f"{stdout}{stderr}"
                ) from None
            if time.monotonic() > deadline:
                raise


@contextmanager
def _active_cache_owner(cache: Path):
    with socket.socket() as server:
        server.bind(("127.0.0.1", 0))
        server.listen(1)
        process = start_owned_test_process(
            [
                sys.executable,
                "-B",
                "-c",
                _CACHE_OWNER_CODE,
                str(cache),
                str(server.getsockname()[1]),
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        channel = None
        try:
            channel = _accept_owner(server, process)
            channel.settimeout(30)
            with channel.makefile("rb") as stream:
                ready = json.loads(stream.readline())
            yield ready
            channel.sendall(b"R")
            stdout, stderr = process.communicate(timeout=30)
            assert process.returncode == 0, stdout + stderr
            assert stdout.strip() == "RELEASED"
        finally:
            if channel is not None:
                channel.close()
            close_owned_test_process(process)


def _assert_external_lock_availability(lock: Path, available: bool):
    code = r"""import sys
from pathlib import Path
from molt.file_locks import _try_acquire_file_lock, _release_file_lock
handle = _try_acquire_file_lock(Path(sys.argv[1]), create=False)
try:
    assert (handle is not None) == (sys.argv[2] == 'available')
finally:
    if handle is not None:
        _release_file_lock(handle)
"""
    result = run_custody_subject_process(
        [
            sys.executable,
            "-B",
            "-c",
            code,
            str(lock),
            "available" if available else "busy",
        ],
        capture_output=True,
        text=True,
        timeout=15,
    )
    assert result.returncode == 0, result.stdout + result.stderr


def test_real_pruner_respects_other_process_owner_and_reclaims_after_release(
    tmp_path, monkeypatch
):
    from molt.default_paths import shared_stdlib_cache_entry

    cache = tmp_path / "cache"
    # Build slots live in control_state_dir, outside this cache. Their routing
    # and exclusion are owned by test_manifest_cli_integration; acquiring a
    # host-wide slot here would contend with unrelated real builds.
    monkeypatch.setenv("MOLT_CACHE", str(cache))
    monkeypatch.delenv("MOLT_HOME", raising=False)
    monkeypatch.delenv("MOLT_BIN", raising=False)
    retained = [cache / "locks" / "neighbor.state", cache / "home" / "bin" / "molt"]
    for path in retained:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"durable owner state")
    snapshots = {path: (path.stat().st_ino, path.read_bytes()) for path in retained}
    with _active_cache_owner(cache) as ready:
        lock = Path(ready["lock"])
        entry = Path(ready["entry"])
        os.utime(lock, (1, 1))
        lock_before = lock.stat()
        entry_before = _snapshot_tree(entry)
        first_byte = "00" if entry.name[:2] != "00" else "ff"
        inactive, _name = shared_stdlib_cache_entry(cache, first_byte * 32)
        inactive.mkdir(parents=True)
        (inactive / "stale.py").write_bytes(b"old generation")
        idle = time.time() - 30 * 86400
        os.utime(inactive, (idle, idle))
        unknown = cache / "shared-stdlib" / ".DS_Store"
        unknown.write_bytes(b"harmless unknown child")
        unknown_before = (unknown.stat().st_ino, unknown.read_bytes())
        retired_flat = cache / ("stdlib_shared_" + "b" * 64 + ".a")
        retired_flat.write_bytes(b"legacy active writer may still own this")
        output = _run_pruner(cache)
        assert not inactive.exists() and retired_flat.exists()
        assert (unknown.stat().st_ino, unknown.read_bytes()) == unknown_before
        assert "failed.entries=0" in output
        assert "busy.entries=1" in output
        assert _snapshot_tree(entry) == entry_before
        assert (lock.stat().st_dev, lock.stat().st_ino, lock.stat().st_mtime_ns) == (
            lock_before.st_dev,
            lock_before.st_ino,
            lock_before.st_mtime_ns,
        )
        for path, expected in snapshots.items():
            assert (path.stat().st_ino, path.read_bytes()) == expected
        _assert_external_lock_availability(lock, False)
        before_dry_run = _snapshot_tree(cache)
        _run_pruner(cache, dry_run=True)
        assert _snapshot_tree(cache) == before_dry_run
    _assert_external_lock_availability(lock, True)
    # Released, the fresh entry still has its reader grace; once idle past it,
    # the next prune reclaims it.
    output = _run_pruner(cache)
    assert "busy.entries=1" in output and entry.exists()
    idle = time.time() - 30 * 86400
    os.utime(entry, (idle, idle))
    output = _run_pruner(cache)
    assert "busy.entries=0" in output
    assert not entry.exists()
    assert lock.stat().st_ino == lock_before.st_ino
    assert all(
        (path.stat().st_ino, path.read_bytes()) == snapshots[path] for path in retained
    )


def test_pruner_removes_abandoned_stdlib_stages_without_archive(tmp_path):
    from molt.cli.backend_cache import _stdlib_object_cache_path
    from molt.file_publication import staged_file_path

    cache = tmp_path / "cache"
    archive = _stdlib_object_cache_path(cache / "program.o", "a" * 64)
    assert archive is not None
    archive.parent.mkdir(parents=True, exist_ok=True)
    stage = staged_file_path(archive)
    stage.write_bytes(b"abandoned unpublished generation")
    assert not archive.exists()
    # An abandoned entry is reclaimed once idle past the reader grace.
    idle = time.time() - 30 * 86400
    os.utime(archive.parent, (idle, idle))
    output = _run_pruner(cache)
    assert "removed.entries=1" in output
    assert not stage.exists() and not archive.parent.exists()


@pytest.mark.parametrize(
    "relative",
    [
        "wasm_link",
        "wasm_link/runtime_tree_shake",
        "wasm_link/runtime_tree_shake/schema",
        "shared-stdlib",
        "native-stdlib-archives-v1",
        "native-stdlib-objects-v1",
    ],
)
def test_pruner_does_not_traverse_namespace_symlinks(tmp_path, relative):
    module = _load_molt_cache_prune()
    cache = tmp_path / "cache"
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "valuable").write_bytes(b"unrelated ownership")
    link = cache / relative
    link.parent.mkdir(parents=True)
    try:
        link.symlink_to(outside, target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"symlink creation is unavailable: {exc}")
    result = module._prune(cache, max_bytes=0, max_age_days=0, dry_run=False)
    assert result["entries_removed"] == 0
    assert link.is_symlink()
    assert (outside / "valuable").read_bytes() == b"unrelated ownership"


def test_legacy_standalone_index_matches_original_name_predicate():
    module = _load_molt_cache_prune()
    # Exercise empty components, overlapping stems and leading-dot stages.
    # Each singleton matters: a second owner must not mask an overbroad match.
    stems = {
        ".".join(parts)
        for width in (1, 2, 3)
        for parts in product(("", "a", "b"), repeat=width)
    }
    stems.update(("foo.bar", ".foo.bar", "foo..bar", "é.λ"))
    names = stems | {
        prefix + stem + suffix
        for stem in stems
        for prefix in ("", ".")
        for suffix in (".", ".key", ".a.123.tmp", "neighbor.key")
    }
    for owners in [*((stem,) for stem in sorted(stems)), tuple(sorted(stems))]:
        index = module._LegacyStandaloneNames()
        for stem in owners:
            index.add(stem)
        for name in names:
            expected = any(
                name == stem or name.startswith((stem + ".", "." + stem + "."))
                for stem in owners
            )
            assert index.protects(name) == expected, (owners, name)


def test_mixed_legacy_native_writers_are_not_eviction_candidates(tmp_path):
    from molt.default_paths import shared_stdlib_cache_entry

    module = _load_molt_cache_prune()
    cache = tmp_path / "cache"
    legacy_archive = "a" * 64 + ".artifact-" + "c" * 64 + ".a"
    legacy = [
        cache / ("stdlib_shared_" + "a" * 64 + ".a"),
        cache / (".stdlib_shared_" + "a" * 64 + ".a.123.456.objects.tmp") / "job.json",
        cache / "native-stdlib-objects-v1" / "ab" / ("ab" * 32 + ".entry"),
        cache / "native-stdlib-objects-v1" / "ab" / ("ab" * 32 + ".entry.publish.lock"),
        cache / "explicit.a",
        cache / "explicit.a.publish.lock",
        cache / "explicit.sha256",
        cache / legacy_archive,
        cache / (legacy_archive + ".publish.lock"),
        cache / ("." + legacy_archive + ".123.tmp"),
    ]
    for path in legacy:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"possibly active old producer")
    identity = {path: (path.stat().st_ino, path.read_bytes()) for path in legacy}
    entry, _ = shared_stdlib_cache_entry(cache, "f" * 64)
    entry.mkdir(parents=True)
    (entry / "stdlib.a").write_bytes(b"inactive current generation")
    idle = time.time() - 30 * 86400
    os.utime(entry, (idle, idle))
    neighbor = cache / ("a" * 64 + ".artifact-" + "d" * 64 + ".a")
    neighbor.write_bytes(b"completed current artifact without legacy owner")
    result = module._prune(cache, max_bytes=0, max_age_days=0, dry_run=False)
    assert result["entries_removed"] == 2
    assert not neighbor.exists()
    assert not entry.exists()
    assert identity == {
        path: (path.stat().st_ino, path.read_bytes()) for path in legacy
    }
    assert result["legacy_native_state"]


def test_legacy_retention_preserves_an_open_lock_inode_and_active_stage(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    module = _load_molt_cache_prune()
    cache = tmp_path / "cache"
    cache.mkdir()
    archive = cache / ("stdlib_shared_" + "a" * 64 + ".a")
    lock = archive.with_name(archive.name + ".publish.lock")
    stage = cache / ("." + archive.name + ".123.456.objects.tmp") / "job.json"
    stage.parent.mkdir()
    archive.write_bytes(b"old writer's required archive")
    stage.write_bytes(b"old compilation still owns this stage")
    lock.write_bytes(b"")
    now = 100 * 86400.0
    clock = install_module_view(monkeypatch, "time", time, module, time=lambda: now)
    old = cache / ("b" * 64 + ".artifact-" + "c" * 64 + ".a")
    hot = cache / ("d" * 64 + ".artifact-" + "e" * 64 + ".a")
    old.write_bytes(b"optional inactive current artifact")
    hot.write_bytes(b"optional recently used current artifact")
    for path in (archive, stage, stage.parent, lock, old):
        os.utime(path, (1, 1))
    os.utime(hot, (now, now))
    payloads = {path: path.read_bytes() for path in (archive, stage, hot)}
    identity = lock.stat()
    # A waiter can open the old inode before its current holder releases it.
    # No lock held now does not imply no descriptor can acquire that inode.
    with lock.open("rb") as waiting:
        handle = _try_acquire_file_lock(lock, create=False)
        assert handle is not None
        try:
            result = module._prune(cache, max_bytes=None, max_age_days=7, dry_run=False)
            assert result["entries_removed"] == 1 and not old.exists()
            assert os.path.samestat(identity, os.fstat(waiting.fileno()))
            assert os.path.samestat(identity, lock.stat())
        finally:
            _release_file_lock(handle)
        clock.time = lambda: now + 3600
        result = module._prune(cache, max_bytes=None, max_age_days=7, dry_run=False)
        assert result["entries_removed"] == 0
        assert os.path.samestat(identity, lock.stat())
        assert os.path.samestat(lock.stat(), os.fstat(waiting.fileno()))
        assert {path: path.read_bytes() for path in payloads} == payloads


@pytest.mark.parametrize("family", ["module_analysis", "module_lowering"])
def test_frontend_retention_evicts_old_immutable_leaves_to_budget(tmp_path, family):
    module = _load_molt_cache_prune()
    cache = tmp_path / "cache"
    root = cache / family
    root.mkdir(parents=True)
    old, recent, staging = (root / name for name in ("a.json", "b.json", ".b.tmp"))
    old.write_bytes(b"0123456789")
    recent.write_bytes(b"abcdefghij")
    staging.write_bytes(b"live atomic publication")
    os.utime(old, (1, 1))
    os.utime(recent, (2, 2))
    result = module._prune(cache, max_bytes=10, max_age_days=None, dry_run=False)
    assert result["bytes_remaining"] == 10
    assert not old.exists()
    assert recent.read_bytes() == b"abcdefghij"
    assert staging.read_bytes() == b"live atomic publication"


@pytest.fixture
def retention_cache(tmp_path):
    from molt import cache_eviction

    cache = tmp_path / "cache"
    (cache / "module_lowering").mkdir(parents=True)
    entry = cache / "module_lowering/entry.json"
    entry.write_bytes(b"old immutable cache payload")
    os.utime(entry, (1, 1))
    env = {
        "MOLT_CACHE": str(cache),
        "MOLT_CACHE_PRUNE": "1",
        "MOLT_CACHE_MAX_GB": "0",
        "MOLT_CACHE_MAX_AGE_DAYS": "30",
    }
    return cache_eviction, cache, entry, env


def test_retention_coalesces_under_canonical_lock_and_explicit_prune_is_unthrottled(
    retention_cache, monkeypatch
):
    module, cache, entry, env = retention_cache
    first = module.automatic_retention(env)
    assert first["status"] == "completed" and first["entries_removed"] == 1
    assert not entry.exists()
    entry.write_bytes(b"published after the sweep")
    with monkeypatch.context() as patch:
        patch.setattr(
            _load_molt_cache_prune(),
            "_collect_entries",
            lambda *_args, **_kwargs: pytest.fail(
                "recent automatic sweep must not inventory"
            ),
        )
        assert module.automatic_retention(dict(env))["status"] == "recent"
    assert entry.exists()
    result = _load_molt_cache_prune()._prune(
        cache, max_bytes=0, max_age_days=None, dry_run=False
    )
    assert result["entries_removed"] == 1 and not entry.exists()


def test_retention_interval_is_the_callers_staleness_tolerance(retention_cache):
    # One stamp serves every automatic caller. A CLI build tolerates a day-old
    # sweep (CLI_CACHE_RETENTION_INTERVAL_SECONDS); the proof queue sweeps again
    # after five minutes.
    from molt.default_paths import (
        CACHE_MAINTENANCE_INTERVAL_SECONDS,
        CLI_CACHE_RETENTION_INTERVAL_SECONDS,
        shared_cache_lock_path,
    )

    module, cache, entry, env = retention_cache
    stamp = shared_cache_lock_path(cache, "prune")
    stamp.parent.mkdir(parents=True)
    stamp.write_text(str(time.time() - 3600), encoding="ascii")
    assert (
        CACHE_MAINTENANCE_INTERVAL_SECONDS < 3600 < CLI_CACHE_RETENTION_INTERVAL_SECONDS
    )
    daily = module.automatic_retention(
        env, min_interval_seconds=CLI_CACHE_RETENTION_INTERVAL_SECONDS
    )
    assert daily["status"] == "recent" and entry.exists()
    queue = module.automatic_retention(env)
    assert queue["status"] == "completed" and queue["entries_removed"] == 1
    assert queue["bytes_removed"] == len(b"old immutable cache payload")
    assert not entry.exists()


def test_retention_protects_home_and_bin_from_its_supplied_environment(
    retention_cache, monkeypatch
):
    from molt.default_paths import backend_cache_artifact_filename

    module, cache, home_entry, env = retention_cache
    bin_root = cache / "module_analysis"
    bin_root.mkdir()
    bin_entry = bin_root / "installed.json"
    bin_entry.write_bytes(b"selected executable state")
    evictable = cache / backend_cache_artifact_filename(
        "a" * 64 + "|artifact:" + "b" * 64, ".a"
    )
    evictable.write_bytes(b"optional archive")
    monkeypatch.setenv("MOLT_HOME", str(cache / "ambient-home"))
    monkeypatch.setenv("MOLT_BIN", str(cache / "ambient-bin"))
    ambient = dict(os.environ)
    selected = {
        **env,
        "MOLT_HOME": str(home_entry.parent),
        "MOLT_BIN": str(bin_root),
    }
    result = module.automatic_retention(selected)
    assert result["entries_removed"] == 1
    assert not evictable.exists()
    assert home_entry.read_bytes() == b"old immutable cache payload"
    assert bin_entry.read_bytes() == b"selected executable state"
    assert dict(os.environ) == ambient


def test_retention_busy_custody_never_waits_or_inventories(
    retention_cache, monkeypatch
):
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    module, cache, entry, env = retention_cache
    lock = _try_acquire_file_lock(cache / "locks/prune.lock")
    assert lock is not None
    try:
        with monkeypatch.context() as patch:
            patch.setattr(
                _load_molt_cache_prune(),
                "_collect_entries",
                lambda *_args, **_kwargs: pytest.fail("busy sweep must not inventory"),
            )
            assert module.automatic_retention(env)["status"] == "busy"
        assert entry.exists()
    finally:
        _release_file_lock(lock)
    assert module.automatic_retention(env)["entries_removed"] == 1


def test_retention_throttles_failed_attempt_and_obeys_optout(
    retention_cache, monkeypatch
):
    module, cache, entry, env = retention_cache
    pruner = _load_molt_cache_prune()
    now = time.time()
    # The pruner's private clock; other modules keep the real one.
    clock = install_module_view(monkeypatch, "time", time, pruner, time=lambda: now)
    with monkeypatch.context() as patch:

        def fail(_root, **_kwargs):
            raise OSError("inventory unavailable")

        patch.setattr(pruner, "_collect_entries", fail)
        first = module.automatic_retention(env)
    assert first == {"status": "failed", "error": "OSError: inventory unavailable"}
    assert module.automatic_retention(env)["status"] == "recent"
    clock.time = lambda: now + pruner.AUTOMATIC_PRUNE_INTERVAL_SECONDS
    assert module.automatic_retention({**env, "MOLT_CACHE_PRUNE": "0"}) is None
    assert entry.exists()
    assert module.automatic_retention(env)["entries_removed"] == 1


@pytest.mark.parametrize("failure", [MemoryError, KeyboardInterrupt])
def test_retention_does_not_swallow_resource_or_cancellation_failure(
    retention_cache, monkeypatch, failure
):
    module, _cache, _entry, env = retention_cache

    def fail(_root, **_kwargs):
        raise failure("guarded operation interrupted")

    monkeypatch.setattr(_load_molt_cache_prune(), "_collect_entries", fail)
    with pytest.raises(failure, match="guarded operation interrupted"):
        module.automatic_retention(env)


def test_failed_long_retention_throttles_from_completion(retention_cache, monkeypatch):
    module, _cache, _entry, env = retention_cache
    pruner = _load_molt_cache_prune()
    now = time.time()
    clock = install_module_view(monkeypatch, "time", time, pruner, time=lambda: now)

    def fail(_root, **_kwargs):
        clock.time = lambda: now + 86400
        raise OSError("long collection failed")

    with monkeypatch.context() as patch:
        patch.setattr(pruner, "_collect_entries", fail)
        assert module.automatic_retention(env)["status"] == "failed"
    assert module.automatic_retention(env)["status"] == "recent"
    clock.time = lambda: now + 86400 + pruner.AUTOMATIC_PRUNE_INTERVAL_SECONDS
    assert module.automatic_retention(env)["entries_removed"] == 1


def test_completion_stamp_error_preserves_original_retention_failure(
    retention_cache, monkeypatch
):
    module, cache, _entry, _env = retention_cache
    pruner = _load_molt_cache_prune()
    clock = install_module_view(monkeypatch, "time", time, pruner, time=time.time)
    original = MemoryError("original inventory failure")

    def stamp_failure():
        raise OSError("completion clock unavailable")

    def fail(_root, **_kwargs):
        clock.time = stamp_failure
        raise original

    monkeypatch.setattr(pruner, "_collect_entries", fail)
    with pytest.raises(MemoryError) as caught:
        module._prune(cache, max_bytes=0, max_age_days=0, dry_run=False, automatic=True)
    assert caught.value is original
    assert "completion clock unavailable" in " ".join(caught.value.__notes__)


def _managed_backend_leaf(root: Path, label: str) -> Path:
    namespace = root / "backend-tir-v1" / _cache_key(label)
    functions = namespace / "functions"
    functions.mkdir(parents=True)
    tag = namespace / "CACHEDIR.TAG"
    tag.write_bytes(
        b"Signature: 8a477f597d28d172789f06886806bc55\n"
        b"# Molt managed backend compilation cache v1\n"
    )
    (namespace / ".trim.lock").touch()
    key, payload = _cache_key("compiled-" + label), label.encode("utf-8")
    leaf = functions / (key + ".bin")
    leaf.write_bytes(
        b"MOLT:CACHE-ARTIFACT:v1\0\0"
        + key.encode("ascii")
        + len(payload).to_bytes(8, "big")
        + hashlib.sha256(payload).digest()
        + payload
    )
    old = time.time() - 6 * 86400
    for member in (tag, leaf):
        os.utime(member, (old, old))
    return leaf


@pytest.mark.skipif(os.name != "posix", reason="POSIX FIFO descriptor admission")
def test_replaced_backend_artifact_opens_without_blocking(tmp_path: Path) -> None:
    from molt.cache_eviction import _read_backend_prefix
    from molt.file_hashing import open_stable_read_descriptor

    path = tmp_path / "observed.bin"
    path.write_bytes(b"artifact")
    observed = path.stat()
    path.unlink()
    os.mkfifo(path)
    # A live peer keeps an accidental blocking open from hanging this test.
    # Inspect the actual descriptor mode before removing that peer.
    peer = os.open(path, os.O_RDWR | os.O_NONBLOCK)
    try:
        with os.fdopen(open_stable_read_descriptor(path), "rb") as opened:
            assert not os.get_blocking(opened.fileno())
    finally:
        os.close(peer)
    assert _read_backend_prefix(path, observed, 4) == b""


def test_backend_retention_removes_only_old_owned_envelopes(tmp_path: Path) -> None:
    prune = _load_molt_cache_prune()
    root = tmp_path / "cache"
    old = _managed_backend_leaf(root, "old")
    functions = old.parent
    untouched = [functions / "operator-note", functions / ("." + old.name + ".tmp.1.7")]
    for path in untouched:
        path.write_bytes(b"foreign or unpublished")
    fake = functions / (_cache_key("forged") + ".bin")
    fake.write_bytes(old.read_bytes())  # real envelope, different key
    short = functions / (_cache_key("short") + ".bin")
    short.write_bytes(b"operator payload")
    recent = _managed_backend_leaf(root, "recent namespace")
    (recent.parent.parent / "CACHEDIR.TAG").touch()
    hot_leaf = _managed_backend_leaf(root, "recent leaf")
    hot_leaf.touch()
    poisoned = _managed_backend_leaf(root, "quarantined")
    poison = poisoned.with_suffix(".poison")
    poison.write_bytes(b"nondeterminism evidence")
    legacy = _managed_backend_leaf(root, "historical")
    legacy_namespace = root / legacy.parent.parent.name
    legacy.parent.parent.rename(legacy_namespace)
    generic = _managed_backend_leaf(root, "explicit")
    (generic.parent.parent / "CACHEDIR.TAG").write_bytes(
        b"Signature: 8a477f597d28d172789f06886806bc55\n"
        b"# This file is a cache directory tag created by Molt.\n"
    )
    dangling = functions / (_cache_key("unpublished") + ".bin")
    dangling.symlink_to(tmp_path / "missing")
    aged = time.time() - 6 * 86400
    for path in (fake, short, generic.parent.parent / "CACHEDIR.TAG"):
        os.utime(path, (aged, aged))
    untouched += [
        fake,
        short,
        recent,
        hot_leaf,
        poisoned,
        poison,
        generic,
        legacy_namespace / "functions" / legacy.name,
    ]
    before = {path: path.read_bytes() for path in untouched}
    options = dict(max_bytes=2**40, max_age_days=365)
    assert prune._prune(root, dry_run=True, **options)["entries_removed"] == 1
    assert old.is_file()
    assert prune._prune(root, dry_run=False, **options)["entries_removed"] == 1
    assert not old.exists()
    assert dangling.is_symlink()
    assert {path: path.read_bytes() for path in untouched} == before


def test_backend_retirement_preserves_lock_and_final_name_replacements(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import cache_eviction
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock
    from molt.file_publication import unlink_owned_file

    leaf = _managed_backend_leaf(tmp_path, "retired")
    (entry,) = cache_eviction._collect_entries(tmp_path)
    lock = leaf.parent.parent / ".trim.lock"
    held = _try_acquire_file_lock(lock, create=False)
    assert held is not None
    try:
        assert cache_eviction._remove_entry(entry, dry_run=False) == "busy"
        assert leaf.exists()
    finally:
        _release_file_lock(held)

    def replace_before_unlink(path: Path, identity: os.stat_result | None) -> bool:
        path.rename(path.with_suffix(".saved"))
        path.write_bytes(b"new owner")
        return unlink_owned_file(path, identity)

    monkeypatch.setattr(cache_eviction, "unlink_owned_file", replace_before_unlink)
    assert cache_eviction._remove_entry(entry, dry_run=False) == "busy"
    assert leaf.read_bytes() == b"new owner"

    leaf.unlink()
    assert not unlink_owned_file(leaf, entry.metadata)
    assert cache_eviction._remove_entry(entry, dry_run=False) == "busy"


@pytest.mark.parametrize(
    "limit", ["MOLT_BACKEND_TIR_CACHE_MAX_ENTRIES", "MOLT_BACKEND_TIR_CACHE_DISK_MB"]
)
def test_scheduled_backend_capacity_respects_a_live_namespace_lease(
    tmp_path: Path, limit: str
) -> None:
    from molt.cache_eviction import _prune
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    leaf = _managed_backend_leaf(tmp_path, "recent")
    namespace = leaf.parent.parent
    leaf.touch()
    (namespace / "CACHEDIR.TAG").touch()
    options = dict(max_bytes=2**40, max_age_days=None, dry_run=False)
    assert _prune(tmp_path, environ={}, **options)["entries_removed"] == 0
    held = _try_acquire_file_lock(namespace / ".trim.lock", create=False)
    assert held is not None
    try:
        assert _prune(tmp_path, environ={limit: "0"}, **options)["entries_removed"] == 0
        assert leaf.exists()
    finally:
        _release_file_lock(held)
    assert _prune(tmp_path, environ={limit: "0"}, **options)["entries_removed"] == 1
    assert not leaf.exists()
    assert (namespace / ".trim.lock").is_file()


@pytest.mark.parametrize(
    "change", ["reader", "leaf", "poison", "tag", "functions", "namespace"]
)
def test_backend_retirement_revalidates_observed_owner_and_leaf(
    tmp_path: Path, change: str
) -> None:
    prune = _load_molt_cache_prune()
    root = tmp_path / "cache"
    leaf = _managed_backend_leaf(root, "old")
    (entry,) = prune._collect_entries(root)
    namespace = leaf.parent.parent
    if change == "reader":
        (namespace / "CACHEDIR.TAG").touch()
    elif change == "leaf":
        leaf.rename(leaf.with_suffix(".saved"))
        leaf.write_bytes(b"new generation")
    elif change == "poison":
        leaf.with_suffix(".poison").touch()
    elif change == "tag":
        (namespace / "CACHEDIR.TAG").replace(namespace / "saved.tag")
        (namespace / "CACHEDIR.TAG").symlink_to(namespace / "saved.tag")
    else:
        directory = leaf.parent if change == "functions" else namespace
        moved = tmp_path / "operator-directory"
        directory.rename(moved)
        directory.symlink_to(moved, target_is_directory=True)
    assert prune._remove_entry(entry, dry_run=False) == "busy"
    assert leaf.is_file()


def test_pruner_selects_completed_backend_files_and_preserves_mutable_namespaces(
    tmp_path,
):
    from molt.default_paths import backend_cache_artifact_filename
    from molt.file_publication import staged_file_path

    cache = tmp_path / "cache"
    cache.mkdir()
    completed = cache / backend_cache_artifact_filename(
        "a" * 64 + "|artifact:" + "b" * 64, ".a"
    )
    completed.write_bytes(b"completed immutable archive")
    stage = staged_file_path(completed, purpose="backend-cache")
    stage.write_bytes(b"live unpublished archive")
    protected = [stage]
    for namespace in ("runtime_wasm_generations", "vendor", "f" * 64):
        payload = cache / namespace / "live-stage"
        payload.parent.mkdir()
        payload.write_bytes(b"producer-owned state")
        protected.append(payload)
    before = {path: (path.stat().st_ino, path.read_bytes()) for path in protected}
    result = _load_molt_cache_prune()._prune(
        cache, max_bytes=0, max_age_days=0, dry_run=False
    )
    assert result["entries_removed"] == 1
    assert not completed.exists()
    assert {
        path: (path.stat().st_ino, path.read_bytes()) for path in protected
    } == before


def test_required_backend_output_survives_eviction_after_each_cache_publication(
    tmp_path, monkeypatch
):
    from molt.cli import backend_cache
    from molt.cli.backend_artifact_contract import (
        BackendArtifactContract,
        BackendArtifactKind,
    )

    contract = BackendArtifactContract(BackendArtifactKind.WASM_OBJECT)
    source = tmp_path / "private.wasm"
    # A valid WASM object with one custom section.
    payload = b"\0asm\x01\0\0\0\0\x02\x01a"
    source.write_bytes(payload)
    cache = tmp_path / "cache"
    module = backend_cache._backend_cache_artifact_path(
        cache, "a" * 64, stdlib_object_cache_key=None, artifact_contract=contract
    )
    function = backend_cache._backend_cache_artifact_path(
        cache, "b" * 64, stdlib_object_cache_key=None, artifact_contract=contract
    )
    real_publish = backend_cache._publish_immutable_backend_cache_artifact
    published = []

    def publish_then_evict(src, dst, **kwargs):
        identity = real_publish(src, dst, **kwargs)
        published.append(dst)
        result = _load_molt_cache_prune()._prune(
            cache, max_bytes=0, max_age_days=0, dry_run=False
        )
        assert result["entries_removed"] == 1
        assert not dst.exists()
        return identity

    monkeypatch.setattr(
        backend_cache, "_publish_immutable_backend_cache_artifact", publish_then_evict
    )
    output = tmp_path / "output.wasm"
    staged = backend_cache._stage_backend_output_and_caches(
        tmp_path,
        source,
        output,
        cache_path=module,
        cache_key="a" * 64,
        stdlib_object_cache_key=None,
        function_cache_path=function,
        warnings=[],
        output_already_synced=False,
        state_path=tmp_path / "state.json",
        artifact_contract=contract,
    )
    assert staged.error is None
    assert staged.emission_origin is None
    assert published == [module, function]
    assert output.read_bytes() == payload
    assert not source.exists()  # Producer cleanup happens only after both transfers.


def test_canonical_home_physical_target_remains_protected_when_selected_home_changes(
    tmp_path, monkeypatch
):
    from molt.default_paths import protected_cache_roots

    root = tmp_path / "cache"
    target = root / "module_lowering"
    target.mkdir(parents=True)
    (root / "home").symlink_to(target, target_is_directory=True)
    monkeypatch.setenv("MOLT_HOME", str(tmp_path / "different-home"))
    owned = target / "required.json"
    owned.write_bytes(b"required output")
    assert root / "module_lowering" in protected_cache_roots(root)
    _load_molt_cache_prune()._prune(root, max_bytes=0, max_age_days=0, dry_run=False)
    assert owned.read_bytes() == b"required output"
    # Removing canonical home protection exposes the same real eligible leaf.
    # This control prevents a non-eligible nested fixture from passing vacuously.
    (root / "home").unlink()
    _load_molt_cache_prune()._prune(root, max_bytes=0, max_age_days=0, dry_run=False)
    assert not owned.exists()


@pytest.mark.parametrize(
    "namespace,lock_stem",
    [
        ("shared-stdlib", "shared-stdlib"),
        ("native-stdlib-archives-v1", "native-stdlib-archive"),
    ],
)
def test_archive_families_share_the_producer_stripe(
    tmp_path: Path, namespace: str, lock_stem: str
) -> None:
    # The location rule for the linked archive has one authority, the backend's
    # validate_required_stdlib_output (shared_stdlib_cache/publish/paths.rs).
    from molt.default_paths import (
        stdlib_archive_cache_root,
        shared_stdlib_publish_lock_path,
    )

    root = tmp_path / "cache"
    source = root / namespace / ("a" * 64) / "stdlib.a"
    assert stdlib_archive_cache_root(source) == root
    assert (
        shared_stdlib_publish_lock_path(source)
        == root / "locks" / f"{lock_stem}.aa.lock"
    )


@pytest.mark.parametrize("hit_after_inventory", [False, True])
def test_real_cache_hit_survives_cold_entry_and_stale_eviction_inventory(
    tmp_path: Path, monkeypatch, hit_after_inventory: bool
) -> None:
    module = _load_molt_cache_prune()
    cache = tmp_path / "cache"
    hot, cold = _cache_entry(cache, "aa-hot"), _cache_entry(cache, "bb-cold")
    old = time.time() - 86400
    for index, entry in enumerate((hot, cold)):
        with _locked_wasm_link_cache_entry(entry):
            _publish_wasm_link_cache_entry(entry, WASM_BYTES)
        os.utime(entry.root, (old + index, old + index))
    content_before = {
        path: (path.read_bytes(), path.stat().st_mtime_ns, path.stat().st_ctime_ns)
        for path in (hot.artifact, hot.metadata)
    }
    inventory = module._collect_entries(cache)

    def hit():
        with _locked_wasm_link_cache_entry(hot):
            assert _read_wasm_link_cache_entry(hot).data == WASM_BYTES
        if not hit_after_inventory:
            refreshed = hot.root.stat().st_mtime_ns
            with _locked_wasm_link_cache_entry(hot):
                assert _read_wasm_link_cache_entry(hot).status == "hit"
            assert hot.root.stat().st_mtime_ns == refreshed, "no hot-read write churn"

    if hit_after_inventory:
        collect = module._collect_entries

        def stale_inventory(root, **kwargs):
            assert root == cache
            hit()
            return inventory

        monkeypatch.setattr(module, "_collect_entries", stale_inventory)
    else:
        hit()
    result = module._prune(
        cache,
        max_bytes=module._entry_size_bytes(hot.root),
        max_age_days=None,
        dry_run=False,
    )
    assert result["entries_removed"] == 1
    assert hot.artifact.read_bytes() == WASM_BYTES
    assert not cold.root.exists()
    assert result["bytes_remaining"] <= module._entry_size_bytes(hot.root)
    assert {
        path: (path.read_bytes(), path.stat().st_mtime_ns, path.stat().st_ctime_ns)
        for path in content_before
    } == content_before
    if hit_after_inventory:
        monkeypatch.setattr(module, "_collect_entries", collect)


def test_corrupt_cache_read_does_not_refresh_eviction_owner(tmp_path: Path) -> None:
    module = _load_molt_cache_prune()
    cache = tmp_path / "cache"
    entry = _cache_entry(cache, "bad")
    with _locked_wasm_link_cache_entry(entry):
        _publish_wasm_link_cache_entry(entry, WASM_BYTES)
    entry.artifact.write_bytes(WASM_BYTES + b"corruption")
    old = time.time() - 86400
    os.utime(entry.root, (old, old))
    before = entry.root.stat().st_mtime_ns
    with _locked_wasm_link_cache_entry(entry):
        assert _read_wasm_link_cache_entry(entry).status == "corrupt"
    assert entry.root.stat().st_mtime_ns == before
    result = module._prune(cache, max_bytes=0, max_age_days=None, dry_run=False)
    assert result["entries_removed"] == 1


def test_lockless_hit_never_refreshes_a_replaced_or_busy_entry(tmp_path: Path) -> None:
    from molt.file_locks import _acquire_file_lock, _release_file_lock

    module = _load_molt_cache_prune()
    cache = tmp_path / "cache"
    path = cache / "module_lowering" / "entry.json"
    path.parent.mkdir(parents=True)
    old = time.time() - 86400
    path.write_bytes(b"first")
    os.utime(path, (old, old))
    observed = path.stat()
    replacement = path.with_suffix(".tmp")
    replacement.write_bytes(b"replacement")
    os.utime(replacement, (old, old))
    replacement.replace(path)
    module.refresh_cache_entry_recency(path, cache_root=cache, observed=observed)
    assert path.stat().st_mtime == pytest.approx(old)
    observed = path.stat()
    lock = _acquire_file_lock(
        cache / "locks" / "prune.lock", timeout_s=1, timeout_message="test lock"
    )
    try:
        module.refresh_cache_entry_recency(path, cache_root=cache, observed=observed)
        assert path.stat().st_mtime_ns == observed.st_mtime_ns
    finally:
        _release_file_lock(lock)
    module.refresh_cache_entry_recency(path, cache_root=cache, observed=observed)
    assert path.stat().st_mtime_ns > observed.st_mtime_ns
    assert path.read_bytes() == b"replacement"


@pytest.mark.parametrize("directory", [False, True])
def test_recency_updates_only_admitted_entry_timestamp(
    tmp_path: Path, directory: bool
) -> None:
    module = _load_molt_cache_prune()
    cache = tmp_path / "cache"
    path = cache / "module_lowering" / "entry"
    path.parent.mkdir(parents=True)
    if directory:
        path.mkdir()
        payload = path / "payload"
    else:
        payload = path
    payload.write_bytes(b"preserve contents")
    old = time.time_ns() - 86400 * 1_000_000_000
    os.utime(path, ns=(old, old))
    observed = path.lstat()
    payload_before = payload.stat()
    module.refresh_cache_entry_recency(path, cache_root=cache, observed=observed)
    assert path.stat().st_mtime_ns > observed.st_mtime_ns
    assert path.stat().st_atime_ns == observed.st_atime_ns
    assert payload.read_bytes() == b"preserve contents"
    if directory:
        assert payload.stat().st_mtime_ns == payload_before.st_mtime_ns


@pytest.mark.skipif(
    os.name == "nt", reason="Windows pins replacement by handle sharing"
)
def test_recency_update_pins_generation_across_path_replacement(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module = _load_molt_cache_prune()
    cache = tmp_path / "cache"
    path = cache / "module_lowering" / "entry"
    path.parent.mkdir(parents=True)
    path.write_bytes(b"admitted")
    replacement = path.with_suffix(".replacement")
    replacement.write_bytes(b"replacement")
    old = time.time_ns() - 86400 * 1_000_000_000
    os.utime(path, ns=(old, old))
    os.utime(replacement, ns=(old, old))
    observed = path.stat()
    replacement_before = replacement.stat()
    native_utime = os.utime

    def replace_before_timestamp(target, *args, **kwargs):
        replacement.replace(path)
        return native_utime(target, *args, **kwargs)

    install_module_view(monkeypatch, "os", os, module, utime=replace_before_timestamp)
    module.refresh_cache_entry_recency(path, cache_root=cache, observed=observed)
    assert path.read_bytes() == b"replacement"
    assert path.stat().st_mtime_ns == replacement_before.st_mtime_ns


@pytest.mark.skipif(os.name != "nt", reason="Windows directory reparse-point boundary")
def test_recency_never_refreshes_a_junction_target(tmp_path: Path) -> None:
    from tests.process_guard_common import run_guarded_test_process

    module = _load_molt_cache_prune()
    cache = tmp_path / "cache"
    cache.mkdir()
    outside = tmp_path / "outside"
    outside.mkdir()
    path = cache / "junction"
    run_guarded_test_process(
        ["cmd", "/c", "mklink", "/J", str(path), str(outside)],
        prefix="MOLT_PYTEST",
        check=True,
        capture_output=True,
    )
    old = time.time_ns() - 86400 * 1_000_000_000
    os.utime(outside, ns=(old, old))
    before = outside.stat()
    # Even a stale caller observation of the previous direct directory cannot
    # turn the no-follow handle into authority over the junction's target.
    module.refresh_cache_entry_recency(path, observed=before)
    assert outside.stat().st_mtime_ns == before.st_mtime_ns


def test_global_budget_combines_all_source_record_kinds_and_file_entries(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.cli import source_record_store as records

    module = _load_molt_cache_prune()
    cache = tmp_path / "cache"
    store = records.source_record_store(cache)
    clock = [100 * 86400 * 1_000_000_000]
    install_module_view(monkeypatch, "time", time, records, time_ns=lambda: clock[0])
    rows: tuple[tuple[records.RecordKind, str, int], ...] = (
        ("intrinsic-facts", "first", 40),
        ("module-lowering", "first", 30),
        ("intrinsic-facts", "second", 20),
        ("module-lowering", "second", 10),
    )
    for kind, key, size in rows:
        assert store.put(kind, key, b"x" * size, generation="g")
        clock[0] += 1_000_000_000
    entry = _cache_entry(cache, "old-file")
    with _locked_wasm_link_cache_entry(entry):
        _publish_wasm_link_cache_entry(entry, WASM_BYTES)
    file_time = 99 * 86400
    os.utime(entry.root, (file_time, file_time))
    physical_file_bytes = sum(
        path.stat().st_size for path in entry.root.rglob("*") if path.is_file()
    )
    database_identity = store.path.stat().st_ino

    result = module._prune(cache, max_bytes=60, max_age_days=None, dry_run=False)

    assert result["entries_before"] == 5
    assert result["entries_removed"] == 2
    assert result["entries_failed"] == 0
    assert result["bytes_before"] == physical_file_bytes + 100
    assert result["bytes_remaining"] == 60
    assert result["bytes_removed"] == physical_file_bytes + 40
    assert result["source_records_before"] == 4
    assert result["source_records_removed"] == 1
    assert result["source_record_payload_bytes_removed"] == 40
    assert result["source_record_physical_before"] is not None
    assert result["source_record_physical_after"] is not None
    assert not result["source_record_maintenance_failed"]
    assert store.path.stat().st_ino == database_identity
    assert not entry.root.exists()
    for kind, key, _size in rows:
        observed = store.get(kind, key, generation="g", max_bytes=None)
        assert (observed is None) == ((kind, key) == ("intrinsic-facts", "first"))


def test_source_record_dry_run_and_age_policy_preserve_database_owner(
    tmp_path: Path,
) -> None:
    import sqlite3
    from molt.cli import source_record_store as records

    cache = tmp_path / "cache"
    store = records.source_record_store(cache)
    assert store.put("module-lowering", "old", b"payload", generation="g")
    with sqlite3.connect(store.path) as connection:
        connection.execute(
            "UPDATE recency SET used_ns = ?",
            (time.time_ns() - 2 * 86400 * 1_000_000_000,),
        )
        before = connection.execute("SELECT * FROM records").fetchall()
    identity = store.path.stat().st_ino
    dry = _load_molt_cache_prune()._prune(
        cache, max_bytes=None, max_age_days=1, dry_run=True
    )
    assert dry["source_records_removed"] == 1
    with sqlite3.connect(store.path) as connection:
        assert connection.execute("SELECT * FROM records").fetchall() == before
    actual = _load_molt_cache_prune()._prune(
        cache, max_bytes=None, max_age_days=1, dry_run=False
    )
    assert actual["source_records_removed"] == 1
    assert store.path.stat().st_ino == identity
    assert store.get("module-lowering", "old", generation="g", max_bytes=None) is None


@pytest.mark.parametrize("change", ["refresh", "replace"])
@pytest.mark.parametrize("future_timestamp", [False, True])
def test_source_record_prune_cannot_delete_a_changed_observation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, change: str, future_timestamp: bool
) -> None:
    from molt.cli import source_record_store as records

    cache = tmp_path / "cache"
    store = records.source_record_store(cache)
    clock = [100 * 86400 * 1_000_000_000]
    install_module_view(monkeypatch, "time", time, records, time_ns=lambda: clock[0])
    assert store.put("module-lowering", "k", b"observed", generation="g")
    candidate = store.get("module-lowering", "k", generation="g", max_bytes=None)
    assert candidate is not None
    if future_timestamp:
        clock[0] += 100 * 86400 * 1_000_000_000
        assert store.put("intrinsic-facts", "future", b"future", generation="g")
        clock[0] -= 100 * 86400 * 1_000_000_000
    remove = records.SourceRecordMaintenance.remove
    injected = False

    def racing_remove(maintenance, observed):
        nonlocal injected
        if not any(row.key == "k" for row in observed):
            return remove(maintenance, observed)
        assert not injected, "a refreshed/replaced row must not reenter the sweep"
        injected = True
        clock[0] += 301 * 1_000_000_000
        if change == "refresh":
            assert candidate.refresh()
            assert store.save_renewals() == 1
        else:
            assert store.put("module-lowering", "k", b"replacement", generation="g")
        return remove(maintenance, observed)

    monkeypatch.setattr(records.SourceRecordMaintenance, "remove", racing_remove)
    result = _load_molt_cache_prune()._prune(
        cache, max_bytes=0, max_age_days=None, dry_run=False
    )
    assert result["source_records_removed"] == int(future_timestamp)
    assert result["entries_busy"] == 1
    assert result["entries_failed"] == 0
    remaining = store.get("module-lowering", "k", generation="g", max_bytes=None)
    assert remaining is not None
    assert remaining.payload == (b"replacement" if change == "replace" else b"observed")


def test_corrupt_source_database_is_reported_and_never_unlinked(tmp_path: Path) -> None:
    from molt.cli import source_record_store as records

    root = tmp_path / "cache"
    database = root / records.STORE_RELATIVE_PATH
    database.parent.mkdir(parents=True)
    database.write_bytes(b"corrupt optional records")
    before = (database.stat().st_ino, database.read_bytes())
    result = _load_molt_cache_prune()._prune(
        root, max_bytes=0, max_age_days=0, dry_run=False
    )
    assert result["source_record_maintenance_failed"]
    assert result["entries_failed"] == 1
    assert result["entries_removed"] == 0
    assert (database.stat().st_ino, database.read_bytes()) == before


def test_source_record_busy_initialization_is_reported_separately(
    tmp_path: Path,
) -> None:
    import sqlite3
    from molt.cli.source_record_store import STORE_RELATIVE_PATH
    from molt.default_paths import SHARED_SOURCE_RECORDS_DIRECTORY

    cache = tmp_path / "cache"
    record_root = cache / SHARED_SOURCE_RECORDS_DIRECTORY
    record_root.mkdir(parents=True)
    database = cache / STORE_RELATIVE_PATH
    database.parent.mkdir(parents=True, exist_ok=True)
    connection = sqlite3.connect(database, isolation_level=None)
    try:
        # A store file awaiting initialization. A peer writer owns its
        # transaction; the nonwaiting pruner must defer it.
        connection.execute("CREATE TABLE sentinel(value BLOB)")
        identity = database.stat().st_ino
        connection.execute("BEGIN IMMEDIATE")
        result = _load_molt_cache_prune()._prune(
            cache, max_bytes=0, max_age_days=None, dry_run=False
        )
        assert result["source_record_maintenance_busy"] is True
        assert result["source_record_maintenance_failed"] is False
        assert result["entries_failed"] == result["entries_removed"] == 0
        assert database.stat().st_ino == identity
        connection.execute("COMMIT")
        completed = _load_molt_cache_prune()._prune(
            cache, max_bytes=0, max_age_days=None, dry_run=False
        )
        assert completed["source_record_maintenance_busy"] is False
        assert completed["entries_failed"] == 0
        assert database.stat().st_ino == identity
        assert connection.execute("PRAGMA user_version").fetchone() != (0,)
    finally:
        connection.close()


def test_dry_run_reports_an_unmigrated_store_without_failing(tmp_path: Path) -> None:
    # A dry run opens the store without initializing it, so an uninitialized
    # store is one to report, not a failed entry. The writing sweep
    # initializes it.
    import sqlite3
    from molt.cli.source_record_store import STORE_RELATIVE_PATH, source_record_store
    from molt.file_locks import _try_acquire_file_lock, _release_file_lock
    from molt.default_paths import SHARED_SOURCE_RECORDS_DIRECTORY

    cache = tmp_path / "cache"
    record_root = cache / SHARED_SOURCE_RECORDS_DIRECTORY
    record_root.mkdir(parents=True)
    (cache / STORE_RELATIVE_PATH).parent.mkdir(parents=True, exist_ok=True)
    lease = _try_acquire_file_lock(
        source_record_store(cache).lifetime_lock, shared=True
    )
    assert lease is not None
    connection = sqlite3.connect(cache / STORE_RELATIVE_PATH, isolation_level=None)
    try:
        connection.execute("CREATE TABLE sentinel(value BLOB)")
    finally:
        connection.close()
        _release_file_lock(lease)
    module = _load_molt_cache_prune()

    dry = module._prune(cache, max_bytes=0, max_age_days=None, dry_run=True)
    assert dry["source_record_store_unmigrated"] is True
    assert dry["source_record_maintenance_failed"] is False
    assert dry["entries_failed"] == 0
    assert "source_records.unmigrated=True" in module.prune_report_lines(
        cache, dry, max_gb=0, max_age_days=30, dry_run=True
    )

    swept = module._prune(cache, max_bytes=0, max_age_days=None, dry_run=False)
    assert swept["source_record_store_unmigrated"] is False
    assert swept["entries_failed"] == 0


def _source_namespace_peer(cache_text, namespace, channel):
    import sqlite3
    from molt.cli import source_record_store as records
    from molt.default_paths import shared_cache_lock_path
    from molt.file_locks import _try_acquire_file_lock, _release_file_lock

    cache = Path(cache_text)
    directory = cache / records.SHARED_SOURCE_RECORDS_DIRECTORY / namespace
    lock = shared_cache_lock_path(cache, f"source-records.{namespace}")
    lifetime = _try_acquire_file_lock(lock, shared=True)
    assert lifetime is not None
    directory.mkdir(parents=True)
    database = sqlite3.connect(directory / "records.sqlite", isolation_level=None)
    try:
        database.execute("PRAGMA journal_mode=WAL")
        database.execute("CREATE TABLE witness(value TEXT)")
        database.execute("INSERT INTO witness VALUES('before')")
        channel.send("ready")
        assert channel.recv() == "write"
        database.execute("INSERT INTO witness VALUES('after')")
        channel.send(
            (
                database.execute("SELECT value FROM witness").fetchall(),
                database.execute("PRAGMA integrity_check").fetchone(),
            )
        )
        assert channel.recv() == "close"
    finally:
        database.close()
        _release_file_lock(lifetime)
        channel.close()


@pytest.mark.parametrize("namespace", ["v2", "0" * 16])
def test_source_namespace_retirement_waits_for_real_peer_and_preserves_other_versions(
    tmp_path,
    namespace,
):
    import multiprocessing
    import sqlite3
    from molt.cli import source_record_store as records
    from molt.default_paths import shared_cache_lock_path

    cache = tmp_path / "cache"
    root = cache / records.SHARED_SOURCE_RECORDS_DIRECTORY
    root.mkdir(parents=True)
    future = root / "v4"
    future.mkdir()
    (future / "records.sqlite").write_bytes(b"future schema")
    legacy = root / "source_records.sqlite"
    peer = sqlite3.connect(legacy, isolation_level=None)
    peer.execute("PRAGMA journal_mode=WAL")
    peer.execute("CREATE TABLE witness(value TEXT)")
    peer.execute("INSERT INTO witness VALUES('legacy')")
    legacy_lock = root / "source_records.sqlite.initialize.lock"
    legacy_lock.write_bytes(b"legacy control")
    flat_digest = root / ("source_records." + "f" * 16 + ".sqlite")
    flat_digest.write_bytes(b"unqualified legacy digest database")
    legacy_files = {str(path) for path in root.iterdir() if path.is_file()}
    ctx = multiprocessing.get_context("spawn")
    parent, channel = ctx.Pipe()
    child = ctx.Process(
        target=_source_namespace_peer, args=(str(cache), namespace, channel)
    )
    child.start()
    channel.close()
    directory = root / namespace
    lock = shared_cache_lock_path(cache, f"source-records.{namespace}")
    module = _load_molt_cache_prune()
    try:
        assert parent.poll(30) and parent.recv() == "ready"
        observed = {p.name: p.stat().st_ino for p in directory.iterdir()}
        busy = module._prune(cache, max_bytes=0, max_age_days=None, dry_run=False)
        assert busy["entries_busy"] == 1 and busy["entries_removed"] == 0
        assert {p.name: p.stat().st_ino for p in directory.iterdir()} == observed
        assert set(busy["legacy_source_record_state"]) == legacy_files
        parent.send("write")
        assert parent.poll(30)
        assert parent.recv() == ([("before",), ("after",)], ("ok",))
        parent.send("close")
        child.join(30)
        assert child.exitcode == 0
        retired = module._prune(cache, max_bytes=0, max_age_days=None, dry_run=False)
        assert retired["entries_removed"] == 1 and retired["entries_failed"] == 0
        assert not directory.exists() and lock.exists()
        assert not lock.is_relative_to(root), (
            "lifetime control survives payload retirement"
        )
        assert (future / "records.sqlite").read_bytes() == b"future schema"
        assert all(Path(path).exists() for path in legacy_files)
        assert peer.execute("SELECT value FROM witness").fetchall() == [("legacy",)]
        assert peer.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        # The already-deployed v2 collector only recognizes flat regular files;
        # it cannot mistake any version namespace directory for a database.
        import re

        old_flat = re.compile(
            r"source_records(?:\.v[0-9]+)?\.sqlite(?:-wal|-shm|\.initialize\.lock)?"
        )
        assert not any(
            old_flat.fullmatch(path.name) for path in root.iterdir() if path.is_dir()
        )
    finally:
        parent.close()
        peer.close()
        close_owned_multiprocessing_child(child)


def test_source_namespace_reclamation_failure_cannot_mix_wal_generations(
    tmp_path, monkeypatch
):
    import sqlite3
    from molt.cli import source_record_store as records
    from molt import file_publication as publication
    from molt.file_locks import _try_acquire_file_lock, _release_file_lock

    cache = tmp_path / "cache"
    root, lock = records.source_record_namespace_paths(cache, "v2")
    root.mkdir(parents=True)
    with sqlite3.connect(root / "records.sqlite") as old:
        old.execute("CREATE TABLE witness(value TEXT)")
        old.execute("INSERT INTO witness VALUES('old')")
    # An interrupted physical reclamation after the live name was retired.
    real_delete = publication.delete_path

    def partial_delete(
        path: Path, *, owning_root: Path | None = None
    ) -> tuple[bool, str]:
        (path / "records.sqlite").unlink()
        (path / "records.sqlite-wal").write_bytes(b"old incomplete WAL")
        return False, "fixture sharing violation"

    monkeypatch.setattr(publication, "delete_path", partial_delete)
    module = _load_molt_cache_prune()
    first = module._prune(cache, max_bytes=0, max_age_days=None, dry_run=False)
    assert first["entries_failed"] == 1 and not root.exists()
    residue = [
        p for p in root.parent.iterdir() if p.name.startswith(".molt-retired-v2-")
    ]
    assert len(residue) == 1
    lease = _try_acquire_file_lock(lock, shared=True)
    assert lease is not None
    root.mkdir()
    fresh = sqlite3.connect(root / "records.sqlite", isolation_level=None)
    try:
        fresh.execute("PRAGMA journal_mode=WAL")
        fresh.execute("CREATE TABLE witness(value TEXT)")
        fresh.execute("INSERT INTO witness VALUES('new')")
        monkeypatch.setattr(publication, "delete_path", real_delete)
        second = module._prune(cache, max_bytes=0, max_age_days=None, dry_run=False)
        assert second["entries_busy"] == 1 and second["entries_failed"] == 0
        assert not any(p.exists() for p in residue)
        assert fresh.execute("SELECT value FROM witness").fetchall() == [("new",)]
        assert fresh.execute("PRAGMA integrity_check").fetchone() == ("ok",)
    finally:
        fresh.close()
        _release_file_lock(lease)


def test_row_batches_commit_before_interleaved_file_eviction(tmp_path, monkeypatch):
    import sqlite3
    from contextlib import closing
    from molt.cli import source_record_store as records

    cache = tmp_path / "cache"
    store = records.source_record_store(cache)
    for key in ("first", "second", "third"):
        assert store.put("module-lowering", key, key.encode(), generation="g")
    peer = sqlite3.connect(store.path, isolation_level=None)
    try:
        for key, stamp in (("first", 10), ("second", 30), ("third", 50)):
            peer.execute(
                "UPDATE recency SET used_ns=? WHERE key=?", (stamp * 10**9, key)
            )
        entry = _cache_entry(cache, "middle-file")
        with _locked_wasm_link_cache_entry(entry):
            _publish_wasm_link_cache_entry(entry, WASM_BYTES)
        os.utime(entry.root, (20, 20))
        module = _load_molt_cache_prune()
        remove_file = module._remove_entry
        observed = []

        def observe_file(candidate, dry_run, *, retirement_prepared=False):
            assert candidate.path == entry.root
            # This real competing writer must acquire immediately. The earlier
            # row is committed and later rows have not been reordered past us.
            peer.execute("BEGIN IMMEDIATE")
            try:
                remaining = peer.execute(
                    "SELECT key FROM records ORDER BY key"
                ).fetchall()
                assert remaining == [("second",), ("third",)]
                observed.append(remaining)
            finally:
                peer.execute("ROLLBACK")
            # The sweep is paused in unrelated file work. Its source-record
            # reader must not pin the committed row deletion in the WAL.
            with closing(peer.execute("PRAGMA wal_checkpoint(TRUNCATE)")) as cursor:
                assert cursor.fetchone() == (0, 0, 0)
            return remove_file(
                candidate, dry_run, retirement_prepared=retirement_prepared
            )

        monkeypatch.setattr(module, "_remove_entry", observe_file)
        result = module._prune(cache, max_bytes=None, max_age_days=0, dry_run=False)
        assert result["entries_removed"] == 4 and result["entries_failed"] == 0
        assert result["source_records_removed"] == 3
        assert len(observed) == 1 and not entry.root.exists()
        assert peer.execute("SELECT key FROM records").fetchall() == []
    finally:
        peer.close()


def test_later_zero_delete_sweep_continues_bounded_physical_reclamation(tmp_path):
    import sqlite3
    from molt.cli import source_record_store as records

    cache = tmp_path / "cache"
    store = records.source_record_store(cache)
    for index in range(256):
        assert store.put("module-lowering", str(index), b"x" * 8192, generation="g")
    peer = sqlite3.connect(store.path)
    try:

        def pages():
            cursor = peer.execute("PRAGMA page_count")
            try:
                return cursor.fetchone()[0]
            finally:
                cursor.close()

        before = pages()
        first = _load_molt_cache_prune()._prune(
            cache, max_bytes=0, max_age_days=None, dry_run=False
        )
        middle = pages()
        assert first["source_records_removed"] == 256 and first["entries_failed"] == 0
        assert 0 < before - middle <= 256
        second = _load_molt_cache_prune()._prune(
            cache, max_bytes=0, max_age_days=None, dry_run=False
        )
        after = pages()
        assert second["source_records_removed"] == 0 and second["entries_failed"] == 0
        assert 0 < middle - after <= 256
        assert peer.execute("SELECT count(*) FROM records").fetchone() == (0,)
    finally:
        peer.close()


def test_global_row_budget_replaces_generation_count_retirement(tmp_path, monkeypatch):
    import sqlite3
    from contextlib import closing
    from molt.cli import source_record_store as records

    cache = tmp_path / "cache"
    store = records.source_record_store(cache)
    clock = [100 * 86400 * 1_000_000_000]
    install_module_view(monkeypatch, "time", time, records, time_ns=lambda: clock[0])
    kinds = ("intrinsic-facts", "module-lowering")
    for index in range(8):
        assert store.put(
            kinds[index % len(kinds)], str(index), b"x" * 100, generation=f"g{index}"
        )
        clock[0] += 2 * 3600 * 1_000_000_000
    refreshed = store.get("intrinsic-facts", "0", generation="g0", max_bytes=None)
    assert refreshed is not None and refreshed.refresh()
    assert store.save_renewals() == 1
    module = _load_molt_cache_prune()
    result = module._prune(cache, max_bytes=400, max_age_days=None, dry_run=False)
    assert result["source_records_before"] == 8
    assert result["source_records_removed"] == 4
    assert result["bytes_remaining"] == 400
    assert result["entries_failed"] == 0
    with closing(sqlite3.connect(store.path)) as peer:
        assert {row[0] for row in peer.execute("SELECT key FROM records")} == {
            "0",
            "5",
            "6",
            "7",
        }


def test_malformed_source_retirement_preserves_evidence_and_continues_sweep(tmp_path):
    from molt.cli import source_record_store as records

    cache = tmp_path / "cache"
    namespace, _ = records.source_record_namespace_paths(cache, "v2")
    namespace.mkdir(parents=True)
    (namespace / "records.sqlite").write_bytes(b"idle older namespace")
    prefix = hashlib.sha256(records.SOURCE_RECORD_RETIREMENT_SCOPE.encode()).hexdigest()
    malformed = namespace.parent / f".molt-retired-v2-{prefix}-junk"
    malformed.write_bytes(b"unqualified retirement evidence")
    artifact = cache / f"{_cache_key('program')}.artifact-{_cache_key('contract')}.o"
    artifact.write_bytes(b"unrelated evictable object")
    result = _load_molt_cache_prune()._prune(
        cache, max_bytes=0, max_age_days=None, dry_run=False
    )
    assert result["status"] == "completed" and result["entries_failed"] > 0
    assert result["source_record_maintenance_failed"] is True
    assert malformed.read_bytes() == b"unqualified retirement evidence"
    assert (namespace / "records.sqlite").read_bytes() == b"idle older namespace"
    assert not artifact.exists(), "one refused retirement cannot abandon unrelated work"


@pytest.mark.parametrize("state", ["paired", "orphan", "orphan-replaced"])
def test_backend_origin_receipt_shares_publication_eviction_lifetime(tmp_path, state):
    from molt.default_paths import (
        backend_cache_publication_lock_name,
        backend_cache_sync_receipt_path,
    )
    from molt.file_locks import _shared_cache_lock

    module = _load_molt_cache_prune()
    root = tmp_path / "cache"
    root.mkdir()
    artifact = root / ("a" * 64 + ".artifact-" + "b" * 64 + ".o")
    receipt = backend_cache_sync_receipt_path(artifact)
    receipt.write_bytes(b"original receipt")
    foreign = [
        artifact.with_name(artifact.name + suffix)
        for suffix in (".sync.json", ".sync.v4.json")
    ]
    for path in foreign:
        path.write_bytes(b"foreign receipt")
    if state == "paired":
        artifact.write_bytes(b"original object")
    entries = module._collect_entries(root)
    assert all(entry.path not in foreign for entry in entries)
    selected = [entry for entry in entries if entry.path in (artifact, receipt)]
    assert len(selected) == 1
    entry = selected[0]
    assert entry.size_bytes == len(b"original receipt") + (
        len(b"original object") if state == "paired" else 0
    )
    with _shared_cache_lock(
        backend_cache_publication_lock_name(artifact), cache_root=root
    ):
        assert module._remove_entry(entry, False) == "busy"
        assert receipt.exists()
    if state == "orphan-replaced":
        artifact.write_bytes(b"new generation")
        assert module._remove_entry(entry, False) == "busy"
        assert artifact.read_bytes() == b"new generation"
        assert receipt.read_bytes() == b"original receipt"
    else:
        assert module._remove_entry(entry, False) == "removed"
        assert not artifact.exists()
        assert not receipt.exists()
    assert all(path.read_bytes() == b"foreign receipt" for path in foreign)


def test_build_roots_live_in_the_cache_budget_and_a_claimed_root_stays(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A default build root is one cache entry, held by its build's lock."""
    from molt.cli import build_output_layout as layout
    from molt.default_paths import build_artifacts_entry

    module = _load_molt_cache_prune()
    cache_root = tmp_path / "cache"
    monkeypatch.setenv("MOLT_CACHE", str(cache_root))
    layout._default_build_base_cached.cache_clear()
    project = tmp_path / "project"
    project.mkdir()
    old = time.time() - 40 * 86400

    def age(root: Path) -> None:
        for path in (*root.rglob("*"), root):
            os.utime(path, (old, old))

    with layout.build_scope():
        held, _, _ = layout._resolve_output_roots(
            project, None, "held.py", identity="a" * 16
        )
        (held / "app.o").write_bytes(b"object")
        idle_root, idle_lock = build_artifacts_entry(cache_root, "idle.py-" + "b" * 16)
        idle_root.mkdir()
        (idle_root / "app.o").write_bytes(b"object")
        idle_lock.touch()
        # Not a build root name: no protocol owns it, so it is never evicted.
        stray = cache_root / "build" / "unrelated"
        stray.mkdir()
        for root in (held, idle_root, stray):
            age(root)

        assert held == build_artifacts_entry(cache_root, "held.py-" + "a" * 16)[0]
        summary = module._prune(
            cache_root, max_bytes=None, max_age_days=30, dry_run=False
        )
        # Two roots are entries; their lock files and the stray name are not.
        assert summary["entries_before"] == 2
        assert summary["entries_removed"] == 1 and summary["entries_busy"] == 1
        assert not idle_root.exists() and idle_lock.exists()
        assert (held / "app.o").read_bytes() == b"object"
        assert stray.is_dir()

    # Released, the stale root goes with the same budget.
    age(held)
    summary = module._prune(cache_root, max_bytes=None, max_age_days=30, dry_run=False)
    assert summary["entries_removed"] == 1 and not held.exists()
    layout._default_build_base_cached.cache_clear()


def test_a_build_claim_renews_its_root_and_recreates_an_evicted_one(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.cli import build_output_layout as layout

    monkeypatch.setenv("MOLT_CACHE", str(tmp_path / "cache"))
    layout._default_build_base_cached.cache_clear()
    old = time.time() - 40 * 86400
    with layout.build_scope():
        root, _, _ = layout._resolve_output_roots(
            tmp_path, None, "main.py", identity="c" * 16
        )
    os.utime(root, (old, old))
    with layout.build_scope():
        assert (
            layout._resolve_output_roots(tmp_path, None, "main.py", identity="c" * 16)[
                0
            ]
            == root
        )
        # The claim is a use: the age budget measures from it.
        assert time.time() - root.stat().st_mtime < 3600
    shutil.rmtree(root)
    with layout.build_scope():
        layout._resolve_output_roots(tmp_path, None, "main.py", identity="c" * 16)
        assert root.is_dir()
    layout._default_build_base_cached.cache_clear()
