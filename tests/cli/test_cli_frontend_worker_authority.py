from __future__ import annotations
from molt import compiled_symbols

import inspect
import importlib
import ast
import hashlib
import json
import os
import pickle
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import cast

import pytest

import molt.cli as cli
from molt.cli import frontend_execution
from molt.cli import frontend_pipeline
from molt.cli import module_cache
from molt.cli.models import _SerialFrontendLoweringContext
from molt.cli.module_resolution import _ModuleResolutionCache
from molt.cli.module_source import _ModuleSourceCatalog, _ModuleSourceLease
from molt.frontend import SimpleTIRGenerator
from molt.frontend.exception_kinds_generated import BUILTIN_EXCEPTION_CODES
from molt.target_python import TargetPythonVersion
from tests.process_guard_common import run_guarded_test_process

frontend_worker = importlib.import_module("molt.cli.frontend_worker")


@pytest.mark.parametrize("timed_out", [False, True])
def test_module_lower_error_survives_fresh_worker_pickle(timed_out: bool) -> None:
    error = frontend_worker._ModuleLowerError(
        "module lowering failed", timed_out=timed_out
    )
    result = run_guarded_test_process(
        [
            sys.executable,
            "-c",
            "import json, pickle, sys\n"
            "error = pickle.loads(bytes.fromhex(sys.stdin.read()))\n"
            "print(json.dumps([type(error).__module__, type(error).__name__,"
            " error.args, error.timed_out]))\n",
        ],
        input=pickle.dumps(error).hex(),
        timeout=120,
        check=True,
    )
    assert json.loads(result.stdout) == [
        "molt.cli.frontend_worker",
        "_ModuleLowerError",
        ["module lowering failed"],
        timed_out,
    ]


_FRONTEND_WORKER_NAMES = (
    "_frontend_lower_module_worker",
    "_lower_module_serial_with_context",
    "_module_frontend_generator",
    "_module_frontend_payload",
    "_phase_timeout",
    "_prepare_frontend_parallel_batch",
    "_resolve_tree_for_serial_frontend_module",
    "_run_serial_frontend_lower_with_context",
    "_syntax_error_stub_ast",
)

_FRONTEND_WORKER_DEFINITIONS = tuple(f"def {name}(" for name in _FRONTEND_WORKER_NAMES)


def test_cli_frontend_worker_authority_is_single_home() -> None:
    for name in _FRONTEND_WORKER_NAMES:
        assert hasattr(frontend_worker, name), name
        assert not hasattr(frontend_execution, name), name
        assert not hasattr(cli, name), name

    frontend_execution_source = inspect.getsource(frontend_execution)
    cli_source = inspect.getsource(cli)
    for marker in _FRONTEND_WORKER_DEFINITIONS:
        assert marker not in frontend_execution_source
        assert marker not in cli_source


def test_serial_lowering_mutation_does_not_change_discovery_tree(
    tmp_path: Path,
) -> None:
    path = tmp_path / "app.py"
    source = (
        "class Private:\n"
        "    __value = 7\n"
        "    def value(self):\n"
        "        return self.__value\n"
    )
    path.write_text(source, encoding="utf-8")
    cache = _ModuleResolutionCache()
    parsed = cache.parse_module_ast(path, source, filename=str(path))
    before = ast.dump(parsed.tree, include_attributes=True)
    context = cast(
        _SerialFrontendLoweringContext,
        SimpleNamespace(
            syntax_error_modules={},
            module_source_catalog=_ModuleSourceCatalog(
                {"app": _ModuleSourceLease.path_backed(path)}
            ),
            target_python=TargetPythonVersion(3, 12, 0),
        ),
    )
    tree = frontend_worker._resolve_tree_for_serial_frontend_module(
        "app", path, lowering_context=context, logical_source_path=str(path)
    )
    gen = SimpleTIRGenerator(module_source_role="user")
    gen.visit(tree)
    assert any(
        isinstance(node, ast.Attribute) and node.attr == "_Private__value"
        for node in ast.walk(tree)
    )
    assert ast.dump(parsed.tree, include_attributes=True) == before
    assert (
        cache.parse_module_ast(path, source, filename=str(path), retain=False) is parsed
    )


