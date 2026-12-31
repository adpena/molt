from __future__ import annotations

import errno
import hashlib
import importlib.machinery
import importlib.util
import json
import multiprocessing
import os
import py_compile
import shutil
import stat
import subprocess
import sys
import tempfile
import time
from collections.abc import Callable, Iterator
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path
from types import ModuleType
from typing import TYPE_CHECKING

import pytest

from molt import build_record, input_report
from molt.build_output_selection import BuildOutputSelection
from molt.input_report import BuildOutputRole
from molt.process_birth import current_process_started_ns
from tests.build_record_launcher import LauncherHit, launcher_check

if TYPE_CHECKING:
    from molt.build_record_schema_generated import BuildRecord
    from molt.cli.syntax_facts import SyntaxFactsProducer

KEY = "a1" * 32


def _decoded(record: Path) -> BuildRecord:
    import msgspec

    from molt import build_record_schema_generated as schema

    return msgspec.msgpack.decode(record.read_bytes(), type=schema.BuildRecord)


def _record_paths(record: BuildRecord) -> list[str]:
    from molt.build_record_schema_generated import NO_PATH

    paths: list[str] = []
    for node in record.paths:
        name = os.fsdecode(node.name)
        paths.append(
            name if node.parent == NO_PATH else paths[node.parent] + os.sep + name
        )
    return paths


def _field(name: str) -> int:
    """The position of a BuildRecord field in the record's raw array."""
    from molt import build_record_schema_generated as schema

    return schema.BuildRecord.__struct_fields__.index(name)


def _rewrite_raw(record: Path, mutate: Callable[[list[object]], list[object]]) -> None:
    """Rewrite the record's raw MessagePack value (arrays of fields)."""
    import msgspec

    value = msgspec.msgpack.decode(record.read_bytes())
    record.write_bytes(msgspec.msgpack.encode(mutate(value)))


def _age(path: Path, seconds: int = 3_600) -> None:
    past = time.time() - seconds
    os.utime(path, (past, past))


@pytest.fixture
def fresh_process(monkeypatch: pytest.MonkeyPatch) -> None:
    """Each test is a process's first build, with no recording active."""
    monkeypatch.setattr(build_record, "_BUILDS_ENTERED", 0)
    monkeypatch.setattr(input_report, "_SINK", None)
    monkeypatch.setattr(input_report, "_WORKER_LOG_DIR", None)


@pytest.fixture
def transient(tmp_path_factory: pytest.TempPathFactory) -> Path:
    """The recorder's transient root, outside every directory a test lists."""
    return tmp_path_factory.mktemp("transient")


def _future_ledger() -> build_record.InputLedger:
    # Fixture files change now; a start 10 s ahead keeps them out of the racy
    # window, as if they had been written long before the build.
    return build_record.InputLedger(time.time_ns() + 10 * 10**9)


def _write(
    tmp_path: Path, ledger: build_record.InputLedger, output: Path
) -> tuple[Path, str | None]:
    record = build_record.record_path(tmp_path / "state", KEY)
    selection = BuildOutputSelection.capture(
        str(output), output, out_dir=None, project_root=tmp_path
    )
    return record, build_record.write_record(
        record, bytes.fromhex(KEY), ledger, output=selection
    )


def _fixture(tmp_path: Path):
    source = tmp_path / "src" / "app.py"
    source.parent.mkdir()
    source.write_text("print('a')\n", encoding="utf-8")
    tool = tmp_path / "tool.py"
    tool.write_text("X = 1\n", encoding="utf-8")
    output = tmp_path / "out" / "app"
    output.parent.mkdir()
    output.write_bytes(b"binary")
    ledger = _future_ledger()
    ledger.file(
        source,
        input_report.stat_token(source),
        hashlib.sha256(source.read_bytes()).hexdigest(),
    )
    ledger.file(tool, input_report.stat_token(tool), None)
    ledger.directory(source.parent, input_report.stat_token(source.parent))
    ledger.probe(source.parent / "app" / "__init__.py", None)
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None
    return source, tool, output, record


def _current(record: Path, output: Path, key: str = KEY) -> bool:
    result = launcher_check(record, key)
    return isinstance(result, LauncherHit) and result.consumer == output


def test_an_unchanged_build_is_current(tmp_path: Path) -> None:
    _source, _tool, output, record = _fixture(tmp_path)
    assert _current(record, output)
    assert not _current(record, output, "b2" * 32), "the key binds"


@pytest.fixture
def bound_cache_volume(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> tuple[Path, Path]:
    from molt import default_paths

    artifact = tmp_path / "artifact"
    hot = tmp_path / "hot"
    artifact.mkdir()
    hot.mkdir()
    (artifact / default_paths.HOT_STATE_RECORD).write_text(
        json.dumps(
            {
                "schema": default_paths.HOT_STATE_SCHEMA,
                "root": str(hot),
                "budget_bytes": 4096,
            }
        ),
        encoding="utf-8",
    )
    monkeypatch.setenv("MOLT_EXT_ROOT", str(artifact))
    return artifact, hot


@pytest.mark.parametrize("cache_from_env", [False, True])
def test_hot_frontend_publication_allows_immediate_build_record_replay(
    tmp_path: Path,
    transient: Path,
    monkeypatch: pytest.MonkeyPatch,
    bound_cache_volume: tuple[Path, Path],
    cache_from_env: bool,
    host_syntax_facts: SyntaxFactsProducer,
) -> None:
    from dataclasses import replace

    from molt.cli.build_command import _excluded_read_roots
    from molt.cli.build_request import BuildRequest
    from molt.cli.module_source import PythonSourceSnapshot
    from molt.cli.syntax_facts import SyntaxFactsTable
    from molt.default_paths import syntax_facts_store_root
    from molt.target_python import TargetPythonVersion

    artifact, hot = bound_cache_volume
    if cache_from_env:
        cache = artifact / "user-selected-cache"
        monkeypatch.setenv("MOLT_CACHE", str(cache))
    else:
        cache = artifact / ".molt_cache"
        monkeypatch.delenv("MOLT_CACHE", raising=False)
    source = tmp_path / "main.py"
    output = tmp_path / "program"
    text = "value = 1\n"
    source.write_bytes(text.encode())
    store = syntax_facts_store_root(cache)
    assert store.is_relative_to(hot)
    producer = replace(host_syntax_facts, store=store)
    target = TargetPythonVersion(3, 15, 0)
    assert SyntaxFactsTable(lambda: producer).universe(text, target) is not None
    # The producer finishes publication before serving the next request.
    reader = SyntaxFactsTable(lambda: producer)
    assert reader.universe(text, target) is not None
    assert reader.stats.store_reads == {"hit": 1}
    (entry,) = store.rglob("*.json")
    request = BuildRequest(file_path=str(source), output=str(output))
    with build_record.recording(transient) as ledger:
        snapshot = PythonSourceSnapshot.capture(source)
        # The Python observer sees only host-side reads of the compiler store.
        assert entry in entry.parent.iterdir() and entry.read_bytes()
        assert reader.universe("another = 2\n", target) is not None
        output.write_bytes(snapshot.content)
    assert ("directory", str(entry.parent)) in ledger.observed
    assert ("file", str(entry)) in ledger.observed
    build_record.resolve_observed(
        ledger, _excluded_read_roots(request), published_outputs=(output,)
    )
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None and _current(record, output)
    entry.unlink()
    assert _current(record, output)
    assert SyntaxFactsTable(lambda: producer).universe(text, target) is not None
    assert reader.universe("third = 3\n", target) is not None
    assert entry.exists()
    assert _current(record, output)
    source.write_bytes(b"value = 2\n")
    assert not _current(record, output)


def test_hot_cache_ownership_keeps_source_probes_bindings_and_foreign_files(
    tmp_path: Path,
    transient: Path,
    monkeypatch: pytest.MonkeyPatch,
    bound_cache_volume: tuple[Path, Path],
) -> None:
    from molt import default_paths
    from molt.cli.build_command import _excluded_read_roots
    from molt.cli.build_request import BuildRequest
    from molt.cli.module_source import PythonSourceSnapshot
    from molt.cli.python_import_topology import PythonImportTopology
    from molt.memory_guard_paths import STATE_ROOT_ENV

    project, hot = bound_cache_volume
    observer_state_root = os.environ[STATE_ROOT_ENV]
    monkeypatch.setenv("MOLT_PROJECT_ROOT", str(project))
    monkeypatch.setenv("MOLT_CACHE", str(project / "host-cache"))
    monkeypatch.delenv(STATE_ROOT_ENV, raising=False)
    monkeypatch.chdir(tmp_path)
    digest_dir = hot / "host-cache" / "file-digests"
    host_locks = hot / "host-cache" / "locks"
    products = [
        project / "app-cache" / "object",
        hot / "app-cache" / default_paths.SYNTAX_FACTS_DIRECTORY / "record",
        host_locks / "compile.00.lock",
        hot / "app-cache" / "locks" / "immutable-publish.00.lock",
        *(root / "tmp" / "gs" / "v2" / "allocation" for root in (project, hot)),
        *(
            digest_dir / ("v3.sqlite" + suffix)
            for suffix in ("", "-wal", "-shm", "-journal")
        ),
    ]
    foreign = [
        tmp_path / "app-cache" / "config",
        hot / "host-cache" / "operator-data",
        digest_dir / "unrelated.sqlite",
    ]
    for path in (*products, *foreign):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"before")
    # Even inside an owned cache, an explicitly consumed source and an earlier
    # absent import candidate keep their semantic obligations.
    source = project / "app-cache" / "fallback.py"
    source.write_bytes(b"value = 1\n")
    earlier = project / "app-cache" / "preferred.py"
    binding = project / default_paths.HOT_STATE_RECORD
    # --cache-dir is relative to the project, even when the CLI runs elsewhere.
    request = BuildRequest(file_path=str(source), cache_dir="app-cache")
    with build_record.recording(transient) as ledger:
        assert default_paths.cache_control_root(project / "host-cache") == host_locks
        for path in (*products, *foreign):
            path.read_bytes()
        PythonSourceSnapshot.capture(source)
        assert PythonImportTopology().probe(earlier) is None
    roots = _excluded_read_roots(request)
    build_record.resolve_observed(ledger, roots)
    assert set(map(str, (*foreign, binding, source))) <= ledger.files.keys()
    assert not set(map(str, products)).intersection(ledger.files)
    # The raw fixture inputs above stand in for established operator files.
    ledger.started_ns = _future_ledger().started_ns
    output = tmp_path / "program"
    output.write_bytes(b"published")
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None
    # The subject deliberately clears this selector to test excluded-root
    # discovery. Restore the observer's session custody before it launches
    # the real Rust reader; its guard must not adopt the subject's tiny store.
    monkeypatch.setenv(STATE_ROOT_ENV, observer_state_root)
    for product in products:
        product.write_bytes(b"changed cache")
    assert _current(record, output)
    source.write_bytes(b"value = 3\n")
    assert not _current(record, output), "explicit source inside the cache still binds"
    source.write_bytes(b"value = 1\n")
    assert _current(record, output)
    earlier.write_bytes(b"value = 2\n")
    assert not _current(record, output), "a newly available earlier import wins"


