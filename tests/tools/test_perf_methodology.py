"""The perf methodology lock: its content, its import boundary, its decisions."""

from __future__ import annotations

import shutil
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
for _root in (REPO_ROOT / "tools", REPO_ROOT / "src"):
    if str(_root) not in sys.path:
        sys.path.insert(0, str(_root))

from tools import perf_methodology as pm  # noqa: E402
from molt.cli.python_import_resolution import (  # noqa: E402
    LocalPythonModuleResolver,
    PythonImportPolicy,
    local_import_targets,
)


def _direct_local_imports(path: Path) -> set[str]:
    resolver = LocalPythonModuleResolver(
        (REPO_ROOT / "tools", REPO_ROOT / "src", REPO_ROOT),
        source_roots=(REPO_ROOT / "tools", REPO_ROOT / "src", REPO_ROOT / "bench"),
    )
    policy = PythonImportPolicy(
        module_level_only=False,
        include_parent_packages=False,
        fail_on_nonliteral_dynamic_import=True,
        purpose="source_dependency",
    )
    imported: set[str] = set()
    for module in local_import_targets(path, resolver, policy):
        source = resolver.source_for_module(module)
        if source is not None:
            imported.add(source.relative_to(REPO_ROOT).as_posix())
    return imported


def test_methodology_imports_only_methodology_or_declared_mechanics() -> None:
    methodology = pm.load()
    declared = set(methodology.paths) | set(methodology.mechanics)
    undecided = {
        path: sorted(_direct_local_imports(REPO_ROOT / path) - declared)
        for path in methodology.paths
        if path.endswith(".py")
    }
    assert not {path: rest for path, rest in undecided.items() if rest}, (
        "declare each import in config/perf_methodology.toml as methodology "
        "(it can move a number or a verdict) or mechanics (with the reason it "
        "cannot)"
    )


def test_every_declared_path_exists_and_every_mechanics_entry_is_used() -> None:
    methodology = pm.load()
    for path in (*methodology.paths, *methodology.mechanics):
        assert (REPO_ROOT / path).is_file(), path
    imported = set().union(
        *(
            _direct_local_imports(REPO_ROOT / path)
            for path in methodology.paths
            if path.endswith(".py")
        )
    )
    assert sorted(set(methodology.mechanics) - imported) == []


def test_content_digest_covers_every_methodology_byte(tmp_path: Path) -> None:
    methodology = pm.load()
    for path in methodology.paths:
        target = tmp_path / path
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(REPO_ROOT / path, target)
    original = pm.content_sha256(methodology, root=tmp_path)
    assert original == pm.content_sha256(methodology)
    changed = tmp_path / methodology.paths[0]
    changed.write_bytes(changed.read_bytes() + b"\n")
    assert pm.content_sha256(methodology, root=tmp_path) != original


def test_bump_and_relock_rewrite_only_the_lock(tmp_path: Path) -> None:
    authority = tmp_path / "perf_methodology.toml"
    shutil.copyfile(pm.AUTHORITY, authority)
    before = pm.load(authority)
    original = authority.read_text(encoding="utf-8")
    digest = "e" * 64
    pm.publish_lock(authority, original, version=before.version + 1, digest=digest)
    assert authority.read_text(encoding="utf-8") == original.replace(
        f"\nversion = {before.version}\n", f"\nversion = {before.version + 1}\n"
    ).replace(
        f'content_sha256 = "{before.locked_sha256}"',
        f'content_sha256 = "{digest}"',
    )
    after = pm.load(authority)
    assert (after.version, after.locked_sha256) == (before.version + 1, "e" * 64)
    assert (after.paths, dict(after.mechanics)) == (
        before.paths,
        dict(before.mechanics),
    )


def test_only_lock_fields_change_without_editing_measurement_scope() -> None:
    text = pm.AUTHORITY.read_text(encoding="utf-8")
    baseline = pm.load()
    updated = pm.render_lock(text, version=baseline.version + 1, digest="1" * 64)
    assert pm.only_lock_fields_changed(text, updated)
    assert not pm.only_lock_fields_changed(updated, text)
    assert not pm.only_lock_fields_changed(text, "[incomplete")
    authored_change = (
        updated + '\n[[methodology]]\npath = "tools/gate_yield.py"\nrole = "test"\n'
    )
    assert not pm.only_lock_fields_changed(text, authored_change)


def test_comparison_verdict_authorities_are_governed_not_unlocked_mechanics() -> None:
    methodology = pm.load()
    owners = {
        "tools/batch_compile_client.py",
        "tools/harness_memory_guard.py",
        "tools/memory_guard.py",
        "tools/memory_guard_core/harness_outcomes.py",
        "tools/memory_guard_core/memory_limits.py",
        "tools/process_sentinel.py",
        "src/molt/process_model.py",
        "tools/bench_evidence.py",
        "tools/bench_reporting.py",
        "tools/bench_diff.py",
        "tools/bench_dashboard.py",
        "tools/perf_instructions.py",
        "bench/harness.py",
        "src/molt/compilation_target.py",
        "src/molt/native_target.py",
        "src/molt/native_target_shape.py",
        "src/molt/llvm_linker_roles.py",
    }
    assert owners <= set(methodology.paths)
    assert not owners & set(methodology.mechanics)