def test_lowering_reuses_inventory_binding_facts_for_the_same_source(
    tmp_path: Path,
) -> None:
    from molt.cli.module_graph_discovery import _load_module_import_scan
    from molt.compiler_analysis.python_binding_flow import (
        python_binding_core_computations,
    )
    from molt.compiler_analysis.python_import_scan import SourceImportPurpose
    from molt.cli.syntax_facts import default_syntax_facts_table
    from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
    from tests.namespace_summary_test_support import rust_own_namespace_writes

    path = tmp_path / "app.py"
    source = "base = (1, 2, 3)\ndef total():\n    return len(base)\n"
    path.write_text(source, encoding="utf-8")
    target = TargetPythonVersion(3, 12, 0)
    premise = PythonNamespacePremise(("unspelled_writer",), 0, 0, ())
    names = default_syntax_facts_table().names(source, target)
    assert names is not None
    own_writes = rust_own_namespace_writes(source, target_python=target)
    catalog = _ModuleSourceCatalog(
        {"app": _ModuleSourceLease.path_backed(path)},
        namespace_declarations={"app": names},
        namespace_own_writes={"app": own_writes},
    )
    _load_module_import_scan(
        path,
        module_name="app",
        is_package=False,
        import_scan_mode="full",
        purpose=SourceImportPurpose.INVENTORY,
        resolution_cache=_ModuleResolutionCache(),
        project_root=None,
        source=source,
        target_python=target,
        namespace_premise=premise,
    )
    before = python_binding_core_computations()
    projected = SimpleTIRGenerator(
        source_path=str(path),
        module_name="app",
        target_python=target.feature_version,
        namespace_premise=premise,
        namespace_own_writes=catalog.own_namespace_writes("app"),
        binding_namespace_view=catalog.binding_namespace_view("app", premise),
    )
    projected.visit(ast.parse(source))
    assert python_binding_core_computations() == before

    original = SimpleTIRGenerator(
        source_path=str(path),
        module_name="app",
        target_python=target.feature_version,
        namespace_premise=premise,
        namespace_own_writes=own_writes,
    )
    original.visit(ast.parse(source))
    assert original.to_json(scope="module") == projected.to_json(scope="module")


def _serial_context(
    lease: _ModuleSourceLease, target: TargetPythonVersion
) -> _SerialFrontendLoweringContext:
    return cast(
        _SerialFrontendLoweringContext,
        SimpleNamespace(
            syntax_error_modules={},
            module_source_catalog=_ModuleSourceCatalog({"app": lease}),
            target_python=target,
        ),
    )


def test_serial_lowering_refuses_a_source_changed_after_its_lease(
    tmp_path: Path,
) -> None:
    path = tmp_path / "app.py"
    source = "VALUE = 1\n"
    path.write_text(source, encoding="utf-8")
    cache = _ModuleResolutionCache()
    cache.parse_module_ast(path, source, filename=str(path))
    lease = _ModuleSourceLease.path_backed(path)
    path.write_text("VALUE = 100\n", encoding="utf-8")
    context = _serial_context(lease, TargetPythonVersion(3, 12, 0))
    with pytest.raises(frontend_worker._ModuleLowerError, match="changed"):
        frontend_worker._resolve_tree_for_serial_frontend_module(
            "app", path, lowering_context=context, logical_source_path=str(path)
        )


def test_serial_lowering_parses_a_newer_target_the_frontend_grammar_accepts(
    tmp_path: Path,
) -> None:
    # Grammar grows by addition between admitted minors, so a source the older
    # frontend parses is the same tree for a newer target
    # (target_python._parse_source_for_target). The leased source lowers;
    # syntax the frontend cannot parse is refused there
    # (test_cli_target_python.py).
    path = tmp_path / "app.py"
    path.write_text("VALUE = 1\n", encoding="utf-8")
    lease = _ModuleSourceLease.path_backed(path)
    target = TargetPythonVersion(3, sys.version_info.minor + 1, 0)
    tree = frontend_worker._resolve_tree_for_serial_frontend_module(
        "app",
        path,
        lowering_context=_serial_context(lease, target),
        logical_source_path=str(path),
    )
    assert ast.dump(tree) == ast.dump(ast.parse("VALUE = 1\n"))