def test_no_change_build_tokens_ignore_device_renumbering(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.durable_file_identity import StatToken

    capture = input_report.stat_token
    captures: list[Path | str] = []

    def renumbered(
        path: Path | str, metadata: os.stat_result | None = None
    ) -> StatToken | None:
        current = os.stat(path) if metadata is None else metadata
        fields = list(current)
        fields[stat.ST_DEV] += 6
        replayed = os.stat_result(
            fields,
            {
                "st_atime_ns": current.st_atime_ns,
                "st_mtime_ns": current.st_mtime_ns,
                "st_ctime_ns": current.st_ctime_ns,
            },
        )
        captures.append(path)
        return capture(path, replayed)

    with monkeypatch.context() as patch:
        patch.setattr(input_report, "stat_token", renumbered)
        source, tool, output, record = _fixture(tmp_path)
    assert {source, source.parent, tool} <= set(captures)
    assert _current(record, output)


def test_output_selection_survives_first_publication_and_checks_directory_kind(
    tmp_path,
):
    output = tmp_path / "program"
    selection = BuildOutputSelection.capture(
        "program", tmp_path / "default", out_dir=None, project_root=tmp_path
    )
    assert not output.exists()
    output.write_bytes(b"first published binary")
    record = build_record.record_path(tmp_path / "state", KEY)
    assert (
        build_record.write_record(
            record, bytes.fromhex(KEY), _future_ledger(), output=selection
        )
        is None
    )
    result = launcher_check(record, KEY)
    assert isinstance(result, LauncherHit) and result.consumer == output
    output.unlink()
    output.mkdir()
    (output / "default").write_bytes(b"other binary")
    assert isinstance(launcher_check(record, KEY), str)


def test_output_selection_detects_redirected_directory_with_identical_output_inode(
    tmp_path,
):
    first, second = tmp_path / "first", tmp_path / "second"
    first.mkdir()
    second.mkdir()
    binary = first / "app"
    binary.write_bytes(b"shared inode does not preserve destination selection")
    try:
        os.link(binary, second / "app")
        alias = tmp_path / "alias"
        alias.symlink_to(first, target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"symlinks/hardlinks unavailable: {exc}")
    selection = BuildOutputSelection.capture(
        "alias", tmp_path / "app", out_dir=None, project_root=tmp_path
    )
    record = build_record.record_path(tmp_path / "state", KEY)
    assert (
        build_record.write_record(
            record, bytes.fromhex(KEY), _future_ledger(), output=selection
        )
        is None
    )
    alias.unlink()
    alias.symlink_to(second, target_is_directory=True)
    assert input_report.stat_token(alias / "app") == input_report.stat_token(binary)
    assert isinstance(launcher_check(record, KEY), str)


def test_reported_output_selection_uses_the_existing_worker_fact_protocol(
    tmp_path, monkeypatch
):
    selection = BuildOutputSelection.capture(
        None, tmp_path / "app", out_dir=None, project_root=tmp_path
    )
    ledger = _future_ledger()
    monkeypatch.setattr(input_report, "_SINK", ledger)
    input_report.report_build_output(BuildOutputRole.PRIMARY, selection.to_dict())
    assert ledger.output_selections[BuildOutputRole.PRIMARY] == selection
    worker_ledger = _future_ledger()
    linked = BuildOutputSelection.capture(
        "named.wasm",
        tmp_path / "output_linked.wasm",
        out_dir=None,
        project_root=tmp_path,
    )
    for role, item in (
        (BuildOutputRole.PRIMARY, selection),
        (BuildOutputRole.LINKED_WASM, linked),
    ):
        input_report._merge_worker_fact(
            worker_ledger, ["build_output", role.value, item.to_dict()]
        )
    assert worker_ledger.output_selections == {
        BuildOutputRole.PRIMARY: selection,
        BuildOutputRole.LINKED_WASM: linked,
    }
    other = BuildOutputSelection.capture(
        None, tmp_path / "other", out_dir=None, project_root=tmp_path
    )
    worker_ledger.build_output(BuildOutputRole.PRIMARY, other.to_dict())
    assert worker_ledger.refusals == ["build selected conflicting primary outputs"]
    assert worker_ledger.output_selections[BuildOutputRole.PRIMARY] == selection


def test_a_path_node_before_its_parent_misses(tmp_path: Path) -> None:
    _source, _tool, _output, record = _fixture(tmp_path)

    def forward_parent(value: list[object]) -> list[object]:
        nodes = value[2]
        nodes[0] = [len(nodes) - 1, nodes[0][1]]
        return value

    _rewrite_raw(record, forward_parent)
    assert isinstance(launcher_check(record, KEY), str)


def test_another_schema_digest_is_no_record(tmp_path: Path) -> None:
    _source, _tool, _output, record = _fixture(tmp_path)

    def other_schema(value: list[object]) -> list[object]:
        value[0] = bytes(32)
        return value

    _rewrite_raw(record, other_schema)
    assert launcher_check(record, KEY) == "no record for this schema"


def test_equal_bytes_rewritten_stay_current_only_with_a_digest(tmp_path: Path) -> None:
    source, tool, output, record = _fixture(tmp_path)
    source.write_text("print('a')\n", encoding="utf-8")
    assert _current(record, output), "a touch costs a hash"
    tool.write_text("X = 1\n", encoding="utf-8")
    assert not _current(record, output)


def test_a_content_change_is_stale(tmp_path: Path) -> None:
    source, _tool, output, record = _fixture(tmp_path)
    source.write_text("print('b')\n", encoding="utf-8")
    assert launcher_check(record, KEY) == f"file {source}"


def test_a_changed_or_missing_output_is_stale(tmp_path: Path) -> None:
    _source, _tool, output, record = _fixture(tmp_path)
    with open(output, "r+b") as handle:
        handle.write(b"B")
    assert not _current(record, output), "the binary is not what the build made"
    output.unlink()
    assert not _current(record, output)


def test_a_new_shadowing_module_is_stale(tmp_path: Path) -> None:
    source, _tool, output, record = _fixture(tmp_path)
    shadow = source.parent / "app" / "__init__.py"
    shadow.parent.mkdir()
    shadow.write_text("", encoding="utf-8")
    assert not _current(record, output), "the probed path now resolves"


@pytest.mark.parametrize(
    "kind",
    [
        "installed-manifest",
        "rustup",
        "startup-gate",
        "enclosing-checkout",
        "linked-checkout",
        "tool-directory",
        "probe-input",
    ],
)
def test_stat_only_selection_misses_when_an_absent_input_appears(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, kind: str
) -> None:
    from molt.compiler_distribution import MANIFEST_NAME, installed_compiler
    from molt.dx import repository_toolchain_root
    from molt.llvm_wasi_tools import _observe_provenance_path
    from molt.python_external_custody import _observe_startup_gate
    from molt.rust_toolchain import rustup_proxy_selection
    from molt.toolchain_facts import file_input

    root = tmp_path / "project"
    root.mkdir()
    ledger = _future_ledger()
    monkeypatch.setattr(input_report, "_SINK", ledger)
    if kind == "installed-manifest":
        subject = root / MANIFEST_NAME
        assert installed_compiler(root) is None
    elif kind == "rustup":
        tool = root / ("rustc.exe" if os.name == "nt" else "rustc")
        tool.write_bytes(b"custom compiler")
        subject = root / ("rustup.exe" if os.name == "nt" else "rustup")
        assert rustup_proxy_selection(tool) is None
    elif kind == "enclosing-checkout":
        subject = tmp_path / ".git"
        repository_toolchain_root(root)
    elif kind == "linked-checkout":
        git = tmp_path / "repository"
        git.mkdir()
        (git / "HEAD").write_text("ref: refs/heads/main\n", encoding="utf-8")
        (root / ".git").write_text(f"gitdir: {git}\n", encoding="utf-8")
        subject = git / "commondir"
        repository_toolchain_root(root, require_exists=False)
    elif kind == "tool-directory":
        subject = root / "bin"
        _observe_provenance_path(subject, {})
    elif kind == "probe-input":
        subject = root / "SDKs"
        assert file_input(subject)[1] is None
    else:
        monkeypatch.chdir(root)
        monkeypatch.setenv("SETUPTOOLS_USE_DISTUTILS", "local")
        subject = root / "pybuilddir.txt"
        _observe_startup_gate("setuptools-local-distutils.v1")
    monkeypatch.setattr(input_report, "_SINK", None)
    output = tmp_path / "app"
    output.write_bytes(b"compiled output")
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None and _current(record, output)
    subject.write_bytes(b"new selection")
    assert not _current(record, output), "a stat-only absence is a real dependency"


@pytest.mark.parametrize("change", ["create", "delete"])
def test_project_configuration_lookups_bind_the_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, change: str
) -> None:
    # A key over argv alone no longer sees resolved configuration values, so
    # the loader's own lookups must bind the record: creating a `molt.toml`
    # beside an unchanged `pyproject.toml`, or deleting one, changes the build.
    # Reads are plain here so that only the two lookups can bind the record.
    import tomllib

    from molt.cli import config_resolution
    from molt.cli.config_resolution import _load_molt_config

    monkeypatch.setattr(
        config_resolution,
        "_read_project_toml",
        lambda path: tomllib.loads(path.read_text("utf-8")),
    )

    root = tmp_path / "project"
    root.mkdir()
    (root / "pyproject.toml").write_text("[project]\nname = 'app'\n", "utf-8")
    molt_toml = root / "molt.toml"
    if change == "delete":
        molt_toml.write_text("[build]\nprofile = 'dev'\n", "utf-8")
    ledger = _future_ledger()
    monkeypatch.setattr(input_report, "_SINK", ledger)
    _load_molt_config(root)
    monkeypatch.setattr(input_report, "_SINK", None)
    output = tmp_path / "app"
    output.write_bytes(b"compiled output")
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None and _current(record, output)
    if change == "create":
        molt_toml.write_text("[build]\nprofile = 'dev'\n", "utf-8")
    else:
        molt_toml.unlink()
    assert not _current(record, output), f"a {change}d molt.toml changes the build"


def test_a_retargeted_entry_link_moves_the_project_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The root walk starts at the entry's resolved directory: retargeting a
    # link from one project to another selects another configuration even
    # when every marker the first walk probed is unchanged.
    from molt.cli.project_roots import _find_project_root

    monkeypatch.delenv("MOLT_PROJECT_ROOT", raising=False)
    first = tmp_path / "first"
    second = tmp_path / "second"
    for project in (first, second):
        (project / "pkg").mkdir(parents=True)
        (project / "pyproject.toml").write_text("[project]\n", "utf-8")
    link = tmp_path / "entry"
    link.symlink_to(first / "pkg", target_is_directory=True)
    ledger = _future_ledger()
    monkeypatch.setattr(input_report, "_SINK", ledger)
    assert _find_project_root(link) == first
    monkeypatch.setattr(input_report, "_SINK", None)
    output = tmp_path / "app"
    output.write_bytes(b"compiled output")
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None and _current(record, output)
    link.unlink()
    link.symlink_to(second / "pkg", target_is_directory=True)
    assert not _current(record, output), "a retargeted entry link moves the root"


@pytest.mark.parametrize("selector", ["MOLT_PROJECT_ROOT", "MOLT_SOURCE_ROOT"])
def test_a_retargeted_explicit_root_invalidates_the_launcher_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, selector: str
) -> None:
    from molt.source_root import resolve_path_override

    first, second = tmp_path / "first", tmp_path / "second"
    first.mkdir()
    second.mkdir()
    link = tmp_path / "selected"
    link.symlink_to(first, target_is_directory=True)
    ledger = _future_ledger()
    with monkeypatch.context() as patch:
        patch.setenv(selector, os.fspath(link))
        patch.setattr(input_report, "_SINK", ledger)
        assert resolve_path_override(selector) == first
    output = tmp_path / "app"
    output.write_bytes(b"binary")
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None and _current(record, output)
    link.unlink()
    link.symlink_to(second, target_is_directory=True)
    assert not _current(record, output), (
        "unchanged spelling selects different source inputs"
    )


@pytest.mark.parametrize("module", ["sitecustomize", "usercustomize"])
def test_failed_startup_customizations_cannot_publish_a_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, module: str
) -> None:
    import site

    customization = tmp_path / f"{module}.py"
    customization.write_text("raise RuntimeError('startup failed')\n", encoding="utf-8")
    # CPython removes a customization that raises from sys.modules. The
    # recorder must see the file even in that state, independently of imports.
    monkeypatch.delitem(sys.modules, module, raising=False)
    monkeypatch.setattr(sys, "path", [os.fspath(tmp_path)])
    monkeypatch.setattr(site, "getsitepackages", lambda: [])
    monkeypatch.setattr(site, "ENABLE_USER_SITE", True)
    monkeypatch.setattr(site, "getusersitepackages", lambda: str(tmp_path))
    ledger = _future_ledger()
    with monkeypatch.context() as patch:
        patch.setattr(input_report, "_SINK", ledger)
        build_record.report_python_startup()
    assert os.fspath(customization) in ledger.files
    assert any(
        "external Python startup customization" in reason for reason in ledger.refusals
    )


@pytest.mark.parametrize("module", ["sitecustomize", "usercustomize"])
def test_failed_startup_customizations_in_zip_cannot_publish_a_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, module: str
) -> None:
    import site
    import zipfile
    from tests.process_guard_common import run_guarded_test_process

    archive = tmp_path / "startup.zip"
    marker = tmp_path / "executed"
    with zipfile.ZipFile(archive, "w") as target:
        target.writestr(
            f"{module}.py",
            f"open({str(marker)!r}, 'w').close()\nraise RuntimeError('failed ZIP startup')\n",
        )
    # The CPython oracle runs without pytest's import hooks or accumulated
    # startup state. The parent independently exercises recording admission.
    result = run_guarded_test_process(
        [
            sys.executable,
            "-I",
            "-S",
            "-c",
            "import json, site, sys\n"
            "sys.path.insert(0, sys.argv[1])\n"
            "getattr(site, 'exec' + sys.argv[2])()\n"
            "print(json.dumps(sys.argv[2] not in sys.modules))\n",
            str(archive),
            module,
        ],
        cwd=Path(__file__).resolve().parents[1],
        check=True,
    )
    assert marker.exists() and json.loads(result.stdout) is True
    monkeypatch.delitem(sys.modules, module, raising=False)
    monkeypatch.setattr(sys, "path", [str(archive), *sys.path])
    monkeypatch.setattr(site, "getsitepackages", lambda: [])
    monkeypatch.setattr(site, "ENABLE_USER_SITE", False)
    ledger = _future_ledger()
    with monkeypatch.context() as patch:
        patch.setattr(input_report, "_SINK", ledger)
        build_record.report_python_startup()
    assert any("Python startup import archive" in reason for reason in ledger.refusals)


@pytest.mark.parametrize("trailer", [b"\x00", b"garbage", b"\x90"])
def test_record_with_trailing_wire_data_misses(tmp_path: Path, trailer: bytes) -> None:
    _source, _tool, _output, record = _fixture(tmp_path)
    assert not isinstance(launcher_check(record, KEY), str)
    record.write_bytes(record.read_bytes() + trailer)
    assert isinstance(launcher_check(record, KEY), str)


