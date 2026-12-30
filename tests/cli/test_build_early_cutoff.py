"""`build` finishes at once when its recorded build is current (HF-250).

A fake build function stands in for the compiler: the oracle is whether it ran
and what it read, not the record's internals.
"""

from __future__ import annotations

from molt.process_environment import ProcessEnvironment

from collections.abc import Callable

import os
import stat
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

import pytest

from molt import build_record, input_report
from molt.file_hashing import DIGEST_RACY_WINDOW_NS
from molt.cli import build_command
from molt.cli.build_request import BuildRequest
from tests.build_record_launcher import emulate_launcher, launcher_check


def _fake_build(
    calls: list[str],
    *,
    project_root: Path | None = None,
    entry_module: str | None = None,
):
    # Imported before any build records, as in `_fake_wasm_build`.
    from molt.cli.build_output_layout import (
        _resolve_build_output_layout,
        _resolve_out_dir,
    )
    from molt.cli.frontend_pipeline import _output_base_for_entry
    from molt.cli.project_roots import _find_project_root
    from molt.default_paths import _default_molt_bin

    def build(request: BuildRequest) -> int:
        file_path = request.file_path
        assert file_path is not None
        calls.append(file_path)
        source_path = Path(file_path).resolve()
        source = source_path.read_text(encoding="utf-8")
        root = project_root or _find_project_root(source_path)
        out_dir = _resolve_out_dir(root, request.out_dir)
        layout = _resolve_build_output_layout(
            target=request.target,
            trusted=request.trusted,
            require_linked=request.require_linked,
            linked=request.linked,
            linked_output=request.linked_output,
            emit=request.emit,
            output=request.output,
            emit_ir=request.emit_ir,
            artifacts_root=root / ".test-build",
            bin_root=out_dir or _default_molt_bin(),
            output_root=out_dir or root / "dist",
            output_base=_output_base_for_entry(
                entry_module or source_path.stem, source_path
            ),
            out_dir_path=out_dir,
            project_root=root,
        )
        assert layout.output_binary is not None
        layout.output_binary.write_text(f"binary of {source}", encoding="utf-8")
        return 0

    return build