def _worker_payload(path: Path, lease: _ModuleSourceLease) -> dict[str, object]:
    return module_cache._module_worker_payload(
        "app",
        module_path=path,
        logical_source_path=str(path),
        source_lease=lease,
        type_hint_policy="ignore",
        module_execution_kind="imported",
        type_facts=None,
        enable_phi=True,
        known_modules={"app"},
        known_classes_snapshot={},
        stdlib_allowlist_sorted=(),
        known_func_defaults={},
        known_func_kinds={},
        module_deps={"app": set()},
        module_chunking=False,
        module_chunk_max_ops=0,
        module_dep_closures={"app": frozenset({"app"})},
        module_source_role="user",
        namespace_premise=None,
    )


@pytest.mark.parametrize("selection", [None, {"kind": "native_support", "roots": []}])
def test_worker_refuses_missing_or_ambiguous_producer_before_source_read(selection):
    # No path or source lease exists: selection must be admitted first.
    with pytest.raises(ValueError, match="selection"):
        frontend_worker._frontend_lower_module_worker({"body_selection": selection})


@pytest.mark.parametrize("roots", [(), ("f",), ("f", "g")])
def test_serial_producer_selection_survives_actual_cold_and_warm_lowering(
    tmp_path, monkeypatch, isolated_molt_cache, roots
):
    from molt.cli.module_graph import _build_module_graph_metadata

    monkeypatch.delenv("MOLT_DISABLE_FRONTEND_LOWERING_CACHE", raising=False)
    path = tmp_path / "app.py"
    path.write_text(
        "def f():\n    def child(): return 7\n    return child()\ndef g(): return 9\n",
        encoding="utf-8",
    )
    lease = _ModuleSourceLease.path_backed(path)
    deps = {"app": set()}
    closures = {"app": frozenset({"app"})}
    scoped = module_cache._build_scoped_lowering_inputs(
        ("app",),
        module_deps=deps,
        module_dep_closures=closures,
        known_modules={"app"},
        known_func_defaults={},
        known_func_kinds={},
        type_facts=None,
        native_support_function_roots_by_module={"app": roots},
    )
    context = _SerialFrontendLoweringContext(
        syntax_error_modules={},
        module_source_catalog=_ModuleSourceCatalog({"app": lease}),
        project_root=tmp_path,
        type_hint_policy="ignore",
        type_facts=None,
        enable_phi=True,
        known_modules={"app"},
        direct_call_modules={"app"},
        stdlib_allowlist=set(),
        known_func_defaults={},
        known_func_kinds={},
        native_callable_exports={},
        native_python_exports=(),
        module_deps=deps,
        source_modules={"app"},
        module_chunking=False,
        module_chunk_max_ops=0,
        known_modules_sorted=("app",),
        stdlib_allowlist_sorted=(),
        module_dep_closures=closures,
        scoped_lowering_inputs=scoped,
        module_graph_metadata=_build_module_graph_metadata(
            {"app": path},
            stdlib_root=tmp_path / "stdlib",
            entry_module="app",
            entry_execution_kind="script",
            namespace_portions_by_module={},
            scan_authority=None,
        ),
        known_classes={},
        frontend_phase_timeout=None,
        target_python=TargetPythonVersion(3, 12, 0),
        target_sys_platform=None,
    )
    cold = frontend_worker._lower_module_serial_with_context(
        "app", path, lowering_context=context
    )
    expected = (
        {"kind": "native_support", "roots": list(roots)}
        if roots
        else {"kind": "complete_source", "roots": []}
    )
    assert cold[4] is False
    assert cold[0]["body_selection"] == expected
    symbols = {function["name"] for function in cold[0]["functions"]}
    assert {"py.app.f", "py.app.g"} & symbols == {
        "py.app." + name for name in (roots or ("f", "g"))
    }

    def forbidden_lowering(*args, **kwargs):
        raise AssertionError("warm producer was lowered again")

    monkeypatch.setattr(
        frontend_worker, "_module_frontend_generator", forbidden_lowering
    )
    warm = frontend_worker._lower_module_serial_with_context(
        "app", path, lowering_context=context
    )
    assert warm[4] is True
    assert warm[0]["body_selection"] == expected
    assert warm[0]["functions"] == cold[0]["functions"]