def test_pre_recording_module_bytecode_remains_an_executed_input(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import marshal

    from molt.cli import command_record
    from tests.process_guard_common import install_module_view

    source = tmp_path / "compiler.py"
    source.write_text("VALUE = 'first'\n", encoding="utf-8")
    cached = Path(
        py_compile.compile(
            str(source), invalidation_mode=py_compile.PycInvalidationMode.UNCHECKED_HASH
        )
    )

    def load() -> ModuleType:
        spec = importlib.util.spec_from_file_location("early_compiler", source)
        assert spec is not None and spec.loader is not None
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    module = load()
    assert module.VALUE == "first" and Path(module.__cached__) == cached
    # A loader that is not the source loader (pytest's assertion rewriter)
    # never reads the path its module's __cached__ names.
    rewritten = ModuleType("rewritten")
    rewritten.__spec__ = importlib.util.spec_from_loader("rewritten", object())
    rewritten.__cached__ = str(tmp_path / "phantom.pyc")
    # A package the path finder loaded before recording: a package of the
    # same name beside its module file would win the next import (HF-1119).
    package = tmp_path / "early_package"
    package.mkdir()
    (package / "__init__.py").write_text("", encoding="utf-8")
    (package / "part.py").write_text("VALUE = 1\n", encoding="utf-8")
    loaded = {}
    for name, search in (
        ("early_package", [str(tmp_path)]),
        ("early_package.part", None),
    ):
        spec = importlib.machinery.PathFinder.find_spec(
            name, search or loaded["early_package"].__path__
        )
        assert spec is not None and spec.loader is not None
        loaded[name] = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(loaded[name])
    early_package, early_part = loaded["early_package"], loaded["early_package.part"]
    install_module_view(
        monkeypatch,
        "sys",
        sys,
        command_record,
        modules={
            "early_compiler": module,
            "rewritten": rewritten,
            "early_package": early_package,
            "early_package.part": early_part,
        },
    )
    ledger = _future_ledger()
    command_record.report_executed_code(ledger)
    output = tmp_path / "app"
    output.write_bytes(b"compiled")
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None and _current(record, output)
    assert rewritten.__cached__ not in ledger.probes
    shadow = package / "part" / "__init__.py"
    shadow.parent.mkdir()
    shadow.write_text("VALUE = 2\n", encoding="utf-8")
    assert not _current(record, output), "a package now shadows the module"
    shutil.rmtree(shadow.parent)
    cached.write_bytes(
        cached.read_bytes()[:16]
        + marshal.dumps(compile("VALUE = 'second'\n", str(source), "exec"))
    )
    assert load().VALUE == "second", (
        "CPython executed changed code with unchanged source"
    )
    assert not _current(record, output)


def test_captured_cargo_tool_bytes_and_resolution_are_recorded(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import shutil

    from molt.cli.cargo_resource_custody import CargoExecutableCustody
    from tests.executable_test_support import native_executable_donor

    tool = tmp_path / ("tool.exe" if os.name == "nt" else "tool")
    shutil.copyfile(native_executable_donor(), tool)
    tool.chmod(tool.stat().st_mode | stat.S_IXUSR)
    expected = hashlib.sha256(tool.read_bytes()).hexdigest()
    ledger = _future_ledger()
    monkeypatch.setattr(input_report, "_SINK", ledger)
    captured = CargoExecutableCustody.capture("compiler", tool)
    monkeypatch.setattr(input_report, "_SINK", None)
    assert ledger.files[os.fspath(tool)].sha256 == expected
    output = tmp_path / "app"
    output.write_bytes(b"compiled output")
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None and _current(record, output)
    with tool.open("ab") as stream:
        stream.write(b"changed compiler")
    assert not _current(record, output)
    with pytest.raises(ValueError, match="changed"):
        captured.verify()


@pytest.mark.parametrize("kind", ["executable", "resource"])
def test_equal_byte_cargo_tool_alias_retargeting_cannot_reuse_output(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, kind: str
) -> None:
    import shutil

    from molt.cargo_resource_selection import CargoResourceRoot
    from molt.cli.cargo_resource_custody import (
        CargoExecutableCustody,
        CargoResourceCustody,
    )
    from tests.executable_test_support import native_executable_donor

    first, second, alias = (tmp_path / name for name in ("first", "second", "alias"))
    shutil.copyfile(native_executable_donor(), first)
    first.chmod(first.stat().st_mode | stat.S_IXUSR)
    shutil.copyfile(first, second)
    second.chmod(second.stat().st_mode | stat.S_IXUSR)
    alias.symlink_to(first)
    ledger = _future_ledger()
    monkeypatch.setattr(input_report, "_SINK", ledger)
    captured = (
        CargoExecutableCustody.capture("compiler", alias)
        if kind == "executable"
        else CargoResourceCustody.capture((CargoResourceRoot("compiler", alias),))
    )
    monkeypatch.setattr(input_report, "_SINK", None)
    output = tmp_path / "app"
    output.write_bytes(b"compiled output")
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None and _current(record, output)
    alias.unlink()
    alias.symlink_to(second)
    assert launcher_check(record, KEY) == f"lookup {alias}"
    with pytest.raises(ValueError):
        captured.verify()


def test_isolated_python_probe_logs_captured_files_and_negative_selectors(
    tmp_path: Path, transient: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.python_runtime_admission import BuildPythonAdmission

    # This source belongs to the independently selected base interpreter,
    # whether its isolated loader executes source or a bytecode cache.
    source = sys.modules["pathlib"].__file__
    assert source is not None
    subject = Path(source)
    expected = hashlib.sha256(subject.read_bytes()).hexdigest()
    environment = {
        **os.environ,
        "MOLT_BUILD_PYTHON": str(getattr(sys, "_base_executable", sys.executable)),
    }
    with BuildPythonAdmission() as admission:
        unrecorded = admission.capture(environment)
    with build_record.recording(transient) as ledger:
        with BuildPythonAdmission() as admission:
            first = admission.capture(environment)
            assert admission.capture(environment) == first
    assert first == unrecorded, "recording does not change the admitted runtime"
    assert not ledger.refusals
    assert ledger.files[os.fspath(subject)].sha256 == expected
    assert any(outcome is None for outcome in ledger.probes.values())
    assert any(Path(name).suffix == ".zip" for name in ledger.probes)


def test_an_admission_from_before_recording_cannot_hide_its_inputs(
    transient: Path,
) -> None:
    from molt.python_runtime_admission import BuildPythonAdmission

    environment = {
        **os.environ,
        "MOLT_BUILD_PYTHON": str(getattr(sys, "_base_executable", sys.executable)),
    }
    with BuildPythonAdmission() as admission:
        identity = admission.capture(environment)
        with build_record.recording(transient) as ledger:
            assert admission.capture(environment) == identity
    assert ledger.refusals == [
        "build Python admission does not belong to this input recording"
    ]


@pytest.mark.skipif(os.name != "nt", reason="Windows observer bootstrap")
@pytest.mark.parametrize("activation", ["sink", "worker"])
def test_cold_windows_observer_can_capture_its_first_file(
    tmp_path: Path, activation: str
) -> None:
    from tests.process_guard_common import run_custody_subject_process

    root = Path(__file__).resolve().parents[1]
    # The ordinary guarded Python bootstrap queries Windows process metadata,
    # which prewarms wintypes and hides this first-observation boundary.
    program = f"""
import sys
sys.path.insert(0, {str(root / "src")!r})
import hashlib, os, time
from pathlib import Path
from types import ModuleType
from molt import build_record, file_hashing, input_report
assert 'ctypes.wintypes' not in sys.modules
assert file_hashing._windows_file_api.cache_info().currsize == 0
root = Path({str(tmp_path)!r})
subject = root / 'input.bin'
before = time.time_ns()
subject.write_bytes(b'first observed input')
logs = root / 'reads'
logs.mkdir()
ledger = build_record.InputLedger(time.time_ns() + 10**10)
if {activation!r} == 'sink':
    input_report.install_sink(ledger, str(logs))
else:
    input_report.worker_initializer(str(logs))
import ctypes.wintypes
fd = file_hashing.open_stable_read_descriptor(subject)
try:
    metadata = os.fstat(fd)
    change = file_hashing.content_change_time_ns_from_fd(fd, metadata)
    data = os.read(fd, 100)
finally:
    os.close(fd)
token = input_report.stat_token(subject)
assert token is not None and before <= change <= time.time_ns(), (token, change)
assert token.ctime_ns == change
digest = hashlib.sha256(data).hexdigest()
input_report.report_captured_file(subject, token, digest)
input_report.remove_sink()
if {activation!r} == 'worker':
    input_report.merge_worker_logs(ledger, str(logs))
assert not ledger.refusals, ledger.refusals
assert ledger.files[str(subject)].token == token
assert ledger.files[str(subject)].sha256 == digest
assert data == b'first observed input'
"""
    completed = run_custody_subject_process(
        [sys.executable, "-I", "-S", "-B", "-c", program],
        capture_output=True,
        text=True,
    )
    assert completed.returncode == 0, completed.stdout + completed.stderr


@pytest.mark.skipif(os.name != "nt", reason="Windows directory size providers")
@pytest.mark.parametrize("kind", ["directory", "file"])
def test_windows_tokens_distinguish_file_length_from_directory_allocation(
    tmp_path: Path, kind: str
) -> None:
    subject = tmp_path / "subject"
    if kind == "directory":
        subject.mkdir()
    else:
        subject.write_bytes(b"payload")
    metadata = subject.stat()
    fields = list(metadata)
    fields[stat.ST_SIZE] = 4096 if metadata.st_size != 4096 else 0
    alternate = os.stat_result(fields, {"st_mtime_ns": metadata.st_mtime_ns})
    first = input_report.stat_token(subject, metadata)
    second = input_report.stat_token(subject, alternate)
    assert first is not None and second is not None
    assert (first == second) is (kind == "directory")
    if kind == "directory":
        assert first.size == 0
    else:
        assert first.size == len(b"payload")


def test_a_rustup_candidate_becoming_the_selected_proxy_invalidates_output(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.rust_toolchain import rustup_proxy_selection

    tool = tmp_path / ("rustc.exe" if os.name == "nt" else "rustc")
    proxy = tmp_path / ("rustup.exe" if os.name == "nt" else "rustup")
    tool.write_bytes(b"proxy bytes")
    proxy.write_bytes(b"other bytes")
    for path in (tool, proxy):
        path.chmod(path.stat().st_mode | stat.S_IXUSR)
    ledger = _future_ledger()
    monkeypatch.setattr(input_report, "_SINK", ledger)
    assert rustup_proxy_selection(tool) is None
    monkeypatch.setattr(input_report, "_SINK", None)
    output = tmp_path / "app"
    output.write_bytes(b"compiled output")
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None and _current(record, output)
    proxy.write_bytes(tool.read_bytes())
    selection = rustup_proxy_selection(tool)
    assert selection is not None and selection.entrypoint == proxy
    assert not _current(record, output)


def test_a_record_missing_trailing_fields_cannot_reuse_output(tmp_path: Path) -> None:
    _source, _tool, output, record = _fixture(tmp_path)
    _rewrite_raw(record, lambda value: value[:-1])
    assert not _current(record, output)


def _capture_threaded_python_tree(root: Path) -> int:
    assert sys.flags.dont_write_bytecode, (
        "spawned capture must not create import caches"
    )
    from molt.python_external_custody import _observe_startup_gate
    from molt.python_file_node_custody import (
        PythonFileCaptureContext,
        _FileNodePool,
        _stable_tree_inventory,
    )

    os.chdir(root)
    os.environ["SETUPTOOLS_USE_DISTUTILS"] = "local"
    _observe_startup_gate("setuptools-local-distutils.v1")
    with PythonFileCaptureContext(hash_workers=4) as context:
        _stable_tree_inventory(
            root,
            root_id="test-runtime",
            label="test runtime",
            pool=_FileNodePool(capture_context=context),
        )
        context.verify()
        count = context.inventory_profile()["hashed_files"]
        assert isinstance(count, int)
        return count


def test_threaded_python_capture_records_every_file_and_tree_dependency(
    tmp_path: Path, transient: Path
) -> None:
    from molt.python_environment_identity import (
        python_identity_verifier_arguments,
        PythonIdentityVerifier,
    )

    # The initializer records imports before the worker unpickles the task.
    # A cold ordinary import cache is an input lookup, not an allowed output.
    # Start this fixture read-only; CPython spawn carries the explicit -B to
    # the real capture worker. Intentional cache-writer tests remain separate.
    root = Path(__file__).resolve().parents[1]
    script = f"""
import sys
sys.path.insert(0, {str(root)!r})
sys.path.insert(0, {str(root / "src")!r})
from pathlib import Path
from types import ModuleType
import pytest
from tests.test_build_record import _check_threaded_python_capture_dependencies
assert sys.flags.dont_write_bytecode
with pytest.MonkeyPatch.context() as monkeypatch:
    _check_threaded_python_capture_dependencies(
        Path(sys.argv[1]), Path(sys.argv[2]), monkeypatch
    )
"""
    with PythonIdentityVerifier() as verifier:
        prefix = verifier.prefix
        completed = verifier.run(
            [
                sys.executable,
                *python_identity_verifier_arguments(prefix),
                "-c",
                script,
                str(tmp_path),
                str(transient),
            ],
            timeout=120,
            memory_guard_prefix="MOLT_PYTEST",
            capture_output=True,
            text=True,
            encoding="utf-8",
        )
    assert completed.returncode == 0, completed.stdout + completed.stderr


def _check_threaded_python_capture_dependencies(
    tmp_path: Path, transient: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.compiler_process import worker_context

    root = tmp_path / "runtime"
    root.mkdir()
    expected = {}
    for index in range(96):
        path = root / f"module_{index:03d}.py"
        payload = f"VALUE = {index}\n".encode()
        path.write_bytes(payload)
        expected[os.fspath(path)] = hashlib.sha256(payload).hexdigest()
    monkeypatch.setattr(
        "molt.process_birth.current_process_started_ns", lambda: time.time_ns() + 10**10
    )
    with build_record.recording(transient) as ledger:
        with ProcessPoolExecutor(
            max_workers=1,
            mp_context=worker_context(),
            initializer=input_report.worker_initializer,
            initargs=(input_report.worker_log_dir(),),
        ) as pool:
            assert pool.submit(_capture_threaded_python_tree, root).result() == len(
                expected
            )
    assert not ledger.refusals, ledger.refusals
    assert {name: ledger.files[name].sha256 for name in expected} == expected
    assert os.fspath(root) in ledger.directories
    assert ledger.probes[os.fspath(root / "pybuilddir.txt")] is None
    output = tmp_path / "app"
    output.write_bytes(b"compiled output")
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None and _current(record, output)
    subject = root / "module_031.py"
    original = subject.read_bytes()
    subject.write_bytes(b"VALUE = 99\n")
    assert not _current(record, output)
    subject.write_bytes(original)
    assert _current(record, output), "equal content after a touch stays reusable"
    (root / "new.py").write_bytes(b"new member")
    assert not _current(record, output), "the enumerated membership is an input"


def test_a_retargeted_symlink_probe_is_stale(tmp_path: Path) -> None:
    first = tmp_path / "first"
    second = tmp_path / "second"
    first.mkdir()
    second.mkdir()
    link = tmp_path / "lib"
    link.symlink_to(first)
    output = tmp_path / "app"
    output.write_bytes(b"x")
    ledger = _future_ledger()
    ledger.probe(link, input_report.resolved_probe(link))
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None and _current(record, output)
    link.unlink()
    link.symlink_to(second)
    assert not _current(record, output), "same file type, new target"


def test_an_unreadable_lookup_is_a_failure_not_an_absence(tmp_path: Path) -> None:
    if os.name == "nt" or os.geteuid() == 0:
        pytest.skip("POSIX permissions as an unprivileged user")
    locked = tmp_path / "locked"
    locked.mkdir()
    inside = locked / "config.toml"
    inside.write_text("", encoding="utf-8")
    locked.chmod(0)
    try:
        outcome = input_report.resolved_probe(inside)
        assert outcome is not None and outcome[0] == "", "EACCES is not ENOENT"
        assert input_report.stat_token(inside) is None, "a stat failure never raises"
    finally:
        locked.chmod(stat.S_IRWXU)


def test_inputs_changed_after_the_process_started_are_racy(tmp_path: Path) -> None:
    started = time.time_ns()
    source = tmp_path / "copied.py"
    source.write_text("x = 1\n", encoding="utf-8")
    _age(source)  # an `rsync -a` keeps an old mtime but not the change time
    output = tmp_path / "app"
    output.write_bytes(b"x")
    ledger = build_record.InputLedger(started)
    ledger.file(source, input_report.stat_token(source), None)
    assert ledger.racy_inputs() == [os.fspath(source)]
    _record, reason = _write(tmp_path, ledger, output)
    assert reason is not None and os.fspath(source) in reason


def test_the_racy_bound_is_the_process_start(transient: Path) -> None:
    # A batch server imports the compiler long before its first build: an edit
    # in between changes code the server already runs.
    before = time.time_ns()
    with build_record.recording(transient) as ledger:
        pass
    started = current_process_started_ns()
    assert started is not None and ledger.started_ns == started
    assert ledger.started_ns < before


def test_the_process_start_comes_from_the_kernel() -> None:
    # An independent clock: the parent's own time around the child's life.
    from tests.process_guard_common import run_guarded_test_process

    before = time.time_ns()
    child = run_guarded_test_process(
        [
            sys.executable,
            "-c",
            "from molt.process_birth import current_process_started_ns as s; print(s())",
        ],
        timeout=60,
    )
    after = time.time_ns()
    assert child.returncode == 0, child.stderr
    started = int(child.stdout)
    # Exact to a clock tick; a guest clock step (about 160 ms) can move the
    # boot epoch. The whole-second btime this replaced ran up to 1 s early.
    assert before - 250_000_000 <= started <= after


def test_refusals_and_changes_after_the_read_block_the_record(tmp_path: Path) -> None:
    source = tmp_path / "a.py"
    source.write_text("x = 1\n", encoding="utf-8")
    output = tmp_path / "app"
    output.write_bytes(b"x")
    refused = _future_ledger()
    refused.refuse("an input no authority reports")
    assert _write(tmp_path, refused, output)[1] == "an input no authority reports"
    changed = _future_ledger()
    changed.file(source, input_report.stat_token(source), None)
    source.write_text("x = 22\n", encoding="utf-8")
    # The writer reads no record: the launcher's first check sees the change.
    record, reason = _write(tmp_path, changed, output)
    assert reason is None
    assert launcher_check(record, KEY) == f"file {source}"
    twice = _future_ledger()
    twice.file(source, input_report.stat_token(source), None)
    twice.file(source, (0, 0, 0, 0, 0, 0), None)
    assert twice.refusals, "two reads of different bytes"


def test_a_damaged_record_is_never_current(tmp_path: Path) -> None:
    _source, _tool, output, record = _fixture(tmp_path)
    record.write_bytes(b"\xc1 not msgpack")
    assert not _current(record, output)
    import msgspec

    from molt import build_record_schema_generated as schema

    record.write_bytes(
        msgspec.msgpack.encode([schema.SCHEMA_DIGEST, bytes.fromhex(KEY)])
    )
    assert not _current(record, output)


@pytest.mark.usefixtures("fresh_process")
def test_the_audit_hook_observes_reads_listings_and_programs(
    tmp_path: Path, transient: Path
) -> None:
    data = tmp_path / "data.txt"
    data.write_text("payload", encoding="utf-8")
    with build_record.recording(transient) as ledger:
        data.read_text(encoding="utf-8")
        os.listdir(tmp_path)
        (tmp_path / "written.txt").write_text("not an input", encoding="utf-8")
        # The event `subprocess.Popen` raises before it starts a program.
        program = str(Path(getattr(sys, "_base_executable", sys.executable)).resolve())
        sys.audit("subprocess.Popen", program, [program], None, None)
    assert ("file", os.fspath(data)) in ledger.observed
    assert ("directory", os.fspath(tmp_path)) in ledger.observed
    assert ("file", os.fspath(tmp_path / "written.txt")) not in ledger.observed
    assert not any(kind == "written" for kind, _name in ledger.observed)
    assert program in ledger.files, "the started process image is an input"


@pytest.mark.usefixtures("fresh_process")
def test_a_started_program_records_its_search(tmp_path: Path, transient: Path) -> None:
    # A new tool earlier on PATH, or a retargeted link, selects another program.
    early, late, missing = tmp_path / "early", tmp_path / "late", tmp_path / "none"
    early.mkdir()
    late.mkdir()
    from tests.executable_test_support import native_executable_donor

    name = "cc.exe" if os.name == "nt" else "cc"
    tool = late / name
    shutil.copyfile(native_executable_donor(), tool)
    tool.chmod(0o755)
    search = os.pathsep.join(map(os.fspath, (missing, early, late)))
    with build_record.recording(transient) as ledger:
        input_report._report_program_selection("cc", {"PATH": search}, tmp_path)
    assert ledger.probes[os.fspath(tool)] == (os.path.realpath(tool), stat.S_IFREG)
    assert os.fspath(tool) in ledger.files
    assert ledger.probes[os.fspath(early / name)] is None, "a tool added here wins"
    assert ledger.probes[os.fspath(missing / name)] is None, "creating it is a change"
    # The search reads names, not listings: no searched directory is an input.
    assert not {os.fspath(early), os.fspath(late)} & set(ledger.directories)
    ledger.started_ns = time.time_ns() + 10 * 10**9
    # Windows also searches cwd. Both products stay outside that input root.
    output = transient / "app"
    output.write_bytes(b"x")
    record, reason = _write(transient, ledger, output)
    assert reason is None and _current(record, output)
    # An unrelated sibling, such as another published generation, selects
    # nothing new and leaves the record current.
    (early / "unrelated").write_bytes(b"")
    (late / "sibling-generation").mkdir()
    assert _current(record, output)
    shadow = early / name
    shutil.copyfile(tool, shadow)
    shadow.chmod(0o755)
    assert not _current(record, output)


@pytest.mark.usefixtures("fresh_process")
def test_a_program_started_by_path_records_only_that_name(
    tmp_path: Path, transient: Path
) -> None:
    # A compiler generation runs by absolute path from a content-addressed
    # directory. Publishing a sibling there cannot select another program.
    from tests.executable_test_support import native_executable_donor

    generation = tmp_path / "generations" / "0123"
    generation.mkdir(parents=True)
    tool = generation / ("tool.exe" if os.name == "nt" else "tool")
    shutil.copyfile(native_executable_donor(), tool)
    tool.chmod(0o755)
    with build_record.recording(transient) as ledger:
        input_report._report_program_selection(os.fspath(tool), {}, tmp_path)
    assert os.fspath(tool) in ledger.files
    assert os.fspath(generation) not in ledger.directories
    assert os.fspath(generation) not in ledger.racy_inputs()
    ledger.started_ns = time.time_ns() + 10 * 10**9
    output = transient / "app"
    output.write_bytes(b"x")
    record, reason = _write(transient, ledger, output)
    assert reason is None and _current(record, output)
    (generation / "sibling").write_bytes(b"")
    assert _current(record, output)
    tool.write_bytes(tool.read_bytes() + b"changed")
    assert not _current(record, output), "the started image is still an input"


def _in_fresh_interpreter(function, *args) -> None:
    with ProcessPoolExecutor(
        max_workers=1, mp_context=multiprocessing.get_context("spawn")
    ) as pool:
        pool.submit(function, *args).result()


def test_observations_skip_excluded_roots_and_keep_bytecode_and_source(
    tmp_path: Path,
) -> None:
    _in_fresh_interpreter(_check_bytecode_observations, tmp_path)


def _check_bytecode_observations(tmp_path: Path) -> None:
    kept = tmp_path / "src" / "a.py"
    cached = tmp_path / "cache" / "entry"
    bytecode = tmp_path / "src" / "__pycache__" / "a.cpython-312.pyc"
    for path in (kept, cached, bytecode):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("", encoding="utf-8")
    ledger = _future_ledger()
    # The hook maps caches without a prefix; the compiler code after it
    # imports under the run's own prefix, never beside the checkout's sources.
    previous_prefix, sys.pycache_prefix = sys.pycache_prefix, None
    input_report._SINK = ledger
    try:
        for path in (cached, bytecode):
            input_report._audit_hook("open", (os.fspath(path), "r", 0))
    finally:
        input_report._SINK = None
        sys.pycache_prefix = previous_prefix
    build_record.resolve_observed(ledger, (tmp_path / "cache",))
    assert set(ledger.files) == {os.fspath(kept), os.fspath(bytecode)}


@pytest.mark.parametrize(
    "start_method",
    sorted({"spawn", *(["fork"] if sys.platform != "win32" else [])}),
)
@pytest.mark.usefixtures("fresh_process")
def test_worker_reads_and_reports_merge_into_the_parent_ledger(
    tmp_path: Path, start_method: str, transient: Path
) -> None:
    data = tmp_path / "worker-input.txt"
    data.write_text("payload", encoding="utf-8")
    reported = tmp_path / "worker-reported.toml"
    reported.write_text("x = 1\n", encoding="utf-8")
    with build_record.recording(transient) as ledger:
        with ProcessPoolExecutor(
            max_workers=1,
            mp_context=multiprocessing.get_context(start_method),
            initializer=input_report.worker_initializer,
            initargs=(input_report.worker_log_dir(),),
        ) as pool:
            assert pool.submit(Path.read_text, data).result() == "payload"
            pool.submit(input_report.report_data_file, reported).result()
    assert ("file", os.fspath(data)) in ledger.observed
    assert os.fspath(reported) in ledger.files, "a worker's explicit report"
    assert ledger.probes[os.fspath(reported)] is not None
    assert not ledger.refusals


@pytest.mark.usefixtures("fresh_process")
def test_a_lost_worker_fact_refuses_the_record(tmp_path: Path, transient: Path) -> None:
    with build_record.recording(transient) as ledger:
        log_dir = input_report.worker_log_dir()
        assert log_dir is not None
        (Path(log_dir) / "4242.jsonl.failed").write_text("", encoding="utf-8")
        (Path(log_dir) / "4243.jsonl").write_text('["file"]\n', encoding="utf-8")
    assert len(ledger.refusals) == 2


@pytest.mark.usefixtures("fresh_process")
def test_only_a_process_first_build_may_record() -> None:
    # An earlier build warms process-global caches whether or not it was
    # eligible for a record.
    assert build_record.enter_build()
    assert not build_record.enter_build()


@pytest.mark.parametrize("extended_side", ["neither", "observed", "products"])
def test_only_named_products_are_excluded_and_explicit_inputs_win(
    tmp_path: Path, extended_side: str
) -> None:
    if extended_side != "neither" and os.name != "nt":
        pytest.skip("Windows verbatim path spelling")

    def observed(path: Path) -> str:
        return (
            "\\\\?\\" + str(path).upper() if extended_side == "observed" else str(path)
        )

    def selected(path: Path) -> Path:
        return (
            Path("\\\\?\\" + str(path).upper()) if extended_side == "products" else path
        )

    # Existing product custody owns the scratch root and exact published file;
    # its parent and explicitly reported inputs never become implicit products.
    source = tmp_path / "project" / "config.toml"
    scratch = tmp_path / "scratch"
    product = scratch / "object.o"
    sibling = tmp_path / "scratch-sibling" / "config.toml"
    output = tmp_path / "out" / "app"
    for path in (source, product, sibling, output):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("", encoding="utf-8")
    ledger = _future_ledger()
    ledger.observed |= {
        ("file", observed(source)),
        ("file", observed(product)),
        ("file", observed(sibling)),
        ("file", observed(output)),
        ("directory", observed(source.parent)),
        ("directory", observed(scratch)),
    }
    build_record.resolve_observed(
        ledger, (selected(scratch),), published_outputs=(selected(output),)
    )
    assert set(ledger.files) == {observed(source), observed(sibling)}
    assert set(ledger.directories) == {observed(source.parent)}

    explicit = _future_ledger()
    explicit.file(output, input_report.stat_token(output), None)
    explicit.file(product, input_report.stat_token(product), None)
    explicit.observed = ledger.observed.copy()
    build_record.resolve_observed(
        explicit, (selected(scratch),), published_outputs=(selected(output),)
    )
    assert {os.fspath(output), os.fspath(product)} <= explicit.files.keys()


@pytest.mark.parametrize("extended_side", ["neither", "observed", "products"])
@pytest.mark.parametrize("output_name", ["app", "MixedCase.exe"])
def test_the_outputs_publication_custody_is_a_product(
    tmp_path: Path, extended_side: str, output_name: str
) -> None:
    if extended_side != "neither" and os.name != "nt":
        pytest.skip("Windows verbatim path spelling")
    from molt import artifact_publication, file_publication

    output = tmp_path / "out" / output_name
    output.parent.mkdir()
    output.write_bytes(b"binary")
    receipt = artifact_publication.publication_receipt_path(output)
    receipt.write_text("{}", encoding="utf-8")
    other_receipt = artifact_publication.publication_receipt_path(
        output.parent / "other"
    )
    other_receipt.write_text("{}", encoding="utf-8")
    # A stage and a journal the publication created and removed again.
    stage = file_publication.staged_file_path(output, purpose="stage")
    receipt_stage = file_publication.staged_file_path(receipt)
    journal = output.parent / f".molt-artifact-publication-{'0' * 32}.json"
    listed_directory = os.fspath(output.parent)
    ledger = _future_ledger()
    ledger.observed |= {
        ("file", os.fspath(receipt)),
        ("file", os.fspath(stage)),
        ("file", os.fspath(receipt_stage)),
        ("file", os.fspath(journal)),
        ("file", os.fspath(output.parent / ".molt-artifact-publication.lock")),
        ("file", os.fspath(other_receipt)),
        # An independent listing, outside the publication's scoped scan.
        ("directory", listed_directory),
    }
    if extended_side == "observed":
        ledger.observed = {
            (kind, "\\\\?\\" + name.upper()) for kind, name in ledger.observed
        }
        other_receipt = Path("\\\\?\\" + str(other_receipt).upper())
        listed_directory = "\\\\?\\" + listed_directory.upper()
    selected_output = (
        Path("\\\\?\\" + str(output).upper()) if extended_side == "products" else output
    )
    build_record.resolve_observed(ledger, (), published_outputs=(selected_output,))
    # Another destination's receipt and an independent listing stay inputs.
    assert set(ledger.files) == {os.fspath(other_receipt)}
    assert set(ledger.directories) == {listed_directory}
    assert ledger.probes == {}

    # A reader that consumes the directory reports it, and that report stays.
    explicit = _future_ledger()
    explicit.directory(output.parent, input_report.stat_token(output.parent))
    explicit.observed = {("directory", os.fspath(output.parent))}
    build_record.resolve_observed(explicit, (), published_outputs=(selected_output,))
    assert set(explicit.directories) == {os.fspath(output.parent)}


@pytest.mark.usefixtures("fresh_process")
def test_mkdir_and_failed_write_attempts_never_own_existing_inputs(
    tmp_path: Path, transient: Path
) -> None:
    source = tmp_path / "project" / "config.toml"
    source.parent.mkdir()
    source.write_text("version = 1\n", encoding="utf-8")
    with build_record.recording(transient) as ledger:
        assert source.read_text(encoding="utf-8") == "version = 1\n"
        os.listdir(source.parent)
        source.parent.mkdir(parents=True, exist_ok=True)
        with pytest.raises(FileExistsError):
            source.parent.mkdir()
        with pytest.raises((IsADirectoryError, PermissionError)):
            source.parent.open("w").close()
    build_record.resolve_observed(ledger, ())
    assert os.fspath(source) in ledger.files
    assert os.fspath(source.parent) in ledger.directories


@pytest.mark.skipif(
    os.mkdir not in os.supports_dir_fd, reason="mkdir dir_fd unavailable"
)
@pytest.mark.usefixtures("fresh_process")
def test_mkdir_relative_to_descriptor_does_not_exclude_a_cwd_decoy(
    tmp_path, monkeypatch, transient
):
    actual = tmp_path / "actual"
    decoy = tmp_path / "decoy"
    for root in (actual, decoy):
        (root / "existing").mkdir(parents=True)
    source = decoy / "existing" / "config"
    source.write_text("input", encoding="utf-8")
    monkeypatch.chdir(decoy)
    descriptor = os.open(actual, os.O_RDONLY)
    try:
        with build_record.recording(transient) as ledger:
            source.read_text(encoding="utf-8")
            with pytest.raises(FileExistsError):
                os.mkdir("existing", dir_fd=descriptor)
        build_record.resolve_observed(ledger, ())
        assert os.fspath(source) in ledger.files
    finally:
        os.close(descriptor)


@pytest.mark.parametrize(
    "mode", ["r+", "a+", "a", "read-then-write", "os-rdwr", "os-append"]
)
@pytest.mark.usefixtures("fresh_process")
def test_updates_preserve_input_reads_and_refuse_racy_records(
    tmp_path, mode, transient
):
    source = tmp_path / "input"
    source.write_text("before", encoding="utf-8")
    with build_record.recording(transient) as ledger:
        if mode.startswith("os-"):
            flags = os.O_RDWR if mode == "os-rdwr" else os.O_WRONLY | os.O_APPEND
            descriptor = os.open(source, flags)
            try:
                os.write(descriptor, b"after")
            finally:
                os.close(descriptor)
        else:
            if mode == "read-then-write":
                source.read_text(encoding="utf-8")
                mode = "w"
            with source.open(mode, encoding="utf-8") as handle:
                handle.write("after")
    build_record.resolve_observed(ledger, ())
    assert os.fspath(source) in ledger.files
    output = tmp_path / "app"
    output.write_bytes(b"binary")
    assert _write(tmp_path, ledger, output)[1] is not None


_EXISTING = b"existing bytes"
_ACCESS = {"rdonly": os.O_RDONLY, "wronly": os.O_WRONLY, "rdwr": os.O_RDWR}
_EXTRA = {
    "plain": 0,
    "append": os.O_APPEND,
    "trunc": os.O_TRUNC,
    "creat": os.O_CREAT,
    # O_EXCL without O_CREAT creates nothing, so the open still reads the old
    # bytes: Linux and macOS ignore it on a regular file, and the Windows CRT
    # applies _O_EXCL only with _O_CREAT.
    "excl": os.O_EXCL,
    "creat-trunc": os.O_CREAT | os.O_TRUNC,
    "creat-excl": os.O_CREAT | os.O_EXCL,
    "append-creat-trunc": os.O_APPEND | os.O_CREAT | os.O_TRUNC,
}


def _reads_or_appends_to_old_bytes(path: Path, flags: int) -> bool:
    """Ask the OS about one open of a file that holds bytes: does the
    descriptor read those bytes, or does its append keep them in the file?

    Each target specifies every outcome asked here. Only an exclusive create
    refuses the open (EEXIST), and only a write-only descriptor refuses the
    read (EBADF, which the Windows CRT also documents for a descriptor that
    is not open for reading).
    """
    path.write_bytes(_EXISTING)
    try:
        descriptor = os.open(path, flags | getattr(os, "O_BINARY", 0), 0o600)
    except FileExistsError:
        assert flags & (os.O_CREAT | os.O_EXCL) == os.O_CREAT | os.O_EXCL
        return False
    try:
        try:
            reads = os.read(descriptor, len(_EXISTING)) == _EXISTING
        except OSError as error:
            assert error.errno == errno.EBADF
            assert flags & (os.O_WRONLY | os.O_RDWR) == os.O_WRONLY
            reads = False
        appends = bool(flags & os.O_APPEND) and path.read_bytes() == _EXISTING
        return reads or appends
    finally:
        os.close(descriptor)


@pytest.mark.parametrize("extra", sorted(_EXTRA))
@pytest.mark.parametrize("access", sorted(_ACCESS))
def test_an_open_is_a_read_exactly_when_it_can_read_or_append_to_old_bytes(
    tmp_path: Path, access: str, extra: str
) -> None:
    flags = _ACCESS[access] | _EXTRA[extra]
    classified = input_report._reads_existing_content(flags)
    if access == "rdonly" and flags & os.O_TRUNC:
        # No target specifies this open, so the OS is no oracle: POSIX leaves
        # O_RDONLY|O_TRUNC undefined (macOS and Linux truncate), and Windows
        # maps it to TRUNCATE_EXISTING, which CreateFile documents only with
        # write access. A read stays the safe side.
        assert classified
    else:
        assert classified == _reads_or_appends_to_old_bytes(tmp_path / "file", flags)


def test_the_open_classifier_reads_no_module_attribute(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The audit hook classifies inside every open(). On CPython 3.15 a module
    attribute miss there (O_PATH is absent on macOS) loads a lazy submodule,
    an import inside an "open" audit event, and the interpreter aborts. The
    classifier therefore reads only flags bound at import."""

    class NoAttributes:
        def __getattr__(self, name: str) -> object:
            raise AssertionError(f"audit hook read os.{name}")

    expected = {
        flags: input_report._reads_existing_content(flags)
        for flags in (
            os.O_RDONLY,
            os.O_WRONLY,
            os.O_RDWR | os.O_APPEND,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL,
            os.O_RDWR | os.O_TRUNC,
        )
    }
    monkeypatch.setattr(input_report, "os", NoAttributes())
    assert {
        flags: input_report._reads_existing_content(flags) for flags in expected
    } == expected


@pytest.mark.usefixtures("fresh_process")
def test_an_open_event_without_int_flags_refuses_the_record(
    tmp_path: Path, transient: Path
) -> None:
    # Every CPython "open" event carries int flags, so no CPython producer
    # reaches this. An unknown producer's event refuses instead of dropping
    # a read the classifier cannot judge.
    with build_record.recording(transient) as ledger:
        sys.audit("open", os.fspath(tmp_path / "input"), "r", None)
    (refusal,) = ledger.refusals
    assert refusal.startswith(
        f"unobservable open event on {os.fspath(tmp_path / 'input')!r}: TypeError: "
    ), refusal


def test_an_unnamed_temporary_file_is_no_read(tmp_path: Path) -> None:
    if sys.platform != "linux":
        pytest.skip("O_TMPFILE is Linux-only")
    flags = os.O_RDWR | os.O_TMPFILE
    descriptor = os.open(tmp_path, flags, 0o600)
    try:
        assert os.read(descriptor, 1) == b""
    finally:
        os.close(descriptor)
    assert not input_report._reads_existing_content(flags)


@pytest.mark.usefixtures("fresh_process")
def test_a_removed_temporary_file_adds_no_input(
    tmp_path: Path, transient: Path
) -> None:
    # HF-250: a guard captures its child's output in `tempfile.TemporaryFile`
    # inside its scratch lease and removes the lease before the build records.
    # Each removed capture left the lease's parent as a changing directory
    # input, so no unchanged rebuild was ever recorded.
    lease = tmp_path / "scratch" / "lease"
    lease.mkdir(parents=True)
    source = tmp_path / "project" / "removed" / "config"
    source.parent.mkdir(parents=True)
    source.write_text("input", encoding="utf-8")
    with build_record.recording(transient) as ledger:
        with tempfile.TemporaryFile(dir=lease) as capture:
            capture.write(b"child output")
            capture.seek(0)
            assert capture.read() == b"child output"
        assert source.read_text(encoding="utf-8") == "input"
    shutil.rmtree(lease)
    shutil.rmtree(source.parent)
    build_record.resolve_observed(ledger, ())
    # A removed real read still makes its surviving parent an input.
    assert os.fspath(source.parent.parent) in ledger.directories
    assert os.fspath(lease.parent) not in ledger.directories
    recorded = (*ledger.files, *ledger.directories, *ledger.probes)
    assert not [name for name in recorded if name.startswith(os.fspath(lease))]


@pytest.mark.parametrize("payload", [None, False, True, 0, 1.5, "text", [], [1, {}]])
def test_non_record_values_miss_without_failing_builds(
    tmp_path: Path, payload: object
) -> None:
    import msgspec

    _source, _tool, output, record = _fixture(tmp_path)
    record.write_bytes(msgspec.msgpack.encode(payload))
    assert isinstance(launcher_check(record, KEY), str)


@pytest.mark.parametrize("field", ["files", "directories", "probes", "listings"])
@pytest.mark.parametrize(
    "value", [None, False, 42, "text", [None], [[2**40, [], None]], [[2**31, 0]]]
)
def test_malformed_record_collections_miss_without_raising(tmp_path, field, value):
    _source, _tool, output, record = _fixture(tmp_path)

    def replace(raw: list[object]) -> list[object]:
        raw[_field(field)] = value
        return raw

    _rewrite_raw(record, replace)
    assert isinstance(launcher_check(record, KEY), str)


def test_excessively_nested_record_misses(tmp_path: Path) -> None:
    _source, _tool, output, record = _fixture(tmp_path)
    record.write_bytes(b"\x91" * 2_000 + b"\x00")
    assert isinstance(launcher_check(record, KEY), str)


@pytest.mark.skipif(not hasattr(os, "fork"), reason="fork unavailable")
def test_forked_reporter_does_not_inherit_another_threads_locked_mutex(tmp_path):
    from tests.process_guard_common import run_guarded_test_process

    script = """
import os, signal, sys, threading, time
from molt import input_report
input_report._WORKER_LOG_DIR = sys.argv[1]
held, release = threading.Event(), threading.Event()
def hold():
    with input_report._REPORTED_LOCK:
        held.set()
        release.wait()
thread = threading.Thread(target=hold)
thread.start()
assert held.wait(2)
child = os.fork()
if child == 0:
    input_report.report_data_file(sys.argv[2])
    os._exit(0)
try:
    deadline = time.monotonic() + 2
    while True:
        finished, status = os.waitpid(child, os.WNOHANG)
        if finished:
            assert os.waitstatus_to_exitcode(status) == 0
            break
        if time.monotonic() >= deadline:
            os.kill(child, signal.SIGKILL)
            os.waitpid(child, 0)
            raise AssertionError('forked reporter retained a locked parent mutex')
        time.sleep(0.01)
finally:
    release.set()
    thread.join(2)
"""
    log_root = tmp_path / "worker-logs"
    log_root.mkdir()
    data = tmp_path / "input"
    data.write_bytes(b"input")
    child = run_guarded_test_process(
        [sys.executable, "-c", script, str(log_root), str(data)], timeout=15
    )
    assert child.returncode == 0, child.stderr
    reports = list(log_root.glob("*.jsonl"))
    assert len(reports) == 1
    entries = [
        json.loads(line) for line in reports[0].read_text(encoding="utf-8").splitlines()
    ]
    assert any(entry[:2] == ["file", str(data)] for entry in entries)


def test_vanished_observations_become_probes_with_their_parent(tmp_path: Path) -> None:
    failed = tmp_path / "src" / "never_existed.cfg"
    failed.parent.mkdir()
    ledger = _future_ledger()
    ledger.observed.add(("file", os.fspath(failed)))
    build_record.resolve_observed(ledger, ())
    assert ledger.probes[os.fspath(failed)] is None, "a failed lookup is an absence"
    assert os.fspath(failed.parent) in ledger.directories, (
        "a removal during the build changes the parent, which the racy rule sees"
    )
    assert not ledger.refusals


@pytest.mark.parametrize("kind", ["file", "directory"])
def test_nested_failed_observations_keep_each_probe_and_the_existing_boundary(
    tmp_path: Path, kind: str
) -> None:
    output = tmp_path / "app"
    output.write_bytes(b"binary")
    failed = tmp_path / "missing" / "nested" / "input"
    # Publication changes its own product directory, not this input boundary.
    build_record.record_path(tmp_path / "state", KEY).parent.mkdir(parents=True)
    ledger = _future_ledger()
    ledger.observed.add((kind, os.fspath(failed)))
    build_record.resolve_observed(ledger, ())
    assert set(ledger.probes) == {
        os.fspath(failed),
        os.fspath(failed.parent),
        os.fspath(failed.parent.parent),
    }
    assert all(value is None for value in ledger.probes.values())
    assert set(ledger.directories) == {os.fspath(tmp_path)}
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None and _current(record, output)
    failed.parent.mkdir(parents=True)
    if kind == "file":
        failed.write_bytes(b"new input")
    else:
        failed.mkdir()
    assert not _current(record, output), "a previously absent lookup now resolves"


def test_removed_nested_input_keeps_a_racy_boundary_even_with_explicit_probes(
    tmp_path: Path,
) -> None:
    import shutil

    output = tmp_path / "app"
    output.write_bytes(b"binary")
    failed = tmp_path / "existing" / "nested" / "input"
    failed.parent.mkdir(parents=True)
    failed.write_bytes(b"input that was read then removed")
    before = input_report.stat_token(tmp_path)
    assert before is not None
    # The start/racy threshold admits the ancestor generation before removal,
    # and must reject the actual generation produced by the subtree removal.
    ledger = build_record.InputLedger(
        before.ctime_ns + build_record.DIGEST_RACY_WINDOW_NS + 1
    )
    shutil.rmtree(tmp_path / "existing")
    after = input_report.stat_token(tmp_path)
    assert after is not None and after.ctime_ns > before.ctime_ns
    ledger.probe(failed, None)
    ledger.probe(failed.parent, None)
    ledger.observed.add(("file", os.fspath(failed)))
    build_record.resolve_observed(ledger, ())
    assert not ledger.refusals, "the lookup itself is fully reportable"
    assert os.fspath(tmp_path) in ledger.directories
    assert _write(tmp_path, ledger, output)[1] == (
        f"input changed after the recording process started: {tmp_path}"
    )


def test_failed_traversal_records_a_regular_file_boundary_as_a_file(
    tmp_path: Path,
) -> None:
    output = tmp_path / "app"
    output.write_bytes(b"binary")
    boundary = tmp_path / "not-a-directory"
    boundary.write_bytes(b"blocking file")
    failed = boundary / "nested" / "input"
    ledger = _future_ledger()
    ledger.observed.add(("file", os.fspath(failed)))
    build_record.resolve_observed(ledger, ())
    assert set(ledger.files) == {os.fspath(boundary)}
    assert ledger.directories == {}
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None and _current(record, output)
    boundary.unlink()
    failed.parent.mkdir(parents=True)
    failed.write_bytes(b"now reachable")
    assert not _current(record, output)


def test_failed_lookup_refuses_an_existing_boundary_without_a_change_token(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output = tmp_path / "app"
    output.write_bytes(b"binary")
    failed = tmp_path / "missing" / "nested" / "input"
    ledger = _future_ledger()
    ledger.observed.add(("file", os.fspath(failed)))
    real_stat = build_record.stat_token

    def without_boundary_token(path, metadata=None):
        if os.fspath(path) == os.fspath(tmp_path):
            return None
        return real_stat(path, metadata)

    monkeypatch.setattr(build_record, "stat_token", without_boundary_token)
    build_record.resolve_observed(ledger, ())
    assert ledger.refusals == [f"unreportable lookup generation {tmp_path}"]
    assert _write(tmp_path, ledger, output)[1] == ledger.refusals[0]


@pytest.mark.skipif(
    os.name == "nt" or (hasattr(os, "geteuid") and os.geteuid() == 0),
    reason="requires POSIX search permissions for an unprivileged process",
)
def test_permission_failure_keeps_its_exact_probe_and_directory_boundary(
    tmp_path: Path,
) -> None:
    import errno

    output = tmp_path / "app"
    output.write_bytes(b"binary")
    boundary = tmp_path / "denied"
    boundary.mkdir()
    failed = boundary / "input"
    boundary.chmod(0)
    try:
        ledger = _future_ledger()
        ledger.observed.add(("file", os.fspath(failed)))
        build_record.resolve_observed(ledger, ())
        assert ledger.probes[os.fspath(failed)] == ("", errno.EACCES)
        assert set(ledger.directories) == {os.fspath(boundary)}
        record, reason = _write(tmp_path, ledger, output)
        assert reason is None and _current(record, output)
        boundary.chmod(0o700)
        assert not _current(record, output), "permission restoration changes the lookup"
    finally:
        boundary.chmod(0o700)


def test_sibling_failed_lookups_reuse_only_completed_ancestor_chains(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    parent = tmp_path.joinpath(*(f"missing-{i}" for i in range(24)))
    siblings = [parent / f"input-{i}" for i in range(32)]
    ledger = _future_ledger()
    for name in siblings:
        ledger.probe(name, None)
        ledger.observed.add(("file", os.fspath(name)))
    real_stat = build_record.stat_token
    calls: dict[str, int] = {}

    def count_subject_stat(path, metadata=None):
        name = os.fspath(path)
        if name == os.fspath(tmp_path) or name.startswith(os.fspath(tmp_path) + os.sep):
            calls[name] = calls.get(name, 0) + 1
        return real_stat(path, metadata)

    monkeypatch.setattr(build_record, "stat_token", count_subject_stat)
    build_record.resolve_observed(ledger, ())
    assert not ledger.refusals
    assert set(ledger.directories) == {os.fspath(tmp_path)}
    assert len(calls) == 32 + 24 + 1
    assert max(calls.values()) == 1, "shared missing ancestors are traversed once"
    assert len(ledger.probes) == 32 + 24


@pytest.mark.parametrize("transition", ["directory", "lookup"])
def test_repeated_equal_facts_are_accepted_but_changed_facts_refuse(
    tmp_path: Path, transition: str
) -> None:
    subject = tmp_path / "subject"
    subject.mkdir()
    ledger = _future_ledger()

    def report():
        if transition == "directory":
            token = input_report.stat_token(subject)
            assert token is not None
            ledger.directory(subject, token)
        else:
            ledger.probe(
                subject / "child", input_report.resolved_probe(subject / "child")
            )

    report()
    report()
    assert ledger.refusals == []
    child = subject / "child"
    child.mkdir()
    # NTFS may defer directory timestamp propagation or coalesce rapid
    # namespace changes. This cell tests the ledger's conflict protocol;
    # explicitly select distinct observable directory generations.
    changed = subject.stat().st_mtime_ns + 5 * 10**9
    if transition == "directory":
        os.utime(subject, ns=(changed, changed))
    report()
    report()
    expected = f"{'directory' if transition == 'directory' else 'lookup'} changed during the build: {subject if transition == 'directory' else child}"
    assert ledger.refusals == [expected]
    child.rmdir()
    if transition == "directory":
        os.utime(subject, ns=(changed + 10**9, changed + 10**9))
    report()
    report()
    assert ledger.refusals == [expected, expected], (
        "restoring the first outcome cannot erase a conflict"
    )


def test_probe_conflicts_keep_prior_refusals_and_distinguish_absence_from_no_fact(
    tmp_path: Path,
) -> None:
    import errno

    subject = tmp_path / "probe"
    ledger = _future_ledger()
    ledger.refuse("prior refusal")
    outcomes = [None, ("", errno.EACCES), ("", errno.ELOOP), None]
    for index, outcome in enumerate(outcomes):
        ledger.probe(subject, outcome)
        ledger.probe(subject, outcome)
        assert (
            ledger.refusals
            == ["prior refusal"]
            + [f"lookup changed during the build: {subject}"] * index
        )
    assert ledger.probes[os.fspath(subject)] is None


def test_an_unreportable_directory_keeps_its_original_fact_and_refusal(
    tmp_path: Path,
) -> None:
    ledger = _future_ledger()
    token = input_report.stat_token(tmp_path)
    assert token is not None
    ledger.directory(tmp_path, token)
    ledger.directory(tmp_path, None)
    assert ledger.directories[os.fspath(tmp_path)] == token
    assert ledger.refusals == [f"unreportable directory {tmp_path}"]


def test_unused_records_are_trimmed(tmp_path: Path) -> None:
    root = build_record.record_path(tmp_path, "a" * 64).parent.parent
    old = build_record.record_path(tmp_path, "a" * 64)
    new = build_record.record_path(tmp_path, "b" * 64)
    for path in (old, new):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("{}", encoding="utf-8")
    _age(old, 8 * 24 * 3600)
    build_record.trim_if_due(root)
    assert not old.exists() and new.exists()
    _age(new, 8 * 24 * 3600)
    build_record.trim_if_due(root)
    assert new.exists(), "trimming runs at most once an hour"


@pytest.mark.usefixtures("fresh_process")
def test_record_trimming_preserves_live_and_unproven_transient_allocations(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    records = build_record.record_path(tmp_path, "a" * 64).parent.parent
    transient = build_record.transient_root(tmp_path)
    abandoned = transient / "build-unproven"
    abandoned.mkdir(parents=True)
    abandoned_payload = abandoned / "worker-output"
    abandoned_payload.write_text("writer custody is unknown", encoding="utf-8")
    old_record = build_record.record_path(tmp_path, "a" * 64)
    old_record.parent.mkdir(parents=True)
    old_record.write_text("{}", encoding="utf-8")
    with build_record.recording(transient):
        import tempfile

        live = Path(tempfile.gettempdir()).parent
        payload = live / "worker-output"
        payload.write_text("live writer", encoding="utf-8")
        # A clock jump makes even the active allocation look expired. The
        # cache record may be retired, but neither scratch has closure proof.
        later = time.time_ns() + 8 * 24 * 3600 * 1_000_000_000
        with monkeypatch.context() as clock:
            clock.setattr(build_record.time, "time_ns", lambda: later)
            build_record.trim_if_due(records)
        assert not old_record.exists()
        assert payload.read_text(encoding="utf-8") == "live writer"
        assert (
            abandoned_payload.read_text(encoding="utf-8") == "writer custody is unknown"
        )
        payload.write_text("writer can continue", encoding="utf-8")
    assert not live.exists(), "scope exit cleans its own completed allocation"
    assert abandoned_payload.read_text(encoding="utf-8") == "writer custody is unknown"


@pytest.mark.usefixtures("fresh_process")
def test_recording_does_not_delete_a_replacement_allocation(
    tmp_path: Path, transient: Path
) -> None:
    moved = tmp_path / "original-allocation"
    with pytest.raises(ValueError, match="temporary directory allocation changed"):
        with build_record.recording(transient):
            import tempfile

            allocated = Path(tempfile.gettempdir()).parent
            allocated.rename(moved)
            allocated.mkdir()
            replacement = allocated / "payload"
            replacement.write_text("another allocation", encoding="utf-8")
    assert replacement.read_text(encoding="utf-8") == "another allocation"
    assert moved.is_dir()


@pytest.mark.parametrize("with_products", [False, True])
def test_a_hit_refreshes_its_record_for_trimming(
    tmp_path: Path, with_products: bool
) -> None:
    _source, _tool, output, record = _fixture(tmp_path)
    products = [output]
    if with_products:
        manifest = output.with_suffix(".json")
        manifest.write_bytes(b'{"module": "app"}')
        ledger = _future_ledger()
        ledger.build_products(
            {
                "consumer": str(output),
                "products": {"wasm": str(output), "manifest": str(manifest)},
            }
        )
        record, reason = _write(tmp_path, ledger, output)
        assert reason is None
        products.append(manifest)
    published = [input_report.stat_token(product) for product in products]
    _age(record, 2 * 3600)
    aged = record.stat().st_mtime_ns
    assert _current(record, output)
    assert record.stat().st_mtime_ns > aged
    assert [input_report.stat_token(product) for product in products] == published
    assert _current(record, output), "retention refresh must preserve the next hit"


def test_the_recorder_stays_outside_the_frontend_fingerprint() -> None:
    # Frontend cache keys commit to the declared producer sources. Readers
    # import only the reporting leaf, which the declaration classifies as
    # reporting, so neither it nor the recorder invalidates lowered modules.
    from molt.cli.cache_fingerprints import (
        _FRONTEND_COMPILER_INPUTS,
        _FrontendInputRole,
        _compiler_root,
        _frontend_semantic_tooling_sources,
    )

    names = {
        path.name for path in _frontend_semantic_tooling_sources(_compiler_root()).paths
    }
    assert _FRONTEND_COMPILER_INPUTS["input_report.py"] is _FrontendInputRole.REPORTING
    assert not {"input_report.py", "build_record.py"} & names


def _execute_cached_fixture(source: Path) -> int:
    spec = importlib.util.spec_from_file_location("record_bytecode_fixture", source)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.VALUE


def _worker_execute_cached_fixture(source: Path, prefix: str) -> int:
    sys.pycache_prefix = prefix
    return _execute_cached_fixture(source)


@pytest.mark.parametrize("prefixed", [False, True])
@pytest.mark.parametrize("changed", ["bytecode", "source"])
def test_actual_cached_code_and_source_both_bind_the_record(
    tmp_path: Path, prefixed: bool, changed: str
) -> None:
    _in_fresh_interpreter(_check_cached_code_and_source, tmp_path, prefixed, changed)


def _check_cached_code_and_source(tmp_path: Path, prefixed: bool, changed: str) -> None:
    previous_prefix = sys.pycache_prefix
    fixture_prefix = str(tmp_path / "product-cache") if prefixed else None
    sys.pycache_prefix = fixture_prefix
    source = tmp_path / "subject.py"
    source.write_text("VALUE = 11\n", encoding="utf-8")
    donor = tmp_path / "donor.py"
    donor.write_text("VALUE = 22\n", encoding="utf-8")
    source_stat = source.stat()
    os.utime(donor, ns=(source_stat.st_atime_ns, source_stat.st_mtime_ns))
    cache = Path(importlib.util.cache_from_source(str(source)))
    py_compile.compile(
        str(source),
        cfile=str(cache),
        doraise=True,
        invalidation_mode=py_compile.PycInvalidationMode.TIMESTAMP,
    )
    ledger = _future_ledger()
    input_report.install_sink(ledger, str(tmp_path / "unused-worker-log"))
    try:
        assert _execute_cached_fixture(source) == 11
    finally:
        input_report.remove_sink()
        # The compiler code below imports under the run's own prefix.
        sys.pycache_prefix = previous_prefix
    # The existing product exclusion may cover a shared cache. Actual observed
    # bytecode is an explicit potential input and cannot be discarded with it.
    build_record.resolve_observed(ledger, (cache.parent,))
    ambiguous = os.name == "nt" and prefixed
    assert str(cache) in ledger.files
    assert ("file", str(cache)) in ledger.observed
    if ambiguous:
        assert any("bytecode source drive is ambiguous" in r for r in ledger.refusals)
        assert ("file", str(source)) not in ledger.observed
    else:
        assert str(source) in ledger.files
        assert ("file", str(source)) in ledger.observed
    output = tmp_path / "app"
    output.write_bytes(b"11")
    record, reason = _write(tmp_path, ledger, output)
    if ambiguous:
        assert reason is not None and not record.exists()
    else:
        assert reason is None and _current(record, output)
    if changed == "bytecode":
        # No pyc parser or forged header: equal-size/equal-mtime source files
        # produce caches accepted by ordinary CPython timestamp validation.
        py_compile.compile(
            str(donor),
            cfile=str(cache),
            dfile=str(source),
            doraise=True,
            invalidation_mode=py_compile.PycInvalidationMode.TIMESTAMP,
        )
        assert source.read_text(encoding="utf-8") == "VALUE = 11\n"
        sys.pycache_prefix = fixture_prefix
        try:
            assert _execute_cached_fixture(source) == 22
        finally:
            sys.pycache_prefix = previous_prefix
    else:
        source.write_text("VALUE = 33\n", encoding="utf-8")
    assert not _current(record, output)


def test_a_build_that_writes_its_own_bytecode_records_it_current(
    tmp_path: Path,
) -> None:
    _in_fresh_interpreter(_check_own_bytecode_write, tmp_path)


def _check_own_bytecode_write(tmp_path: Path) -> None:
    # HF-1117: a first import read an absent cache (a lookup), compiled the
    # source and wrote the cache, and the record refused it twice over: the
    # lookup changed, and the cache changed after the recording started.
    from molt.cli import command_record

    sys.dont_write_bytecode = False
    sys.pycache_prefix = str(tmp_path / "cache")
    source = tmp_path / "cold_subject.py"
    source.write_text("VALUE = 11\n", encoding="utf-8")
    cache = Path(importlib.util.cache_from_source(str(source)))
    time.sleep(0.01)
    ledger = _future_ledger()
    input_report.install_sink(ledger, str(tmp_path / "unused-worker-log"))
    try:
        spec = importlib.util.spec_from_file_location("cold_subject", source)
        assert spec is not None and spec.loader is not None
        module = importlib.util.module_from_spec(spec)
        sys.modules["cold_subject"] = module
        spec.loader.exec_module(module)
    finally:
        input_report.remove_sink()
    assert cache.is_file(), "the import wrote its cache during the build"
    # The recording started after the source was written, before the cache.
    written = (source.stat().st_ctime_ns, cache.stat().st_ctime_ns)
    assert written[0] < written[1]
    ledger.started_ns = sum(written) // 2 + build_record.DIGEST_RACY_WINDOW_NS
    command_record.report_executed_code(ledger)
    build_record.resolve_observed(ledger, ())
    output = tmp_path / "app"
    output.write_bytes(b"11")
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None, reason
    assert _current(record, output), "the next build loads the cache it bound"


def test_worker_reports_source_using_its_own_cache_prefix(
    tmp_path: Path, transient: Path
) -> None:
    _in_fresh_interpreter(_check_worker_cache_prefix, tmp_path, transient)


def _check_worker_cache_prefix(tmp_path: Path, transient: Path) -> None:
    source = tmp_path / "worker_subject.py"
    source.write_text("VALUE = 11\n", encoding="utf-8")
    worker_prefix = str(tmp_path / "worker-cache")
    sys.pycache_prefix = worker_prefix
    cache = Path(importlib.util.cache_from_source(str(source)))
    py_compile.compile(str(source), cfile=str(cache), doraise=True)
    sys.pycache_prefix = str(tmp_path / "parent-cache")
    with build_record.recording(transient) as ledger:
        with ProcessPoolExecutor(
            max_workers=1,
            mp_context=multiprocessing.get_context("spawn"),
            initializer=input_report.worker_initializer,
            initargs=(input_report.worker_log_dir(),),
        ) as pool:
            assert (
                pool.submit(
                    _worker_execute_cached_fixture, source, worker_prefix
                ).result()
                == 11
            )
    assert ("file", str(cache)) in ledger.observed
    assert str(cache) in ledger.files
    if os.name == "nt":
        assert any("bytecode source drive is ambiguous" in r for r in ledger.refusals)
        assert ("file", str(source)) not in ledger.observed
    else:
        assert ("file", str(source)) in ledger.observed
        assert str(source) in ledger.files
        assert not ledger.refusals


@pytest.mark.skipif(os.name != "nt", reason="CPython Windows cache layout")
def test_prefixed_cpython_cache_discards_source_drive(tmp_path):
    _in_fresh_interpreter(_check_prefixed_cache_discards_source_drive, tmp_path)


def _check_prefixed_cache_discards_source_drive(tmp_path):
    sys.pycache_prefix = str(tmp_path / "cache")
    first = importlib.util.cache_from_source(r"C:\same\subject.py")
    second = importlib.util.cache_from_source(r"D:\same\subject.py")
    assert first == second
    source = importlib.util.source_from_cache(first)
    assert not os.path.splitdrive(source)[0]


@pytest.mark.parametrize(
    "filename", ["sourceless.pyc", "malformed.cpython-312.bad-extra.pyc"]
)
def test_unmapped_bytecode_keeps_actual_input_without_guessing_source(
    tmp_path: Path, filename: str
) -> None:
    _in_fresh_interpreter(_check_unmapped_bytecode, tmp_path, filename)


def _check_unmapped_bytecode(tmp_path: Path, filename: str) -> None:
    previous_prefix, sys.pycache_prefix = sys.pycache_prefix, None
    path = tmp_path / filename
    path.write_bytes(b"bytecode")
    ledger = _future_ledger()
    input_report._SINK = ledger
    try:
        input_report._audit_hook("open", (str(path), "r", 0))
    finally:
        input_report._SINK = None
        sys.pycache_prefix = previous_prefix
    assert ledger.observed == {("file", str(path))}
    build_record.resolve_observed(ledger, (tmp_path,))
    assert set(ledger.files) == {str(path)}


@pytest.mark.parametrize("digests", [("a", "b"), ("a", "b", "a")])
def test_equal_metadata_conflicting_digests_permanently_refuse(tmp_path, digests):
    source = tmp_path / "source.py"
    source.write_bytes(b"x = 1\n")
    token = input_report.stat_token(source)
    assert token is not None
    ledger = _future_ledger()
    for digest in digests:
        ledger.file(source, token, digest * 64)
    observation = ledger.files[str(source)]
    assert observation.token == token
    assert observation.sha256 == "a" * 64, "retain the first observed generation"
    assert ledger.refusals, "A -> B -> A cannot erase the conflicting read"
    output = tmp_path / "app"
    output.write_bytes(b"binary")
    assert _write(tmp_path, ledger, output)[1] is not None


def test_unretired_publication_stage_refuses_a_build_record(
    tmp_path: Path, transient: Path
) -> None:
    from molt.file_publication import staged_file_path

    stage = staged_file_path(tmp_path / "product", purpose="oracle", suffix=".stage")
    stage.mkdir()
    with build_record.recording(transient) as ledger:
        input_report.report_build_stage(stage)
    build_record.resolve_observed(ledger, (transient,))
    assert ledger.refusals == [f"build stage still exists: {stage}"]


def test_missing_storage_placement_binds_only_its_own_path(
    tmp_path: Path, transient: Path
) -> None:
    from molt.default_paths import HOT_STATE_RECORD, hot_state

    placement = tmp_path / HOT_STATE_RECORD
    with build_record.recording(transient) as ledger:
        assert hot_state(tmp_path) is None
        assert ("file", str(placement)) not in ledger.observed
        assert ledger.probes[str(placement)] is None
        with pytest.raises(FileNotFoundError):
            placement.read_text(encoding="utf-8")
        assert ("file", str(placement)) in ledger.observed


def test_volume_health_probe_does_not_claim_a_directory_listing(
    tmp_path: Path, transient: Path
) -> None:
    from molt.disk_capacity import _read_one_entry

    path = tmp_path / "scratch"
    path.mkdir()
    (path / "example").touch()
    with build_record.recording(transient) as ledger:
        _read_one_entry(path)
        assert ("directory", str(path)) not in ledger.observed
        assert len(list(path.iterdir())) == 1
        assert ("directory", str(path)) in ledger.observed


def test_recent_custody_digest_is_not_a_consumed_read(tmp_path):
    source = tmp_path / "source.py"
    source.write_bytes(b"x = 1\n")
    started = current_process_started_ns()
    assert started is not None
    ledger = build_record.InputLedger(started)
    ledger.file(
        source,
        input_report.stat_token(source),
        hashlib.sha256(source.read_bytes()).hexdigest(),
    )
    assert ledger.files[str(source)].evidence == input_report.FileEvidence.CUSTODY
    assert str(source) in ledger.racy_inputs()
    output = tmp_path / "app"
    output.write_bytes(b"binary")
    assert _write(tmp_path, ledger, output)[1] is not None


def test_fresh_project_config_records_the_bytes_used(
    tmp_path: Path, transient: Path
) -> None:
    from molt.cli.config_resolution import _load_molt_config, _project_requires_python

    pyproject = tmp_path / "pyproject.toml"
    pyproject.write_bytes(b"[project]\rrequires-python = '>=3.12'\r")
    molt_config = tmp_path / "molt.toml"
    molt_config.write_bytes(b"[tool.molt.build]\r\nprofile = 'dev'\r\n")
    output = tmp_path / "app"
    output.write_bytes(b"binary")

    with build_record.recording(transient) as ledger:
        assert _load_molt_config(tmp_path)["tool"]["molt"]["build"] == {
            "profile": "dev"
        }
        assert _project_requires_python(tmp_path) == ">=3.12"

    for config in (pyproject, molt_config):
        observation = ledger.files[str(config)]
        assert observation.evidence == input_report.FileEvidence.CONSUMED
        assert observation.sha256 == hashlib.sha256(config.read_bytes()).hexdigest()
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None
    assert isinstance(launcher_check(record, KEY), LauncherHit)
    pyproject.write_bytes(b"[project]\rrequires-python = '>=3.13'\r")
    assert str(pyproject) in launcher_check(record, KEY)


@pytest.mark.parametrize("raw_order", ["before", "after", "second", "thread"])
def test_raw_read_obligation_survives_consumed_capture(tmp_path, transient, raw_order):
    from molt.cli.module_source import PythonSourceSnapshot

    source = tmp_path / "source.py"
    source.write_bytes(b"x = 1\n")
    with build_record.recording(transient) as ledger:
        if raw_order == "before":
            assert source.read_bytes() == b"x = 1\n"
        if raw_order in {"second", "thread"}:
            with input_report.capture_read(source) as receipt:
                with source.open("rb") as handle:
                    receipt.opened()
                    content = handle.read()
                    if raw_order == "second":
                        assert source.read_bytes() == content
                    else:
                        from concurrent.futures import ThreadPoolExecutor

                        with ThreadPoolExecutor(max_workers=1) as pool:
                            assert pool.submit(source.read_bytes).result() == content
                    receipt.complete(
                        input_report.stat_token(source),
                        hashlib.sha256(content).hexdigest(),
                    )
        else:
            assert PythonSourceSnapshot.capture(source).content == b"x = 1\n"
        if raw_order == "after":
            assert source.read_bytes() == b"x = 1\n"
    build_record.resolve_observed(ledger, ())
    observation = ledger.files[str(source)]
    assert observation.evidence & input_report.FileEvidence.UNBOUND
    assert observation.evidence & input_report.FileEvidence.CONSUMED
    assert str(source) in ledger.racy_inputs()
    output = tmp_path / "app"
    output.write_bytes(b"binary")
    assert _write(tmp_path, ledger, output)[1] is not None


@pytest.mark.parametrize("transport", ["parent", "worker"])
@pytest.mark.parametrize(
    "fault",
    [
        "none",
        "pending",
        "aborted",
        "path",
        "id",
        "duplicate",
        "process",
        "unmatched",
        "twice",
    ],
)
def test_read_receipts_require_complete_matching_publication(
    tmp_path, transport, fault
):
    source = tmp_path / "source.py"
    source.write_bytes(b"x = 1\n")
    output = tmp_path / "app"
    output.write_bytes(b"binary")
    started = current_process_started_ns()
    assert started is not None
    ledger = build_record.InputLedger(started)
    receipt_id = (os.getpid(), 1)
    token = input_report.stat_token(source)
    digest = hashlib.sha256(source.read_bytes()).hexdigest()

    def start(identity, path):
        if transport == "worker":
            input_report._merge_worker_fact(
                ledger, ["read_started", list(identity), str(path)]
            )
        else:
            ledger.read_started(identity, path)

    def finish(identity, path, captured_token, captured_digest):
        if transport == "worker":
            input_report._merge_worker_fact(
                ledger,
                [
                    "read_finished",
                    list(identity),
                    str(path),
                    None if captured_token is None else captured_token.payload(),
                    captured_digest,
                ],
            )
        else:
            ledger.read_finished(identity, path, captured_token, captured_digest)

    if fault != "unmatched":
        start(receipt_id, source)
    if fault in {"none", "unmatched", "twice"}:
        finish(receipt_id, source, token, digest)
        if fault == "twice":
            finish(receipt_id, source, token, digest)
    elif fault == "aborted":
        finish(receipt_id, source, None, None)
    elif fault == "path":
        finish(receipt_id, tmp_path / "other.py", token, digest)
    elif fault == "id":
        finish((receipt_id[0], 2), source, token, digest)
    elif fault == "duplicate":
        start(receipt_id, source)
        finish(receipt_id, source, token, digest)
    elif fault == "process":
        finish((receipt_id[0] + 1, receipt_id[1]), source, token, digest)
    build_record.resolve_observed(ledger, ())
    record, reason = _write(tmp_path, ledger, output)
    if fault == "none":
        assert reason is None
        assert ledger.files[str(source)].evidence == input_report.FileEvidence.CONSUMED
        assert _current(record, output)
    else:
        assert reason is not None, fault


def test_checksum_validation_survives_aging_and_equal_metadata(
    tmp_path: Path, transient: Path
) -> None:
    from molt.cli.module_source import PythonSourceSnapshot

    source = tmp_path / "source.py"
    source.write_bytes(b"x = 1\n")
    output = tmp_path / "app"
    output.write_bytes(b"binary")
    with build_record.recording(transient) as ledger:
        assert PythonSourceSnapshot.capture(source).content == b"x = 1\n"
    assert ledger.files[str(source)].evidence == input_report.FileEvidence.CONSUMED
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None
    import msgspec

    from molt import build_record_schema_generated as schema

    decoded = _decoded(record)
    paths = _record_paths(decoded)
    index, row = next(
        (index, row)
        for index, row in enumerate(decoded.files)
        if paths[row.path] == str(source)
    )
    assert row.validation is schema.FileValidation.CHECKSUM
    # Present an old, unchanged metadata generation. Replay must retain its
    # checksum obligation even when both timestamp clocks are long past.
    old = msgspec.structs.replace(row.token, mtime_ns=1, ctime_ns=1)
    files = list(decoded.files)
    files[index] = msgspec.structs.replace(row, token=old)
    record.write_bytes(
        msgspec.msgpack.encode(msgspec.structs.replace(decoded, files=tuple(files)))
    )
    assert _current(record, output)
    assert _decoded(record).files == tuple(files)
    source.write_bytes(b"x = 2\n")
    assert source.read_bytes() == b"x = 2\n", "the independent byte oracle changed"
    current = input_report.stat_token(source)
    assert current is not None
    files[index] = msgspec.structs.replace(row, token=build_record._wire_token(current))
    record.write_bytes(
        msgspec.msgpack.encode(msgspec.structs.replace(decoded, files=tuple(files)))
    )
    assert launcher_check(record, KEY) == f"file {source}"


@pytest.mark.parametrize("mode", ["metadata", None, 2, {}, [1]])
def test_unknown_file_validation_mode_refuses_record(tmp_path, mode):
    _source, _tool, output, record = _fixture(tmp_path)

    def replace(raw: list[object]) -> list[object]:
        raw[_field("files")][0][2] = mode
        return raw

    _rewrite_raw(record, replace)
    assert not _current(record, output)


def test_missing_file_validation_mode_refuses_record(tmp_path):
    _source, _tool, output, record = _fixture(tmp_path)

    def drop(raw: list[object]) -> list[object]:
        raw[_field("files")][0].pop()
        return raw

    _rewrite_raw(record, drop)
    assert not _current(record, output)


def test_fresh_consumed_source_reuses_without_a_future_process_clock(
    tmp_path, transient
):
    from molt.cli.module_source import PythonSourceSnapshot

    # This is the source-value/record boundary. Whole compiler execution has
    # separate input obligations, qualified by the real CLI integration cell.
    importlib.import_module("molt.toolchain_identity")
    source, output = tmp_path / "app.py", tmp_path / "app"
    started = current_process_started_ns()
    assert started is not None
    record: Path | None = None
    for value in (1, 2):
        source.write_text(f"print({value})\n", encoding="utf-8")
        token = input_report.stat_token(source)
        assert (
            token is not None
            and token.ctime_ns >= started - build_record.DIGEST_RACY_WINDOW_NS
        )
        if value == 2:
            assert record is not None
            assert not _current(record, output), "an actual source edit invalidates"
        with build_record.recording(transient) as ledger:
            snapshot = PythonSourceSnapshot.capture(source)
            output.write_text(f"binary of {snapshot.text}", encoding="utf-8")
        build_record.resolve_observed(ledger, (), published_outputs=(output,))
        record, reason = _write(tmp_path, ledger, output)
        assert reason is None
        assert _current(record, output), "the next observation reuses immediately"
        assert output.read_text(encoding="utf-8") == f"binary of print({value})\n"


def test_a_stage_of_an_output_stage_is_publication_custody(tmp_path: Path) -> None:
    """The WASM backend output is staged beside its module, and a copy is
    staged for that stage. Both removed stages belong to the module's
    publication; a removed stage of a file that is no product stays an input
    boundary."""
    from molt.artifact_publication import staged_output_path

    out = tmp_path / "web"
    out.mkdir()
    output = out / "output.wasm"
    output.write_bytes(b"module")
    first = staged_output_path(output, purpose="backend-output", suffix=".wasm")
    nested = staged_output_path(first, purpose="copy")
    foreign = staged_output_path(out / "notes.txt", purpose="copy")
    ledger = _future_ledger()
    ledger.observed = {
        ("file", os.fspath(first)),
        ("file", os.fspath(nested)),
        ("file", os.fspath(foreign)),
    }
    build_record.resolve_observed(ledger, (), published_outputs=(output,))
    assert os.fspath(first) not in ledger.probes
    assert os.fspath(nested) not in ledger.probes
    assert os.fspath(foreign) in ledger.probes, "a foreign stage is no product"
    assert os.fspath(out) in ledger.directories


@pytest.mark.parametrize(
    "payload,error",
    [
        ({"consumer": "/web/a.wasm", "products": {}}, "at least one file"),
        ({"consumer": "/web/b.wasm", "products": {"wasm": "/web/a.wasm"}}, "consumer"),
        ({"consumer": "/web/a.wasm", "products": {"wasm": "web/a.wasm"}}, "absolute"),
        ({"consumer": "/web/a.wasm", "products": {"": "/web/a.wasm"}}, "role"),
        ({"products": {"wasm": "/web/a.wasm"}}, "invalid build products"),
    ],
)
def test_build_products_refuse_an_unverifiable_family(
    payload: dict[str, object], error: str
) -> None:
    with pytest.raises(ValueError, match=error):
        build_record.BuildProducts.from_payload(payload)
    ledger = _future_ledger()
    ledger.build_products(payload)
    assert ledger.products is None
    assert ledger.refusals and "unreportable build products" in ledger.refusals[0]


def test_conflicting_product_families_refuse_the_record() -> None:
    ledger = _future_ledger()
    ledger.build_products(
        {"consumer": "/web/a.wasm", "products": {"wasm": "/web/a.wasm"}}
    )
    ledger.build_products(
        {"consumer": "/web/a.wasm", "products": {"wasm": "/web/a.wasm"}}
    )
    assert not ledger.refusals, "an equal repeat is the same family"
    ledger.build_products(
        {"consumer": "/web/c.wasm", "products": {"wasm": "/web/c.wasm"}}
    )
    assert ledger.refusals == ["build published conflicting products"]


def test_record_cannot_adopt_products_replaced_after_publication(
    tmp_path: Path,
) -> None:
    output = tmp_path / "output.wasm"
    loader = tmp_path / "loader.js"
    output.write_bytes(b"app")
    loader.write_bytes(b"old")
    tokens = {}
    for path in (output, loader):
        token = input_report.stat_token(path)
        assert token is not None
        tokens[str(path)] = token.payload()
    ledger = _future_ledger()
    ledger.build_products(
        {
            "consumer": str(output),
            "products": {"wasm": str(output), "asset:loader.js": str(loader)},
            "publication_tokens": tokens,
        }
    )
    # A second writer has published after the first released its output lock.
    replacement = tmp_path / "new-loader.js"
    replacement.write_bytes(b"new")
    replacement.replace(loader)
    record, reason = _write(tmp_path, ledger, output)
    assert reason == f"product {loader} changed after publication"
    assert not record.exists()


def test_paths_inside_an_output_stage_directory_are_publication_custody(
    tmp_path: Path,
) -> None:
    """The WASM deployment stages its whole generation in one directory beside
    the manifest and removes it after publishing. Its contents and listing are
    the publication's custody; a removed directory staged for a file that is
    no product stays an input boundary."""
    from molt.artifact_publication import staged_output_path

    out = tmp_path / "web"
    out.mkdir()
    manifest = out / "manifest.json"
    manifest.write_text("{}\n", encoding="utf-8")
    generation = staged_output_path(manifest, purpose="wasm-generation")
    inner = generation / staged_output_path(out / "output_linked.wasm").name
    nested = generation / "split" / "plan.json"
    foreign = staged_output_path(out / "notes.txt", purpose="wasm-generation")
    foreign_inner = foreign / "plan.json"
    ledger = _future_ledger()
    ledger.observed = {
        ("directory", os.fspath(generation)),
        ("file", os.fspath(inner)),
        ("file", os.fspath(nested)),
        ("file", os.fspath(foreign_inner)),
    }
    build_record.resolve_observed(ledger, (), published_outputs=(manifest,))
    for custody in (generation, inner, nested):
        assert os.fspath(custody) not in ledger.probes
        assert os.fspath(custody) not in ledger.directories
    assert os.fspath(foreign_inner) in ledger.probes, "a foreign stage is no product"
    assert ledger.directories.keys() == {os.fspath(out)}


@pytest.mark.parametrize("namespace", ["v11", "v18"])
def test_legacy_build_record_is_a_cold_miss_without_rewriting_it(
    tmp_path: Path, namespace: str
) -> None:
    _source, _tool, output, record = _fixture(tmp_path)
    root = record.parent.parent.parent
    legacy = root / namespace / record.parent.name / record.with_suffix(".json").name
    legacy.parent.mkdir(parents=True, exist_ok=True)
    legacy.write_text(
        json.dumps({"schema": f"molt-build-record-{namespace}", "key": KEY}),
        encoding="utf-8",
    )
    record.unlink()
    before = legacy.read_bytes()
    assert not _current(record, output)
    assert not record.exists()
    assert legacy.read_bytes() == before


def test_launcher_lookups_equal_cpython_strict_realpath(tmp_path: Path) -> None:
    # The launcher's realpath port against CPython's resolved_probe, through
    # the record: every lookup Python recorded must hold for the launcher.
    real = tmp_path / "real"
    (real / "pkg").mkdir(parents=True)
    (real / "pkg" / "mod.py").write_text("x = 1\n", encoding="utf-8")
    (tmp_path / "file").write_text("f", encoding="utf-8")
    (tmp_path / "link-dir").symlink_to(real, target_is_directory=True)
    (tmp_path / "chain").symlink_to(tmp_path / "link-dir")
    (tmp_path / "relative").symlink_to("real/pkg")
    (tmp_path / "dangling").symlink_to(tmp_path / "missing-target")
    (tmp_path / "loop-a").symlink_to(tmp_path / "loop-b")
    (tmp_path / "loop-b").symlink_to(tmp_path / "loop-a")
    lookups = [
        real / "pkg" / "mod.py",
        tmp_path / "chain" / "pkg" / "mod.py",
        tmp_path / "relative" / "mod.py",
        tmp_path / "link-dir" / "pkg" / ".." / "pkg" / "." / "mod.py",
        tmp_path / "dangling",
        tmp_path / "loop-a" / "x",
        tmp_path / "file" / "child",
        tmp_path / "absent" / "child",
        Path("/"),
    ]
    ledger = _future_ledger()
    for lookup in lookups:
        ledger.probe(lookup, input_report.resolved_probe(lookup))
    output = tmp_path / "app"
    output.write_bytes(b"compiled output")
    record, reason = _write(tmp_path, ledger, output)
    assert reason is None
    assert _current(record, output), "every CPython lookup holds for the launcher"
    (tmp_path / "relative").unlink()
    (tmp_path / "relative").symlink_to("real")
    assert launcher_check(record, KEY) == f"lookup {tmp_path / 'relative' / 'mod.py'}"


@pytest.mark.parametrize(
    "selection",
    ["cache", "relative-cache", "artifact-root", "xdg", "home", "home-tilde"],
)
def test_launcher_record_root_equals_the_compile_cache_selection(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, selection: str
) -> None:
    from molt import default_paths

    cwd = tmp_path / "work"
    cwd.mkdir()
    home = tmp_path / "home"
    environment = {
        key: value
        for key, value in os.environ.items()
        if key not in {"MOLT_CACHE", "MOLT_EXT_ROOT", "XDG_CACHE_HOME"}
    }
    environment["HOME"] = os.fspath(home)
    environment.update(
        {
            "cache": {"MOLT_CACHE": os.fspath(tmp_path / "explicit")},
            "relative-cache": {"MOLT_CACHE": "relative/cache"},
            "artifact-root": {"MOLT_EXT_ROOT": os.fspath(tmp_path / "ext")},
            "xdg": {"XDG_CACHE_HOME": os.fspath(tmp_path / "xdg")},
            "home": {},
            "home-tilde": {"MOLT_CACHE": "~/tilde-cache"},
        }[selection]
    )
    monkeypatch.setattr(default_paths, "_compiler_checkout", lambda: ())
    launcher, refusal = _launcher_compile_cache(cwd, environment)
    assert refusal is None
    assert launcher == default_paths._default_molt_cache(environ=environment, cwd=cwd)


def _launcher_compile_cache(
    cwd: Path, environment: dict[str, str], compiler: Path | None = None
) -> tuple[Path | None, str | None]:
    from tests.build_record_launcher import ROOT, record_check_binary
    from tests.process_guard_common import run_guarded_test_process

    # The guard admits the test host's root. Deliver the deliberately changed
    # selectors and cwd only to the real launcher check, under the same guard.
    completed = run_guarded_test_process(
        [
            sys.executable,
            "-I",
            "-S",
            "-c",
            "import json, os, sys\n"
            "os.chdir(sys.argv[1])\n"
            "os.execve(sys.argv[2], sys.argv[2:], json.load(sys.stdin))\n",
            os.fspath(cwd),
            os.fspath(record_check_binary()),
            "--compile-cache",
            *(() if compiler is None else (os.fspath(compiler),)),
        ],
        cwd=ROOT,
        input=json.dumps(environment),
        check=True,
    )
    reply = json.loads(completed.stdout)
    path = reply["compile_cache"]
    return (None if path is None else Path(os.fsdecode(bytes(path)))), reply["refusal"]


def _binding_path(checkout: Path) -> Path:
    from molt.dx import artifact_root_binding_path

    control = checkout / ".git" / "molt"
    control.mkdir(parents=True)
    (control.parent / "HEAD").write_text("ref: refs/heads/main\n", encoding="utf-8")
    binding = artifact_root_binding_path(checkout)
    assert binding is not None
    return binding


@pytest.fixture
def launcher_binding_roots(tmp_path: Path) -> Iterator[Path]:
    from molt.durable_file_identity import IdentityUnavailable, file_identity

    # An overlay-backed Linux test directory may have no durable device UUID.
    # The canonical Linux probe recognizes an independent tmpfs mount by its boot identity.
    parent = Path("/dev/shm") if sys.platform.startswith("linux") else tmp_path
    if not parent.is_dir():
        pytest.skip("the host has no test volume for durable identity")
    with tempfile.TemporaryDirectory(dir=parent) as scratch:
        root = Path(scratch).resolve()
        try:
            file_identity(root)
        except IdentityUnavailable as error:
            pytest.skip(f"test volume has no durable identity: {error}")
        yield root


def test_launcher_family_binding_admission_matches_dx(
    tmp_path: Path, launcher_binding_roots: Path
) -> None:
    from molt.custody_layout import storage_rule
    from molt.default_paths import user_state_location
    from molt.durable_file_identity import file_identity
    from molt.dx import DxConfigError, configured_artifact_root
    from molt.exact_json import write_exact

    project = tmp_path / "project"
    binding = _binding_path(project)
    root = launcher_binding_roots / "store"
    root.mkdir()
    durable_identity = file_identity(root).payload()
    payload = {
        "schema": "molt.artifact-root-binding.v2",
        "root": str(root),
        "identity": durable_identity,
    }
    write_exact(binding, payload)
    environment = {"HOME": str(tmp_path), "MOLT_EXTERNAL_MIN_FREE_GB": "0"}
    expected = root.joinpath(*storage_rule("compile-cache").relative)
    assert configured_artifact_root(environment, relative_to=project) == root
    assert (
        user_state_location("compile-cache", environ=environment, cwd=project).path
        == expected
    )
    assert _launcher_compile_cache(project, environment) == (expected, None)

    def assert_refused(env: dict[str, str]) -> None:
        with pytest.raises(DxConfigError):
            configured_artifact_root(env, relative_to=project)
        path, reason = _launcher_compile_cache(project, env)
        assert path is None and reason

    wrong_identity = file_identity(launcher_binding_roots).payload()
    write_exact(binding, {**payload, "identity": wrong_identity})
    assert_refused(environment)
    write_exact(binding, {**payload, "identity": tuple(durable_identity.values())})
    assert_refused(environment)
    write_exact(binding, payload)
    text = binding.read_text(encoding="utf-8")
    binding.write_text(
        text.replace('"root":', f'"root": {json.dumps(str(root))}, "root":', 1),
        encoding="utf-8",
    )
    assert_refused(environment)
    write_exact(binding, payload)

    insufficient = {**environment, "MOLT_EXTERNAL_MIN_FREE_GB": "100000000"}
    assert_refused(insufficient)
    with pytest.raises(DxConfigError):
        user_state_location("compile-cache", environ=insufficient, cwd=project)
    assert _launcher_compile_cache(project, environment) == (expected, None)
    root.rename(root.with_name("original"))
    root.mkdir()
    assert_refused(environment)


def test_launcher_prefers_live_project_binding_over_compiler_family(
    tmp_path: Path, launcher_binding_roots: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import default_paths
    from molt.dx import set_artifact_root_binding

    project = tmp_path / "project"
    compiler = tmp_path / "compiler"
    project_binding = _binding_path(project)
    _binding_path(compiler)
    environment = {"HOME": str(tmp_path), "MOLT_EXTERNAL_MIN_FREE_GB": "0"}
    compiler_root = launcher_binding_roots / "compiler-store"
    project_root = launcher_binding_roots / "project-store"
    compiler_root.mkdir()
    project_root.mkdir()
    set_artifact_root_binding(compiler, compiler_root, environment)
    monkeypatch.setattr(default_paths, "_compiler_checkout", lambda: (compiler,))

    def agree() -> Path:
        # Each comparison represents a fresh CLI invocation.
        default_paths._default_user_state_cached.cache_clear()
        expected = default_paths._default_molt_cache(environ=environment, cwd=project)
        assert _launcher_compile_cache(project, environment, compiler) == (
            expected,
            None,
        )
        return expected

    assert agree().is_relative_to(compiler_root)
    set_artifact_root_binding(project, project_root, environment)
    assert agree().is_relative_to(project_root)
    project_binding.unlink()
    assert agree().is_relative_to(compiler_root)
    project_binding.with_name("artifact-root.json").touch()
    path, refusal = _launcher_compile_cache(project, environment, compiler)
    assert path is None and refusal
    environment["MOLT_CACHE"] = str(tmp_path / "explicit")
    assert agree() == tmp_path / "explicit"


def test_launcher_record_verdict_preserves_posix_path_bytes(tmp_path: Path) -> None:
    from tests.build_record_launcher import launcher_verdict

    if os.name != "posix":
        pytest.skip("the test uses POSIX filesystem bytes")
    output = tmp_path / os.fsdecode(b"app-\xff")
    try:
        output.write_bytes(b"compiled output")
    except OSError as error:
        if error.errno in {errno.EILSEQ, errno.EINVAL}:
            pytest.skip("test filesystem refuses non-UTF-8 filenames")
        raise
    record, reason = _write(tmp_path, _future_ledger(), output)
    assert reason is None
    renamed = record.with_name(os.fsdecode(b"record-\xff.rec"))
    record.rename(renamed)
    assert launcher_verdict(renamed, KEY)["consumer"] == os.fspath(output)
    output.unlink()
    assert launcher_verdict(renamed, KEY)["path"] == os.fspath(output)


def test_an_overdue_maintenance_record_misses(tmp_path: Path) -> None:
    import msgspec

    _source, _tool, output, record = _fixture(tmp_path)
    decoded = _decoded(record)
    assert _current(record, output)
    stale = decoded.maintained_at_ns - 2 * 86_400 * 10**9
    record.write_bytes(
        msgspec.msgpack.encode(msgspec.structs.replace(decoded, maintained_at_ns=stale))
    )
    assert launcher_check(record, KEY) == "maintenance due"


def test_the_handoff_is_taken_once_and_foreign_values_are_refused() -> None:
    import msgspec

    from molt import build_record_handoff
    from molt import build_record_schema_generated as schema

    handoff = schema.Handoff(
        schema_digest=schema.SCHEMA_DIGEST,
        key=bytes(32),
        record_path=b"/records/a.rec",
        miss=schema.MissKind.NO_RECORD,
        miss_detail=b"",
    )
    encoded = msgspec.msgpack.encode(handoff).hex()
    saved = build_record_handoff._HANDOFF, build_record_handoff._TAKEN
    try:
        for value, expected in (
            (encoded, handoff),
            ("zz", build_record_handoff.HandoffRejection.MALFORMED),
            (
                msgspec.msgpack.encode(
                    msgspec.structs.replace(handoff, schema_digest=bytes(32))
                ).hex(),
                build_record_handoff.HandoffRejection.FOREIGN_SCHEMA,
            ),
        ):
            build_record_handoff._HANDOFF, build_record_handoff._TAKEN = None, False
            build_record_handoff.accept(value)
            assert build_record_handoff.current() == expected
        # A later accepted value never replaces the first one.
        build_record_handoff._HANDOFF, build_record_handoff._TAKEN = None, False
        build_record_handoff.accept(encoded)
        build_record_handoff.accept("00")
        assert build_record_handoff.current() == handoff
    finally:
        build_record_handoff._HANDOFF, build_record_handoff._TAKEN = saved


@pytest.mark.parametrize("name", ["molt", "molt-launcher-record-check"])
def test_launcher_binary_uses_the_current_target_and_rebuilds_a_missing_product(
    name: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tests import build_record_launcher as launcher

    built: list[Path] = []

    def build(
        command: list[str], *, cwd: Path, env: dict[str, str], check: bool
    ) -> subprocess.CompletedProcess[str]:
        assert cwd == launcher.ROOT and check
        target = Path(env["CARGO_TARGET_DIR"])
        binary = target / "debug" / name
        binary.parent.mkdir(parents=True, exist_ok=True)
        binary.touch()
        built.append(target)
        record = {
            "reason": "compiler-artifact",
            "target": {"name": name},
            "executable": os.fspath(binary),
        }
        return subprocess.CompletedProcess(command, 0, stdout=json.dumps(record))

    monkeypatch.setattr(launcher, "run_guarded_test_process", build)
    first, second = tmp_path / "first", tmp_path / "second"
    monkeypatch.setenv("CARGO_TARGET_DIR", os.fspath(first))
    old = launcher._launcher_binary(name)
    assert old == first / "debug" / name
    monkeypatch.setenv("CARGO_TARGET_DIR", os.fspath(second))
    assert launcher._launcher_binary(name) == second / "debug" / name
    monkeypatch.setenv("CARGO_TARGET_DIR", os.fspath(first))
    assert launcher._launcher_binary(name) == old
    assert built == [first, second]
    old.unlink()
    assert launcher._launcher_binary(name).is_file()
    assert built == [first, second, first]