@pytest.fixture
def project(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    root = tmp_path / "project"
    root.mkdir()
    (root / "pyproject.toml").write_text("[project]\nname = 'p'\n", encoding="utf-8")
    (root / "app.py").write_text("print(1)\n", encoding="utf-8")
    monkeypatch.setenv("MOLT_CACHE", os.fspath(tmp_path / "state"))
    monkeypatch.setenv("MOLT_BIN", os.fspath(tmp_path / "bin"))
    monkeypatch.chdir(root)
    # The fixture writes its inputs just now; a recording process that started
    # 10 s later keeps them out of the racy window, as for files written before
    # the build. tests/test_build_record.py proves the racy rule itself.
    monkeypatch.setattr(
        "molt.process_birth.current_process_started_ns",
        lambda: time.time_ns() + 10 * 10**9,
    )
    return root


def _run(
    build, project: Path, output: Path | str | None, *, first: bool = True
) -> None:
    # Each call is the first build of a new process.
    build_record._BUILDS_ENTERED = 0 if first else 1
    assert (
        build(
            BuildRequest(
                file_path=os.fspath(project / "app.py"),
                output=None if output is None else os.fspath(output),
                verbose=True,
            )
        )
        == 0
    )


def test_an_unchanged_build_reuses_its_output(
    project: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(build_record, "_BUILDS_ENTERED", 0)
    calls: list[str] = []
    build = emulate_launcher(build_command._in_build_scope(_fake_build(calls)))
    output = tmp_path / "out" / "app"
    output.parent.mkdir()
    from molt import dx
    from molt.cli import build_output_layout

    published = []

    def collect(env, *, cwd):
        assert output.is_file()
        assert build_output_layout._BUILD_SCOPE.get() is None
        assert cwd == project
        assert env["MOLT_EXT_ROOT"]
        published.append(len(calls))

    monkeypatch.setattr(dx, "collect_checkout_state_after_result", collect)
    _run(build, project, output)
    assert len(calls) == 1
    _run(build, project, output)
    assert len(calls) == 1, "the recorded build was current"
    assert output.read_text(encoding="utf-8") == "binary of print(1)\n"

    (project / "app.py").write_text("print(2)\n", encoding="utf-8")
    _run(build, project, output)
    assert len(calls) == 2, "an edited input rebuilds"
    assert output.read_text(encoding="utf-8") == "binary of print(2)\n"
    assert published == [1, 2], "only full builds execute checkout maintenance"


def _hand_off_first_build(
    monkeypatch: pytest.MonkeyPatch, state: Path
) -> tuple[Path, bytes]:
    """Model a launcher handoff after startup; the record path and its key."""
    from molt import build_record_handoff
    from molt.build_record_schema_generated import Handoff, MissKind, SCHEMA_DIGEST

    key = bytes(32)
    record = build_record.record_path(state, key.hex())
    monkeypatch.setattr(build_record, "_BUILDS_ENTERED", 0)
    monkeypatch.setattr(build_record, "report_python_startup", lambda: None)
    monkeypatch.setattr(
        build_record_handoff,
        "_HANDOFF",
        Handoff(
            schema_digest=SCHEMA_DIGEST,
            key=key,
            record_path=os.fsencode(record),
            miss=MissKind.NO_RECORD,
            miss_detail=b"",
        ),
    )
    return record, key


def test_record_binds_the_configuration_used_to_resolve_the_request(
    project: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.cli import config_resolution, entrypoint

    configuration = project / "molt.toml"
    output = tmp_path / "configured"
    configuration.write_text(
        f'[tool.molt.build]\noutput = "{output}"\n', encoding="utf-8"
    )
    record, key = _hand_off_first_build(monkeypatch, tmp_path / "state")
    monkeypatch.setattr(sys, "argv", ["molt", "build", "app.py", "--verbose"])
    load_config = config_resolution._load_molt_config

    def remove_after_loading(root: Path) -> dict[str, Any]:
        config = load_config(root)
        configuration.unlink(missing_ok=True)
        return config

    monkeypatch.setattr(config_resolution, "_load_molt_config", remove_after_loading)
    assert entrypoint.main(_fake_build([])) == 0
    assert output.is_file()
    verdict = launcher_check(record, key)
    assert verdict == f"file {configuration}" or verdict == f"lookup {configuration}"


def test_file_changes_wait_for_the_build_record(
    project: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """The cache budget and checkout maintenance touch state the build read.

    Inside the recording they made the build refuse its own record. Each runs
    once per build, after that build's record, in that request's environment.
    """
    import io
    import json

    from molt import dx
    from molt.cli import entrypoint

    record, _key = _hand_off_first_build(monkeypatch, tmp_path / "state")
    output = os.fspath(tmp_path / "app")
    seen: list[tuple[str, bool, str | None]] = []
    compile_source = build_command._in_build_scope(_fake_build([]))

    def step(name: str) -> None:
        seen.append((name, record.is_file(), os.environ.get("MOLT_CACHE_MAX_GB")))

    def build(request: BuildRequest) -> int:
        step("build")
        return compile_source(request)

    monkeypatch.delenv("MOLT_CACHE_MAX_GB", raising=False)
    monkeypatch.setattr(build_command, "build", build)
    monkeypatch.setattr(
        dx, "collect_checkout_state_after_result", lambda *_a, **_k: step("maintenance")
    )
    monkeypatch.setattr(
        entrypoint, "_apply_cache_budget_after_build", lambda *_a, **_k: step("budget")
    )
    monkeypatch.setattr(sys, "argv", ["molt", "build", "app.py", "--output", output])
    assert entrypoint.main() == 0
    assert seen == [
        ("build", False, None),
        ("maintenance", True, None),
        ("budget", True, None),
    ]

    # The batch server builds many requests in one process and records none.
    seen.clear()
    requests = [
        {
            "id": number,
            "op": "build",
            "params": {"file_path": os.fspath(project / "app.py"), "output": output},
            "env_overrides": {"MOLT_CACHE_MAX_GB": str(number)},
        }
        for number in (1, 2)
    ]
    monkeypatch.setattr(
        sys, "stdin", io.StringIO("".join(json.dumps(r) + "\n" for r in requests))
    )
    monkeypatch.setattr(sys, "argv", ["molt", "internal-batch-build-server"])
    assert entrypoint.main() == 0
    responses = [json.loads(line) for line in capsys.readouterr().out.splitlines()]
    assert [response["ok"] for response in responses] == [True, True], responses
    assert [(name, limit) for name, _written, limit in seen] == [
        ("build", "1"),
        ("maintenance", "1"),
        ("budget", "1"),
        ("build", "2"),
        ("maintenance", "2"),
        ("budget", "2"),
    ]


def _judge_changes_during_the_build(monkeypatch: pytest.MonkeyPatch) -> None:
    """Start the recording process when the fixture finished writing: its
    inputs pass the racy rule, and every change the build makes is racy."""
    written = time.time_ns()
    monkeypatch.setattr(
        "molt.process_birth.current_process_started_ns",
        lambda: written + DIGEST_RACY_WINDOW_NS,
    )
    time.sleep(0.01)


@pytest.mark.parametrize("owner", ["project", "compiler"])
@pytest.mark.parametrize("explicit_source", [False, True])
def test_ir_lease_products_do_not_hide_explicit_source_inputs(
    project: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    owner: str,
    explicit_source: bool,
) -> None:
    import msgspec

    from molt import dx
    from molt.cli.backend_execution import _write_backend_ir_lease
    from molt.cli.backend_ir_transport import BackendIrProgram
    from molt.cli.cache_keys import FunctionDigests
    from molt.cli.module_source import PythonSourceSnapshot
    from molt.source_root import compiler_source_root

    scratch = tmp_path / "scratch"
    scratch.mkdir()
    monkeypatch.setenv("MOLT_SCRATCH_STORAGE", f"disk:{scratch}")
    root = project if owner == "project" else compiler_source_root()
    product_root = dx.backend_ir_lease_dir(root, os.environ)
    product_root.mkdir(parents=True)
    extra = product_root / "explicit.py"
    if explicit_source:
        extra.write_text("a = 1\n", encoding="utf-8")
    output = tmp_path / "app"
    calls: list[str] = []
    emit = _fake_build(calls)
    _judge_changes_during_the_build(monkeypatch)

    def compile_program(request: BuildRequest) -> int:
        lease = _write_backend_ir_lease(
            root, BackendIrProgram({"functions": []}, FunctionDigests())
        ).path
        try:
            assert msgspec.msgpack.decode(lease.read_bytes()) == {
                "function_bodies": [],
                "function_digests": b"",
            }
        finally:
            lease.unlink()
        extra_text = PythonSourceSnapshot.capture(extra).text if explicit_source else ""
        result = emit(request)
        with output.open("a", encoding="utf-8") as handle:
            handle.write(extra_text)
        return result

    build = build_command._in_build_scope(emulate_launcher(compile_program))
    _run(build, project, output)
    _run(build, project, output)
    assert len(calls) == 1, "reading and deleting derived IR must not force a rebuild"
    assert output.read_text(encoding="utf-8") == "binary of print(1)\n" + (
        "a = 1\n" if explicit_source else ""
    )
    if explicit_source:
        extra.write_text("a = 2\n", encoding="utf-8")
        _run(build, project, output)
        assert len(calls) == 2, (
            "an explicit source remains an input inside a product root"
        )
        assert output.read_text(encoding="utf-8") == "binary of print(1)\na = 2\n"


@pytest.mark.parametrize(
    "query,reusable",
    [
        ("positive", True),
        ("negative", True),
        ("missing-parent", True),
        ("deep-missing-parent", True),
        ("file-parent", True),
        ("listing", True),
        ("exact-entry", True),
        ("listing-with-raw-reader", False),
    ],
)
def test_import_fact_scope_controls_unrelated_parent_churn(
    project: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    query: str,
    reusable: bool,
) -> None:
    from molt.cli.python_import_topology import PythonImportTopology

    output = tmp_path / "out" / "app"
    output.parent.mkdir()
    (tmp_path / "blocking-file").write_text("not a directory", encoding="utf-8")
    _judge_changes_during_the_build(monkeypatch)
    calls: list[str] = []
    emit = _fake_build(calls)

    def compile_with_import_fact(request: BuildRequest) -> int:
        topology = PythonImportTopology()
        if query == "positive":
            observed = topology.probe(project)
            assert observed is not None and observed.path == project
        elif query in {
            "negative",
            "missing-parent",
            "deep-missing-parent",
            "file-parent",
        }:
            selected = {
                "negative": tmp_path / "absent-root",
                "missing-parent": tmp_path / "absent-parent" / "child",
                "deep-missing-parent": tmp_path.joinpath(
                    *(f"missing-{i}" for i in range(32)), "child"
                ),
                "file-parent": tmp_path / "blocking-file" / "child",
            }[query]
            assert topology.probe(selected) is None
        elif query == "exact-entry":
            assert (
                topology.contains_exact(tmp_path, "candidate.py", "file")
                == (tmp_path / "candidate.py").is_file()
            )
        else:
            assert "project" in topology.directory_names(tmp_path)
            if query == "listing-with-raw-reader":
                with os.scandir(tmp_path) as unbound_entries:
                    assert next(unbound_entries, None) is not None
        # The queried root and source stay unchanged; a sibling product appears.
        (tmp_path / f"unrelated-{len(calls)}.txt").write_text(
            "product", encoding="utf-8"
        )
        topology.validate()
        return emit(request)

    build = emulate_launcher(compile_with_import_fact)
    _run(build, project, output)
    _run(build, project, output)
    assert len(calls) == (1 if reusable else 2)
    assert output.read_text(encoding="utf-8") == "binary of print(1)\n"
    if query == "exact-entry":
        (tmp_path / "candidate.py").write_text("pass\n", encoding="utf-8")
        _run(build, project, output)
        assert len(calls) == 2, "a previously absent exact import now resolves"


def test_a_new_entry_in_a_listed_import_directory_misses(
    project: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The record keeps a listed directory's entries, not the topology's name
    # projections: an unrelated entry created after the build (an editor swap
    # file) is a miss, and the output the build published there is not.
    from molt.cli.python_import_topology import PythonImportTopology

    output = tmp_path / "app"
    _judge_changes_during_the_build(monkeypatch)
    calls: list[str] = []
    emit = _fake_build(calls)

    def compile_listing(request: BuildRequest) -> int:
        topology = PythonImportTopology()
        assert "project" in topology.directory_names(tmp_path)
        topology.validate()
        return emit(request)

    build = emulate_launcher(compile_listing)
    _run(build, project, output)
    _run(build, project, output)
    assert len(calls) == 1, "the output published into the listing holds"
    (tmp_path / ".app.py.swp").write_text("swap", encoding="utf-8")
    _run(build, project, output)
    assert len(calls) == 2, "an unrelated new entry in a listed directory misses"


@pytest.mark.parametrize("change", ["kind", "symlink-target"])
def test_a_changed_positive_import_fact_rebuilds(
    project: Path,
    tmp_path: Path,
    change: str,
) -> None:
    from molt.cli.python_import_topology import PythonImportTopology

    selected = tmp_path / "selected"
    first, second = tmp_path / "first", tmp_path / "second"
    if change == "kind":
        selected.write_text("module", encoding="utf-8")
    else:
        first.mkdir()
        second.mkdir()
        try:
            selected.symlink_to(first, target_is_directory=True)
        except OSError as exc:
            pytest.skip(f"host cannot create import alias: {exc}")
    output = tmp_path / "out" / "app"
    output.parent.mkdir()
    calls: list[str] = []
    emit = _fake_build(calls)

    def compile_with_import_fact(request: BuildRequest) -> int:
        topology = PythonImportTopology()
        observed = topology.probe(selected)
        assert observed is not None
        topology.validate()
        result = emit(request)
        output.write_text(f"{observed.path}:{observed.mode}", encoding="utf-8")
        return result

    build = emulate_launcher(compile_with_import_fact)
    _run(build, project, output)
    original = output.read_text(encoding="utf-8")
    _run(build, project, output)
    assert len(calls) == 1

    selected.unlink()
    if change == "kind":
        selected.mkdir()
    else:
        selected.symlink_to(second, target_is_directory=True)
    _run(build, project, output)
    assert len(calls) == 2, "the consumed type or target changed"
    assert output.read_text(encoding="utf-8") == f"{selected.resolve()}:{stat.S_IFDIR}"
    assert output.read_text(encoding="utf-8") != original
    _run(build, project, output)
    assert len(calls) == 2, "the new fact is independently reusable"


def test_temporary_files_leave_the_recorded_build_current(
    project: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # A temporary file the build creates and removes in the system temporary
    # directory would change that input directory during the build.
    monkeypatch.setattr(build_record, "_BUILDS_ENTERED", 0)
    _judge_changes_during_the_build(monkeypatch)
    calls: list[str] = []
    fake = _fake_build(calls)

    def build_with_temporary_file(*args: Any, **kwargs: Any) -> int:
        with tempfile.NamedTemporaryFile() as scratch:
            scratch.write(b"intermediate")
        with tempfile.TemporaryDirectory():
            pass
        return fake(*args, **kwargs)

    build = emulate_launcher(build_with_temporary_file)
    output = tmp_path / "app"
    _run(build, project, output)
    _run(build, project, output)
    assert len(calls) == 1, "the build's temporary files are products"


@pytest.mark.parametrize("profile_log", [False, True])
def test_a_guarded_child_leaves_the_recorded_build_current(
    project: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, profile_log: bool
) -> None:
    if profile_log:
        # Bench tools and landing gates turn on the guard's command profile;
        # its log and incident directory are guard custody, not inputs.
        monkeypatch.setenv(
            "MOLT_GUARD_PROFILE_LOG", str(tmp_path / "guard" / "commands.jsonl")
        )
    # Cargo, the backend and the linker run under the memory guard. Each run
    # leases a scratch generation, writes custody markers and removes the
    # generation when the child ends; none of it is an input of the binary.
    from molt import process_guard

    # Admit the guard's lazy imports before observing the build. Each later
    # call still leases and retires real scratch, which is this oracle's input.
    # Windows prefixed-bytecode source admission has its own independent tests;
    # warming the shared path keeps interpreter globals and peer threads intact.
    admitted = process_guard.run_completed_command(
        [sys.executable, "-c", "pass"], env=ProcessEnvironment(os.environ)
    )
    assert admitted.returncode == 0
    monkeypatch.setattr(build_record, "_BUILDS_ENTERED", 0)
    _judge_changes_during_the_build(monkeypatch)
    calls: list[str] = []
    fake = _fake_build(calls)

    from molt.checkout_state import (
        checkout_state_command_roots,
        checkout_state_lock_paths,
    )
    from molt.source_root import compiler_source_root

    def guarded_build(*args: Any, **kwargs: Any) -> int:
        command = [sys.executable, "-c", "pass"]
        child = process_guard.run_completed_command(
            command, env=ProcessEnvironment(dict(os.environ))
        )
        assert child.returncode == 0
        # Another process using the same caches and images rewrites their
        # lifetime locks while this build runs.
        compiler_root = compiler_source_root()
        for root, _owner in checkout_state_command_roots(
            compiler_root, dict(os.environ), command, cwd=compiler_root
        ):
            for lock in checkout_state_lock_paths(root):
                os.utime(lock)
        return fake(*args, **kwargs)

    build = emulate_launcher(guarded_build)
    output = tmp_path / "app"
    _run(build, project, output)
    _run(build, project, output)
    assert len(calls) == 1, "the guard's custody is not an input"


def test_a_changed_output_or_another_name_rebuilds(
    project: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(build_record, "_BUILDS_ENTERED", 0)
    calls: list[str] = []
    build = emulate_launcher(_fake_build(calls))
    output = tmp_path / "app"
    _run(build, project, output)
    output.write_text("tampered", encoding="utf-8")
    _run(build, project, output)
    assert len(calls) == 2, "the output no longer holds what the build made"
    _run(build, project, tmp_path / "renamed")
    assert len(calls) == 3, "the linker signs the binary under its name"


def test_a_later_build_in_one_process_never_records(
    project: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(build_record, "_BUILDS_ENTERED", 0)
    calls: list[str] = []
    build = emulate_launcher(_fake_build(calls))
    output = tmp_path / "app"
    _run(build, project, output, first=False)
    _run(build, project, output, first=False)
    assert len(calls) == 2, "process-global caches may hide a later build's reads"


@pytest.mark.parametrize("coordinate", ["default", "relative", "directory", "trailing"])
def test_actual_output_selection_cuts_off_ordinary_builds(
    project: Path, tmp_path: Path, coordinate: str
) -> None:
    calls: list[str] = []
    build = emulate_launcher(_fake_build(calls))
    if coordinate == "default":
        output = None
        expected = tmp_path / "bin" / "app_molt"
    elif coordinate == "relative":
        output = "program"
        expected = project / "program"
    else:
        output = "products" + (os.sep if coordinate == "trailing" else "")
        if coordinate == "directory":
            (project / "products").mkdir()
        expected = project / "products" / "app_molt"
    _run(build, project, output)
    _run(build, project, output)
    assert calls == [str(project / "app.py")]
    assert expected.read_text(encoding="utf-8") == "binary of print(1)\n"
    (project / "app.py").write_text("print(2)\n", encoding="utf-8")
    _run(build, project, output)
    assert len(calls) == 2
    assert expected.read_text(encoding="utf-8") == "binary of print(2)\n"


def test_package_name_and_relative_out_dir_use_actual_layout(
    project: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    package = project / "package"
    package.mkdir()
    source = package / "__main__.py"
    source.write_text("print('package')\n", encoding="utf-8")
    nested = project / "nested"
    nested.mkdir()
    monkeypatch.chdir(nested)
    calls: list[str] = []
    build = emulate_launcher(
        _fake_build(calls, project_root=project, entry_module="package.__main__")
    )
    request = BuildRequest(file_path=str(source), out_dir="products")
    for _ in range(2):
        build_record._BUILDS_ENTERED = 0
        assert build(request) == 0
    expected = project / "products" / "package_molt"
    assert calls == [str(source)]
    assert expected.read_text(encoding="utf-8") == "binary of print('package')\n"
    assert not (nested / "products").exists()


def test_a_file_output_replaced_by_a_directory_selects_a_new_binary(
    project: Path,
) -> None:
    calls: list[str] = []
    build = emulate_launcher(_fake_build(calls))
    _run(build, project, "program")
    (project / "program").unlink()
    (project / "program").mkdir()
    _run(build, project, "program")
    assert len(calls) == 2
    assert (project / "program" / "app_molt").is_file()


@pytest.mark.parametrize("backend", ["cranelift", "llvm"])
def test_every_native_codegen_backend_may_reuse_a_record(
    project: Path, backend: str
) -> None:
    # Each backend's compiler inputs (LLVM: its SDK headers, libraries and
    # llvm-config) report to the record, so the backend is only a key value.
    request = BuildRequest(file_path=str(project / "app.py"), codegen_backend=backend)
    assert build_command._early_cutoff_request(request)


@pytest.mark.parametrize("option", ["diagnostics", "cache_report"])
def test_requests_for_additional_results_still_do_not_cut_off(
    project: Path, option: str
) -> None:
    request = BuildRequest(file_path=str(project / "app.py"), **{option: True})
    assert not build_command._early_cutoff_request(request)


@pytest.mark.parametrize(
    "target,options,error",
    [
        *[
            (
                target,
                {"trusted": True},
                "Trusted mode is not supported for wasm targets",
            )
            for target in (
                "wasm",
                "wasm-freestanding",
                "wasm32-wasip1",
                "wasm32-unknown-unknown",
            )
        ],
        (
            "native",
            {"require_linked": True},
            "--require-linked is only supported for wasm targets",
        ),
        ("native", {"linked_output": "out"}, "--linked-output requires --linked"),
        (
            "native",
            {"linked": True},
            "Linked output is only supported for wasm targets",
        ),
        ("wasm", {"emit": "obj"}, "Invalid emit mode for wasm target: obj"),
        ("native", {"emit": "wasm"}, "emit=wasm requires --target wasm"),
        (
            "native",
            {"emit": "jit", "split_runtime": True},
            "emit=jit publishes no linked or split artifact",
        ),
    ],
)
def test_invalid_output_options_refuse_before_build_scope(
    target, options, error, tmp_path, monkeypatch, capsys
):
    import json
    from molt.compilation_target import TargetKind
    from molt.cli import build_output_layout

    def forbidden_scope():
        pytest.fail("invalid request entered artifact custody before refusal")

    monkeypatch.setattr(build_output_layout, "build_scope", forbidden_scope)
    # An absent source must not mask an option contradiction or trigger any
    # input/cache/compiler work. Invoke the actual public build boundary.
    result = build_command.build(
        BuildRequest(
            file_path=str(tmp_path / "absent.py"),
            target=TargetKind(target),
            json_output=True,
            **options,
        )
    )
    assert result == 2
    payload = json.loads(capsys.readouterr().out)
    assert payload["command"] == "build" and payload["status"] == "error"
    assert payload["errors"] == [error]
    assert list(tmp_path.iterdir()) == []


@pytest.mark.parametrize(
    "target,options,linked,mode",
    [
        ("native", {"trusted": True}, False, "bin"),
        ("native", {"emit": "obj"}, False, "obj"),
        ("native", {"emit": "jit"}, False, "jit"),
        ("wasm", {"linked_output": "linked.wasm"}, True, "wasm"),
        ("wasm-freestanding", {"require_linked": True}, True, "wasm"),
        ("wasm32-wasip1", {"split_runtime": True}, False, "wasm"),
        ("wasm32-wasip1", {"split_runtime": True, "linked": True}, True, "wasm"),
        ("wasm32-unknown-unknown", {}, False, "wasm"),
    ],
)
def test_preflight_preserves_target_output_layout(
    target, options, linked, mode, tmp_path, monkeypatch
):
    from molt.compilation_target import TargetKind
    from molt.cli.build_output_layout import _resolve_build_output_layout

    monkeypatch.setenv("MOLT_WASM_LINKED", "0")
    arguments = dict(
        target=TargetKind(target),
        trusted=False,
        split_runtime=False,
        require_linked=False,
        linked=False,
        linked_output=None,
        emit=None,
    )
    arguments.update(options)
    layout = _resolve_build_output_layout(
        **arguments,
        output=None,
        emit_ir=None,
        artifacts_root=tmp_path / "artifacts",
        bin_root=tmp_path / "bin",
        output_root=tmp_path,
        output_base="program",
        out_dir_path=None,
        project_root=tmp_path,
    )
    assert (layout.linked, layout.emit_mode) == (linked, mode)


def test_input_capture_never_cuts_off_a_fresh_observation(
    project, tmp_path, monkeypatch
):
    monkeypatch.setattr(build_record, "_BUILDS_ENTERED", 0)
    calls = []
    build = emulate_launcher(_fake_build(calls))
    request = BuildRequest(
        file_path=os.fspath(project / "app.py"),
        output=os.fspath(tmp_path / "app"),
        capture_link_inputs=True,
    )
    for _ in range(2):
        build_record._BUILDS_ENTERED = 0
        assert build(request) == 0
    assert len(calls) == 2, "every capture must produce fresh input observations"


def test_structured_builds_are_eligible_for_recording(project: Path) -> None:
    request = BuildRequest(file_path=str(project / "app.py"), json_output=True)
    assert build_command._early_cutoff_request(request)


@pytest.mark.parametrize(
    "variable",
    ["MOLT_BACKEND_TIMING", "MOLT_FRONTEND_TIMINGS", "MOLT_TRACE_NATIVE_LINK"],
)
def test_structured_record_cannot_replace_requested_observation(
    project: Path, monkeypatch: pytest.MonkeyPatch, variable: str
) -> None:
    monkeypatch.setenv(variable, "1")
    request = BuildRequest(file_path=str(project / "app.py"), json_output=True)
    assert not build_command._early_cutoff_request(request)


def test_an_artifact_directory_alone_requests_no_observation(
    project: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # It names where backend output goes; a recorded build may still serve.
    monkeypatch.setenv("MOLT_DEBUG_ARTIFACT_DIR", str(project))
    request = BuildRequest(file_path=str(project / "app.py"), json_output=True)
    assert build_command._early_cutoff_request(request)


def test_json_without_a_recorded_result_still_runs_the_compiler(
    project: Path, tmp_path: Path
) -> None:
    calls = []
    build = build_command._in_build_scope(emulate_launcher(_fake_build(calls)))
    request = BuildRequest(
        file_path=str(project / "app.py"),
        output=str(tmp_path / "app"),
        json_output=True,
    )
    for _ in range(2):
        build_record._BUILDS_ENTERED = 0
        assert build(request) == 0
    assert len(calls) == 2


def _fake_wasm_build(
    calls: list[str], *, report_products: bool = True
) -> Callable[[BuildRequest], int]:
    """Publish the linked WASM family through the real layout and result owner."""

    # Import everything the build uses before any build records. A first
    # import reads bytecode that a parallel worker may be writing under the
    # shared pycache prefix; that lookup changes during the build and refuses
    # the record ("input changed during the build"), so the test flaked under load.
    from molt.cli import build_results
    from molt.cli.build_output_layout import (
        _resolve_build_output_layout,
        _resolve_out_dir,
    )
    from molt.cli.project_roots import _find_project_root
    from molt.artifact_publication import publication_receipt_path
    from molt.cli.wasm_deployment import WasmDeploymentPlan
    from molt.link_outputs import wasm_link_output_paths
    from molt.cli.module_source import PythonSourceSnapshot
    from molt.artifact_publication import publication_locks
    from molt.temporary_artifacts import OwnedTemporaryDirectory

    def build(request: BuildRequest) -> int:
        file_path = request.file_path
        assert file_path is not None
        calls.append(file_path)
        source_path = Path(file_path).resolve()
        source = PythonSourceSnapshot.capture(source_path).text
        root = _find_project_root(source_path)
        out_dir = _resolve_out_dir(root, request.out_dir)
        layout = _resolve_build_output_layout(
            target=request.target,
            trusted=request.trusted,
            split_runtime=request.split_runtime,
            require_linked=request.require_linked,
            linked=request.linked,
            linked_output=request.linked_output,
            emit=request.emit,
            output=request.output,
            emit_ir=request.emit_ir,
            artifacts_root=root / ".test-build",
            bin_root=out_dir or root / "bin",
            output_root=out_dir or root / "dist",
            output_base=source_path.stem,
            out_dir_path=out_dir,
            project_root=root,
        )
        module = layout.output_artifact
        linked = layout.linked_output_path
        module.write_text(f"module of {source}", encoding="utf-8")
        split = layout.split_runtime
        if not split:
            assert linked is not None
            manifest = module.with_name("manifest.json")
            attestation = linked.with_name(linked.name + ".wasm-opt.json")
            linked.write_text(f"linked {source}", encoding="utf-8")
            manifest.write_text(f"manifest of {source}", encoding="utf-8")
            attestation.write_text(f"optimizer for {source}", encoding="utf-8")
            if report_products:
                build_results._report_build_products(
                    module,
                    linked,
                    {
                        "wasm": str(module),
                        "linked_wasm": str(linked),
                        "wasm_optimizer_attestation": str(attestation),
                        "manifest": str(manifest),
                    },
                )
            return 0
        plan = WasmDeploymentPlan.create(
            wasm_link_output_paths(
                linked,
                split_output_dir=module.parent if split else None,
                optimize=linked is not None,
            ),
            output_root=module.parent,
            split=split,
            loader_assets=("loader_bridge.js",),
            target_feature_asset="target_features.json",
            bundle=split,
            precompile=False,
        )
        receipt = publication_receipt_path(plan.outputs["manifest"])
        products = plan.build_products(module, receipt)
        # Exercise the actual journal inventory before the output family changes.
        with publication_locks(products.values()):
            if split:
                with OwnedTemporaryDirectory.for_publication(
                    module, purpose="wasm-merge"
                ) as stage:
                    merged = Path(stage) / module.name
                    merged.write_bytes(module.read_bytes())
                    assert merged.read_bytes()
            for role, path in products.items():
                if path != module:
                    path.write_text(f"{role} of {source}", encoding="utf-8")
        consumer = (
            plan.outputs.get("app") if split and not request.require_linked else linked
        )
        assert consumer is not None
        if report_products:
            build_results._report_build_products(
                module,
                consumer,
                plan.artifacts(),
                published_products=products,
            )
        return 0

    return build


def _wasm_request(project: Path, out_dir: Path, **options: Any) -> BuildRequest:
    from molt.compilation_target import TargetKind

    return BuildRequest(
        file_path=os.fspath(project / "app.py"),
        target=TargetKind.WASM,
        linked=options.pop("linked", True),
        require_linked=options.pop("require_linked", True),
        out_dir=os.fspath(out_dir),
        verbose=True,
        **options,
    )


def _run_wasm(build, request: BuildRequest) -> None:
    build_record._BUILDS_ENTERED = 0
    assert build(request) == 0


@pytest.mark.parametrize("linked_output", [None, "custom.wasm"])
def test_an_unchanged_linked_wasm_build_reuses_its_product_family(
    project: Path,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    linked_output: str | None,
) -> None:
    calls: list[str] = []
    build = build_command._in_build_scope(emulate_launcher(_fake_wasm_build(calls)))
    out_dir = tmp_path / "web"
    request = _wasm_request(project, out_dir, linked_output=linked_output)
    linked = out_dir / (linked_output or "output_linked.wasm")
    _run_wasm(build, request)
    assert "Build record: bound " in capsys.readouterr().err
    _run_wasm(build, request)
    assert len(calls) == 1, "the recorded WASM family was current"
    assert (
        f"Successfully built {linked} (inputs unchanged)" in capsys.readouterr().err
    ), "a hit names the module a user runs"
    (project / "app.py").write_text("print(2)\n", encoding="utf-8")
    _run_wasm(build, request)
    assert len(calls) == 2, "an edited input rebuilds"
    assert linked.read_text(encoding="utf-8") == ("linked print(2)\n")


def test_named_wasm_link_output_reselects_a_retargeted_directory(
    project: Path, tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    out = tmp_path / "web"
    first, second = tmp_path / "first", tmp_path / "second"
    for directory in (out, first, second):
        directory.mkdir()
    linked_name = "output_linked.wasm"
    for name in (linked_name, f"{linked_name}.wasm-opt.json"):
        (first / name).write_text("unbuilt", encoding="utf-8")
        os.link(first / name, second / name)
    alias = out / "named"
    try:
        alias.symlink_to(first, target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"host cannot create output directory alias: {exc}")

    calls: list[str] = []
    build = build_command._in_build_scope(emulate_launcher(_fake_wasm_build(calls)))
    request = _wasm_request(project, out, linked_output="named")
    _run_wasm(build, request)
    _run_wasm(build, request)
    assert len(calls) == 1
    capsys.readouterr()

    product = alias / linked_name
    previous = input_report.stat_token(product)
    alias.unlink()
    alias.symlink_to(second, target_is_directory=True)
    assert input_report.stat_token(product) == previous
    _run_wasm(build, request)
    assert len(calls) == 2
    assert "Build record: lookup " in capsys.readouterr().err
    _run_wasm(build, request)
    assert len(calls) == 2


@pytest.mark.parametrize(
    "product",
    [
        "output.wasm",
        "output_linked.wasm",
        "manifest.json",
        "output_linked.wasm.wasm-opt.json",
    ],
)
@pytest.mark.parametrize("change", ["tamper", "remove"])
def test_each_published_wasm_product_must_still_hold_what_the_build_made(
    project: Path, tmp_path: Path, product: str, change: str
) -> None:
    calls: list[str] = []
    build = build_command._in_build_scope(emulate_launcher(_fake_wasm_build(calls)))
    out_dir = tmp_path / "web"
    request = _wasm_request(project, out_dir)
    _run_wasm(build, request)
    _run_wasm(build, request)
    assert len(calls) == 1
    target = out_dir / product
    if change == "tamper":
        target.write_text("tampered", encoding="utf-8")
    else:
        target.unlink()
    _run_wasm(build, request)
    assert len(calls) == 2, f"a {change}d {product} must run the producer"
    assert target.read_text(encoding="utf-8") != "tampered"


def test_a_wasm_build_that_reports_no_products_never_records(
    project: Path, tmp_path: Path, capsys
) -> None:
    calls: list[str] = []
    build = build_command._in_build_scope(
        emulate_launcher(_fake_wasm_build(calls, report_products=False))
    )
    request = _wasm_request(project, tmp_path / "web")
    _run_wasm(build, request)
    assert "Build record not written: WASM products were not reported" in (
        capsys.readouterr().err
    )
    _run_wasm(build, request)
    assert len(calls) == 2, "an unverified family is never reused"


@pytest.mark.parametrize(
    "product",
    ["loader_bridge.js", "target_features.json", "bundle.tar", "manifest.json"],
)
def test_split_cutoff_invalidates_the_full_publication(
    project: Path,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    product: str,
) -> None:
    from molt.artifact_publication import publication_receipt_path

    calls: list[str] = []
    build = build_command._in_build_scope(emulate_launcher(_fake_wasm_build(calls)))
    out_dir = tmp_path / "split"
    request = _wasm_request(
        project, out_dir, linked=False, require_linked=False, split_runtime=True
    )
    _run_wasm(build, request)
    capsys.readouterr()
    _run_wasm(build, request)
    assert len(calls) == 1
    assert f"{out_dir / 'app.wasm'} (inputs unchanged)" in capsys.readouterr().err
    touched = out_dir / product
    original = touched.read_bytes()
    before = touched.stat()
    touched.write_bytes(b"x" * len(original))
    os.utime(touched, ns=(before.st_atime_ns, before.st_mtime_ns))
    _run_wasm(build, request)
    assert len(calls) == 2
    assert touched.read_bytes() == original
    receipt = publication_receipt_path(out_dir / "manifest.json")
    receipt.unlink()
    _run_wasm(build, request)
    assert len(calls) == 3
    assert receipt.is_file()


def test_precompiled_wasm_never_cuts_off(project: Path, tmp_path: Path) -> None:
    request = _wasm_request(project, tmp_path / "web", precompile=True)
    assert not build_command._early_cutoff_request(request)


@pytest.mark.parametrize(
    "target", ["wasm-freestanding", "wasm32-wasip1", "wasm32-unknown-unknown"]
)
def test_only_the_default_wasm_target_is_a_verified_cutoff_cell(
    project: Path, tmp_path: Path, target: str
) -> None:
    from molt.compilation_target import TargetKind

    request = BuildRequest(
        file_path=os.fspath(project / "app.py"),
        target=TargetKind(target),
        linked=True,
        out_dir=os.fspath(tmp_path / "web"),
    )
    assert not build_command._early_cutoff_request(request)
    default = _wasm_request(project, tmp_path / "web")
    assert build_command._early_cutoff_request(default)


def test_another_checkouts_store_renewal_leaves_the_record_current(
    project: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Every checkout of one artifact root shares the product store, and any
    of them rewrites its retention ledger when it renews an entry. A build
    reads that ledger while admitting its compiler and runtime, but the
    ledger selects nothing the output depends on."""
    from molt import dx

    artifact_root = tmp_path / "ext"
    monkeypatch.setenv("MOLT_EXT_ROOT", os.fspath(artifact_root))
    monkeypatch.setenv(
        "CARGO_TARGET_DIR", os.fspath(artifact_root / "target" / "checkouts" / "lane")
    )
    ledger = dx.product_store_dir(project, os.environ) / "v1" / "host-tool"
    ledger.mkdir(parents=True)
    ledger = ledger / ".product-store.json"
    ledger.write_text('{"last_used": {}}\n', encoding="utf-8")
    calls: list[str] = []
    emit = _fake_build(calls)

    def build_reading_the_store(request: BuildRequest) -> int:
        ledger.read_text(encoding="utf-8")
        return emit(request)

    build = emulate_launcher(build_reading_the_store)
    output = tmp_path / "app"
    _run(build, project, output)
    _run(build, project, output)
    assert len(calls) == 1
    ledger.write_text('{"last_used": {"rival": 1}}\n', encoding="utf-8")
    _run(build, project, output)
    assert len(calls) == 1, "a rival checkout's renewal is no input of this build"


def test_build_control_claim_binds_an_explicit_root_before_writes(
    tmp_path: Path,
) -> None:
    from molt.cli.build_output_layout import _claim_checkout_state, build_scope

    root = tmp_path / "explicit-control"
    assert not root.exists()
    with (
        build_scope(),
        build_record.recording(tmp_path / "records") as ledger,
    ):
        _claim_checkout_state(root, cargo_target=tmp_path / "cargo-target")
        (root / "state").write_text("created by the build", encoding="utf-8")

    assert root.is_dir()
    assert not ledger.refusals