@pytest.mark.parametrize("reader", ["serial", "worker", "syntax_stub"])
def test_lowering_rejects_same_size_restored_mtime_generation(
    tmp_path: Path, reader: str
) -> None:
    path = tmp_path / "app.py"
    source = "def broken(:\n" if reader == "syntax_stub" else "VALUE = 1\n"
    path.write_text(source, encoding="utf-8")
    lease = _ModuleSourceLease.path_backed(path)
    original_stat = path.stat()
    syntax_errors = {}
    if reader == "syntax_stub":
        with pytest.raises(SyntaxError) as caught:
            compile(source, str(path), "exec")
        syntax_errors["app"] = frontend_pipeline._syntax_error_info_from_exception(
            caught.value
        )
    replacement = "def breaks(:\n" if reader == "syntax_stub" else "VALUE = 2\n"
    path.write_text(replacement, encoding="utf-8")
    os.utime(path, ns=(original_stat.st_atime_ns, original_stat.st_mtime_ns))
    assert path.stat().st_size == original_stat.st_size
    assert path.stat().st_mtime_ns == original_stat.st_mtime_ns
    if reader == "worker":
        result = frontend_worker._frontend_lower_module_worker(
            _worker_payload(path, lease)
        )
        assert result["ok"] is False
        assert "changed" in result["error"]
        assert "functions" not in result
    else:
        context = cast(
            _SerialFrontendLoweringContext,
            SimpleNamespace(
                syntax_error_modules=syntax_errors,
                module_source_catalog=_ModuleSourceCatalog({"app": lease}),
                target_python=TargetPythonVersion(3, 12, 0),
            ),
        )
        with pytest.raises(frontend_worker._ModuleLowerError, match="changed"):
            frontend_worker._resolve_tree_for_serial_frontend_module(
                "app", path, lowering_context=context, logical_source_path=str(path)
            )


@pytest.mark.parametrize("inline", [False, True])
def test_worker_success_carries_the_consumed_source_generation(
    tmp_path: Path, inline: bool
) -> None:
    path = tmp_path / "app.py"
    raw = b"# coding: latin-1\r\nVALUE = 'caf\xe9'\r\n"
    path.write_bytes(raw)
    source = "VALUE = 'different'\n"
    lease = (
        _ModuleSourceLease.inline(path, source)
        if inline
        else _ModuleSourceLease.path_backed(path)
    )
    result = frontend_worker._frontend_lower_module_worker(_worker_payload(path, lease))
    assert result["ok"] is True
    assert result["functions"]
    assert isinstance(result["function_metadata"], dict)
    assert set(result["function_metadata"]) <= {
        function["name"] for function in result["functions"]
    }
    init_symbol = compiled_symbols.module_init_symbol("app")
    assert init_symbol in result["func_code_ids"]
    assert "molt_main" not in result["func_code_ids"]
    assert any(function["name"] == init_symbol for function in result["functions"])
    for function in result["functions"]:
        assert function["name"] != "molt_main"
        for op in function["ops"]:
            assert op["kind"] != "code_slots_init"
            if op["kind"] in {"code_slot_set", "trace_enter_slot"}:
                assert op["s_value"] in result["func_code_ids"]
                assert op.get("value") is None
    consumed_bytes = source.encode("utf-8") if inline else raw
    assert result["source_sha256"] == hashlib.sha256(consumed_bytes).hexdigest()


def test_serial_payload_uses_serialized_module_owners_without_rewriting_records() -> (
    None
):
    gen = SimpleTIRGenerator(module_name="app", module_source_role="user")
    gen.visit(ast.parse("def answer(value):\n    return value + 1\n"))
    document = gen.to_json(scope="module")
    assert "molt_main" in gen.func_code_ids
    assert "molt_main" not in document["code_slots"]
    payload = frontend_worker._module_frontend_payload(
        gen,
        document,
        source_sha256="a" * 64,
        visit_s=0.1,
        lower_s=0.2,
        total_s=0.3,
    )
    assert payload["function_metadata"] is document["function_metadata"]
    assert payload["functions"] is document["functions"]
    assert payload["func_code_ids"] == document["code_slots"]
    assert payload["func_code_ids"] != gen.func_code_ids
    for source, transferred in zip(
        document["functions"], payload["functions"], strict=True
    ):
        assert transferred is source
        assert transferred["ops"] is source["ops"]


def test_worker_refuses_a_missing_source_lease_without_throwing(tmp_path: Path) -> None:
    path = tmp_path / "app.py"
    path.write_text("VALUE = 1\n", encoding="utf-8")
    payload = _worker_payload(path, _ModuleSourceLease.path_backed(path))
    del payload["source_lease"]
    result = frontend_worker._frontend_lower_module_worker(payload)
    assert result["ok"] is False
    assert "missing source lease" in result["error"]
    assert "functions" not in result


def test_phase_timeout_enforced_off_main_thread() -> None:
    # Regression for the configured!=effective metabug: MOLT_FRONTEND_PHASE_TIMEOUT
    # was a SIGALRM-only no-op off the POSIX main thread — i.e. on Windows AND in
    # every parallel-lowering worker thread. The portable watchdog must now enforce
    # the bound there too, interrupting a busy Python loop within the timeout.
    import threading
    import time

    outcome: dict[str, str] = {}

    def worker() -> None:
        try:
            with frontend_worker._phase_timeout(0.2, phase_name="test-phase"):
                deadline = time.monotonic() + 5.0
                while time.monotonic() < deadline:
                    pass  # busy Python loop; the watchdog must interrupt it
            outcome["result"] = "not-enforced"
        except TimeoutError:
            outcome["result"] = "timed-out"
        except BaseException as exc:  # noqa: BLE001
            outcome["result"] = f"other:{type(exc).__name__}"

    thread = threading.Thread(target=worker)
    start = time.monotonic()
    thread.start()
    thread.join(timeout=10.0)
    elapsed = time.monotonic() - start
    assert not thread.is_alive(), "worker never finished; phase timeout not enforced"
    assert outcome.get("result") == "timed-out", outcome
    assert elapsed < 3.0, f"phase timeout fired too late ({elapsed:.1f}s)"


def _parser_error_signature(error: SyntaxError) -> tuple[object, ...]:
    return (
        type(error).__name__,
        error.args,
        error.msg,
        error.filename,
        error.lineno,
        error.offset,
        error.text,
        error.end_lineno,
        error.end_offset,
        error.print_file_and_line,
        str(error),
    )


@pytest.mark.parametrize(
    "source",
    [
        "def broken(:\n    pass\n",
        "if True:\npass\n",
        "if True:\n\tpass\n        pass\n",
        "value = ('α',\n         ) +\n",
        b"# coding: latin-1\nvalue = 'caf\xe9' +\n",
        b"# coding: not-a-real-encoding\nvalue = 1\n",
        b"# coding: utf-8\nvalue = '\xff'\n",
        b"\xef\xbb\xbfvalue = '\xff'\n",
        b"# coding: utf-8\r\nvalue = '\xff'\r\n",
    ],
)
def test_module_syntax_error_keeps_native_class_args_and_spans(source) -> None:
    import pickle
    from molt.cli.frontend_pipeline import _syntax_error_info_from_exception
    from molt.frontend.lowering.exception_lowering import MoltSyntaxError

    filename = "/logical/package/invalid_module.py"
    with pytest.raises(SyntaxError) as caught:
        ast.parse(source, filename=filename)
    original = caught.value
    info = pickle.loads(pickle.dumps(_syntax_error_info_from_exception(original)))
    assert info.exception_name == type(original).__name__
    assert info.args == original.args
    tree = frontend_worker._syntax_error_stub_ast(info)
    assert len(tree.body) == 1 and isinstance(tree.body[0], ast.Raise)
    expression = tree.body[0].exc
    assert isinstance(expression, MoltSyntaxError)
    args = tuple(ast.literal_eval(value) for value in expression.args)
    restored = type(original)(*args)
    for name, value in zip(
        expression.attribute_names, expression.attribute_values, strict=True
    ):
        setattr(restored, name, ast.literal_eval(value))
    with pytest.raises(type(original)) as transported:
        raise restored
    assert type(transported.value) is type(original)
    assert _parser_error_signature(transported.value) == _parser_error_signature(
        original
    )
    assert not any(isinstance(node, ast.Name) for node in ast.walk(tree))

    # Exercise the actual protected constructor producer, not a Python fake.
    gen = SimpleTIRGenerator(module_name="invalid_module", module_source_role="user")
    gen.visit(tree)
    operations = [op for function in gen.funcs_map.values() for op in function["ops"]]
    constructors = [
        op
        for op in operations
        if op.kind
        in {
            "EXCEPTION_NEW_BUILTIN",
            "EXCEPTION_NEW_BUILTIN_ONE",
            "EXCEPTION_NEW_BUILTIN_EMPTY",
        }
    ]
    assert len(constructors) == 1
    # The class travels as its BuiltinExc tag, never as a spelling.
    metadata = constructors[0].metadata
    assert metadata["exception_name"] == type(original).__name__
    assert metadata["exception_tag"] == BUILTIN_EXCEPTION_CODES[type(original).__name__]
    assert any(op.kind == "RAISE" for op in operations)


def test_module_syntax_error_preserves_print_flag_and_missing_details() -> None:
    from molt.cli.frontend_pipeline import _syntax_error_info_from_exception

    original = SyntaxError("frontend unavailable")
    original.print_file_and_line = 1
    info = _syntax_error_info_from_exception(original)
    tree = frontend_worker._syntax_error_stub_ast(info)
    expression = tree.body[0].exc
    restored = SyntaxError(*(ast.literal_eval(arg) for arg in expression.args))
    for name, value in zip(
        expression.attribute_names, expression.attribute_values, strict=True
    ):
        setattr(restored, name, ast.literal_eval(value))
    assert _parser_error_signature(restored) == _parser_error_signature(original)
    gen = SimpleTIRGenerator(module_name="invalid_module", module_source_role="user")
    gen.visit(tree)
    operations = [op for function in gen.funcs_map.values() for op in function["ops"]]
    assert any(
        op.kind == "SETATTR_GENERIC_OBJ" and op.args[1] == "print_file_and_line"
        for op in operations
    )


@pytest.mark.parametrize("exception_type", [SyntaxError, IndentationError, TabError])
def test_parser_state_transport_keeps_attributes_independent_of_args(exception_type):
    from molt.cli.frontend_pipeline import _syntax_error_info_from_exception

    original = exception_type("original", ("args.py", 1, 2, "old text", 3, 4))
    updates = {
        "msg": "changed message",
        "filename": "decoded-α.py",
        "lineno": 17,
        "offset": 9,
        "text": "changed text",
        "end_lineno": None,
        "end_offset": None,
        "print_file_and_line": 1,
    }
    for name, value in updates.items():
        setattr(original, name, value)
    # Pickling the transport tests process boundaries, not exception state:
    # reconstructing the exception from args alone intentionally loses updates.
    info = pickle.loads(pickle.dumps(_syntax_error_info_from_exception(original)))
    assert info.args == ("original", ("args.py", 1, 2, "old text", 3, 4))
    tree = frontend_worker._syntax_error_stub_ast(info)
    expression = tree.body[0].exc
    restored = exception_type(*(ast.literal_eval(arg) for arg in expression.args))
    for name, value in zip(
        expression.attribute_names, expression.attribute_values, strict=True
    ):
        setattr(restored, name, ast.literal_eval(value))
    assert _parser_error_signature(restored) == _parser_error_signature(original)
    assert set(expression.attribute_names) == set(updates)
    gen = SimpleTIRGenerator(module_name="invalid_module")
    gen.visit(tree)
    stores = [
        op.args[1]
        for function in gen.funcs_map.values()
        for op in function["ops"]
        if op.kind == "SETATTR_GENERIC_OBJ"
    ]
    assert sorted(stores) == sorted(updates)


@pytest.mark.parametrize(
    "details", [None, ("input.py", 2, 3, "bad"), ("input.py", 2, 3, "bad", 4, 5)]
)
def test_parser_state_transport_emits_no_redundant_attribute_stores(details):
    from molt.cli.frontend_pipeline import _syntax_error_info_from_exception

    args = ("message",) if details is None else ("message", details)
    original = SyntaxError(*args)
    info = _syntax_error_info_from_exception(original)
    assert info.attribute_overrides == ()
    gen = SimpleTIRGenerator(module_name="invalid_module")
    gen.visit(frontend_worker._syntax_error_stub_ast(info))
    assert not any(
        op.kind == "SETATTR_GENERIC_OBJ"
        for function in gen.funcs_map.values()
        for op in function["ops"]
    )


@pytest.mark.parametrize("source_kind", ["inline", "path"])
def test_serial_module_error_uses_captured_payload_without_source_read(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, source_kind: str
) -> None:
    from molt.cli.frontend_pipeline import _syntax_error_info_from_exception

    path = tmp_path / "invalid.py"
    source = "if True:\npass\n"
    if source_kind == "path":
        path.write_text(source, encoding="utf-8")
        lease = _ModuleSourceLease.path_backed(path)
    else:
        lease = _ModuleSourceLease.inline(path, source)
    with pytest.raises(IndentationError) as caught:
        ast.parse(source, filename="logical/invalid.py")
    info = _syntax_error_info_from_exception(caught.value)
    monkeypatch.setattr(
        _ModuleSourceCatalog,
        "read_source",
        lambda *args: pytest.fail(
            "parser payload must not be reconstructed from source"
        ),
    )
    context = cast(
        _SerialFrontendLoweringContext,
        SimpleNamespace(
            syntax_error_modules={"broken": info},
            module_source_catalog=_ModuleSourceCatalog({"broken": lease}),
        ),
    )
    tree = frontend_worker._resolve_tree_for_serial_frontend_module(
        "broken",
        path,
        lowering_context=context,
        logical_source_path="logical/invalid.py",
    )
    expression = tree.body[0].exc
    assert expression.exception_name == "IndentationError"
    assert tuple(ast.literal_eval(arg) for arg in expression.args) == caught.value.args


def test_source_callable_receipt_binds_exact_worker_input(tmp_path: Path) -> None:
    import msgspec

    from molt.backend_protocol_generated import StoredSourceBody
    from molt.cli.source_body_publication import (
        SourceBodyPublication,
        SourceBodyPublicationError,
    )

    source = _ModuleSourceLease.inline(tmp_path / "app.py", "def f(x): return x\n")
    owner = (1, 0, 1, 18, "FunctionDef")
    ops = [{"kind": "trace_enter_slot", "value": 1}, {"kind": "trace_exit"}]
    encoded = msgspec.msgpack.encode(
        (source.source_sha256, 15, [(owner, ["x"], [], [], 0, ops)])
    )
    digest = hashlib.sha256(encoded).hexdigest()
    path = tmp_path / "callable-bodies" / digest[:2] / f"{digest}.msgpack"
    path.parent.mkdir(parents=True)
    path.write_bytes(encoded)
    receipt = SourceBodyPublication(
        store=tmp_path,
        producer_fingerprint="test",
        record=StoredSourceBody(
            source_key=source.source_sha256, size=len(encoded), digest=digest
        ),
        source_sha256=source.source_sha256,
        source_path=source.path,
    )
    worker_receipt = pickle.loads(pickle.dumps(receipt))
    bodies = worker_receipt.read(source, 15)
    assert bodies[owner].materialize_ops("py.app.f")[0]["s_value"] == "py.app.f"
    assert bodies[owner].materialize_ops("py.app.f2")[0]["s_value"] == "py.app.f2"
    with pytest.raises(SourceBodyPublicationError, match="another generation"):
        worker_receipt.read(source, 14)
    path.write_bytes(b"\0" + encoded[1:])
    with pytest.raises(SourceBodyPublicationError, match="advertised digest"):
        worker_receipt.read(source, 15)
    path.unlink()
    assert path.with_suffix(".repair").is_file()
    with pytest.raises(SourceBodyPublicationError):
        worker_receipt.read(source, 15)
