"""Startup wrappers preserve failures before publishing usable execution state."""

from __future__ import annotations

from tests.application_entry_support import (
    application_entry_receipts,
    fixture_application_entries,
    legacy_application_entries,
)
from molt import compiled_symbols

from molt.compilation_target import resolve_artifact_target
from molt.cli.config_resolution import _select_codegen_backend


from copy import deepcopy
from pathlib import Path

import msgspec
import pytest

from molt.backend_protocol_generated import (
    ProgramApplicationEntries,
    ProgramInitializerBody,
    ProgramTexts,
)

from molt.cli.backend_ir import (
    _guard_initialization_ops,
    _prepare_backend_ir,
)
from molt.cli.frontend_integration import _integrate_module_frontend_result_with_state
from molt.cli.function_records import (
    FunctionDigestSeed,
    encode_function_body,
    function_body_digest,
)
from molt.cli.cache_keys import FunctionDigests
from molt.cli.models import _FrontendIntegrationState
from molt.cli.output import fail
from molt.frontend import SimpleTIRGenerator
from molt.target_python import _SUPPORTED_TARGET_PYTHON_BY_SHORT, TargetPythonVersion


from tests.compiled_declaration_support import compiled_declaration

pytestmark = pytest.mark.usefixtures("host_syntax_facts")


@pytest.mark.parametrize("mutation", [None, "rewrite", "delete", "topology"])
def test_emitted_ir_fences_source_after_bytes_are_staged(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, mutation: str | None
) -> None:
    from molt.cli import backend_ir
    from molt.cli.module_source import _ModuleSourceCatalog, _ModuleSourceLease
    from molt.cli.python_import_topology import PythonImportTopology

    source = tmp_path / "app.py"
    source.write_text("value = 1\n", encoding="utf-8")
    optional = tmp_path / "optional.py"
    topology = PythonImportTopology()
    assert topology.probe(optional) is None
    catalog = _ModuleSourceCatalog(
        {"app": _ModuleSourceLease.path_backed(source)}, import_topology=topology
    )
    output = tmp_path / "ir.json"
    output.write_bytes(b"previous IR")
    write_bytes = backend_ir.file_publication.atomic_write_bytes
    staged: list[Path] = []

    def stage_bytes(path, payload, *, replace):
        def before_commit(candidate, destination):
            assert candidate.read_bytes() == payload
            assert destination.read_bytes() == b"previous IR"
            staged.append(candidate)
            if mutation == "rewrite":
                source.write_text("value = 2\n", encoding="utf-8")
            elif mutation == "delete":
                source.unlink()
            elif mutation == "topology":
                optional.write_text("value = 3\n", encoding="utf-8")
            replace(candidate, destination)

        write_bytes(path, payload, replace=before_commit)

    monkeypatch.setattr(backend_ir.file_publication, "atomic_write_bytes", stage_bytes)
    error = backend_ir._write_emitted_ir(
        output, {"functions": []}, validate_inputs=catalog.validate
    )
    assert len(staged) == 1 and not staged[0].exists()
    if mutation is None:
        assert error is None
        assert output.read_text(encoding="utf-8") == '{\n  "functions": []\n}\n'
    else:
        assert error is not None
        assert output.read_bytes() == b"previous IR"


@pytest.mark.parametrize("defect", [None, "wrong_abi", "missing_body"])
def test_application_entry_admission_uses_held_bodies_before_opening_wire(
    tmp_path: Path, defect: str | None
) -> None:
    from molt.cli.source_body_publication import (
        SourceBodyPublicationError,
        read_application_entries,
    )

    baseline = legacy_application_entries()["named_full_spawn"]
    plan = msgspec.convert(
        dict(baseline["request"], hold_for_link=True), type=ProgramApplicationEntries
    )
    functions = baseline["functions"]
    if defect == "wrong_abi":
        functions[0]["return_abi"] = "value"
    receipts = application_entry_receipts(tmp_path, functions, held=True)
    if defect == "missing_body":
        receipts = receipts[:-1]
    for path in tmp_path.rglob("*.msgpack"):
        path.unlink()
    if defect is not None:
        with pytest.raises(SourceBodyPublicationError):
            read_application_entries(tmp_path, plan, receipts)
        return
    seeds = read_application_entries(tmp_path, plan, receipts)
    assert [seed.function["name"] for seed in seeds] == [
        function["name"] for function in functions
    ]
    assert all(seed.function.opaque and seed.function.decode_ns == 0 for seed in seeds)
    with pytest.raises(FileNotFoundError):
        FunctionDigests(seeds).encoded_body(seeds[0].function)


def test_materialization_requests_completed_application_bodies_once(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import io
    from types import SimpleNamespace

    from molt.cli import backend_ir, frontend_execution
    from molt.cli.backend_ir_transport import BackendIrProgram
    from molt.cli.frontend_pipeline import _FrontendMaterialization
    from molt.cli.models import (
        _EMPTY_EXTERNAL_PACKAGE_NATIVE_ARTIFACT_PLAN,
        _PreparedFrontendRunTicket,
    )
    from molt.compilation_target import TargetKind

    expected = legacy_application_entries()["script"]
    target = _SUPPORTED_TARGET_PYTHON_BY_SHORT["3.12"]
    source = tmp_path / "main.py"
    state = _FrontendIntegrationState(functions=[], known_classes={})
    observed: list[ProgramApplicationEntries] = []

    def lower(*, prepared_frontend_run_ticket: _PreparedFrontendRunTicket) -> None:
        del prepared_frontend_run_ticket
        init = compiled_symbols.module_init_symbol("__main__")
        state.functions.append(
            {
                "name": init,
                "module": "__main__",
                "return_abi": "void",
                "params": [],
                "ops": [{"kind": "ret_void"}],
            }
        )
        state.global_code_ids.update({f"obj.{index}": index for index in range(9)})

    def publish(
        version: TargetPythonVersion,
        platform: str | None,
        plan: ProgramApplicationEntries,
    ) -> tuple[Path, tuple[ProgramInitializerBody, ...], ProgramTexts]:
        assert version is target and platform == "linux"
        assert plan == msgspec.convert(
            dict(expected["request"], store="", hold_for_link=True),
            type=ProgramApplicationEntries,
        )
        observed.append(plan)
        receipts = application_entry_receipts(
            tmp_path, expected["functions"], held=True
        )
        return (
            tmp_path,
            receipts,
            ProgramTexts(bodies=(), report=("main.py:1: no text",)),
        )

    monkeypatch.setattr(frontend_execution, "_run_frontend_pipeline", lower)
    bundle = SimpleNamespace(
        prepared_frontend_run_ticket=SimpleNamespace(
            frontend_parallel_details={},
            frontend_layer_execution_context=SimpleNamespace(
                target_sys_platform="linux",
                module_graph_metadata=SimpleNamespace(
                    logical_source_path_by_module={"__main__": "main.py"},
                    namespace_portions_by_module={},
                    module_source_role_by_module={"__main__": "user"},
                    module_execution_kind_by_module={"__main__": "script"},
                ),
            ),
        ),
        module_graph={"__main__": source},
        known_modules={"__main__"},
        stdlib_allowlist=set(),
        integration_state=state,
        module_order=("__main__",),
        runtime_import_dispatch_roots=set(),
        spawn_enabled=False,
        output_layout=SimpleNamespace(
            emit_ir_path=None, facts_target=resolve_artifact_target(TargetKind.NATIVE)
        ),
        module_source_catalog=SimpleNamespace(body_sources={}, validate=lambda: None),
        native_artifact_plan=_EMPTY_EXTERNAL_PACKAGE_NATIVE_ARTIFACT_PLAN,
        syntax_facts=SimpleNamespace(
            publish_application_entries=publish, stats=SimpleNamespace(payload=dict)
        ),
        materialization=_FrontendMaterialization(),
    )
    keywords = dict(
        entry_module="__main__",
        target=TargetKind.NATIVE,
        target_python=target,
        stdlib_profile="micro",
        pgo_profile_summary=None,
        runtime_feedback_summary=None,
        fail=fail,
        json_output=True,
        defer_link_policy=True,
        hold_initializers=True,
    )
    prepared, error = backend_ir.materialize_tir_closure(bundle, **keywords)
    assert prepared is not None and error is None
    assert "main.py:1: no text" in prepared.binding_diagnostics
    assert backend_ir.materialize_tir_closure(bundle, **keywords)[0] is prepared
    assert len(observed) == 1
    functions = prepared.ir["functions"]
    assert [function["name"] for function in functions[1:]] == [
        function["name"] for function in expected["functions"]
    ]
    assert all(
        function.opaque and function.decode_ns == 0 for function in functions[1:]
    )
    program = BackendIrProgram(prepared.ir, prepared.take_function_digests())
    positions = program.positions_to_ship_for_link()
    assert positions == (0,)
    for path in tmp_path.rglob("*.msgpack"):
        path.unlink()
    wire = io.BytesIO()
    program.write(wire, shipped=positions)
    lease = msgspec.msgpack.decode(wire.getvalue())
    assert len(lease["function_digests"]) == 4 * 32
    assert len(lease["function_bodies"]) == 1
    assert msgspec.msgpack.decode(lease["function_bodies"][0])[
        "name"
    ] == compiled_symbols.module_init_symbol("__main__")


def test_guard_preserves_control_structure_and_uses_fresh_exit_label() -> None:
    body = [
        {"kind": "label", "value": 7},
        {"kind": "if", "args": ["condition"]},
        {"kind": "call", "s_value": "left", "args": []},
        {"kind": "else"},
        {"kind": "call", "s_value": "right", "args": []},
        {"kind": "end_if"},
        {"kind": "ret_void"},
    ]
    before = [dict(op) for op in body]
    guarded = _guard_initialization_ops(body)
    assert body == before
    assert guarded == [
        body[0],
        body[1],
        body[2],
        {"kind": "check_exception", "exception_edge": "origin", "value": 8},
        body[3],
        body[4],
        {"kind": "check_exception", "exception_edge": "origin", "value": 8},
        body[5],
        body[6],
        {"kind": "label", "value": 8},
        {"kind": "ret_void", "unwind": True},
    ]


def test_startup_control_projection_uses_exact_registry_wire_kinds() -> None:
    import tomllib
    from pathlib import Path
    from molt.frontend.lowering.op_kinds_generated import SIMPLEIR_STRUCTURAL_KINDS

    root = Path(__file__).resolve().parents[2]
    with (root / "runtime/molt-ir/src/tir/op_kinds.toml").open("rb") as source:
        table = tomllib.load(source)
    assert SIMPLEIR_STRUCTURAL_KINDS == frozenset(
        row["kind"] for row in table["simpleir_control_kind"] if row["structural"]
    )
    assert "if" in SIMPLEIR_STRUCTURAL_KINDS
    assert "IF" not in SIMPLEIR_STRUCTURAL_KINDS
    assert "exception_new_builtin" not in SIMPLEIR_STRUCTURAL_KINDS


@pytest.mark.parametrize("target", ["native", "wasm", "llvm"])
@pytest.mark.parametrize("target_python", ["3.12", "3.13", "3.14"])
@pytest.mark.parametrize(
    "entry_module,chunked,stdlib_profile",
    [
        ("__main__", False, "micro"),
        ("entry", True, "full"),
    ],
)
def test_module_initializers_solely_own_code_and_globals_publication(
    tmp_path: Path,
    target: str,
    target_python: str,
    entry_module: str,
    chunked: bool,
    stdlib_profile: str,
) -> None:
    """Exercise real frontend publication through complete backend assembly."""
    version = _SUPPORTED_TARGET_PYTHON_BY_SHORT[target_python]
    modules = ("sys", "dependency", entry_module)
    module_graph = {module: tmp_path / f"{module}.py" for module in modules}
    state = _FrontendIntegrationState(functions=[], known_classes={})
    expected_slots = {}
    for module in modules:
        generator = SimpleTIRGenerator(
            module_name=module,
            module_execution_kind="module" if module == entry_module else "imported",
            known_modules=set(modules),
            source_path=f"generated/{module}.py",
            target_python=(version.major, version.minor),
            module_chunking=chunked,
            module_chunk_max_ops=1,
            module_source_role="user",
        )
        generator.visit(generator.prepare_source("first = 1\nsecond = 2\nthird = 3\n"))
        document = generator.to_json(scope="module")
        seeds = tuple(
            FunctionDigestSeed(
                function, function_body_digest(encode_function_body(function))
            )
            for function in document["functions"]
        )
        issue = _integrate_module_frontend_result_with_state(
            state,
            module,
            ir_functions=document["functions"],
            func_code_ids=document["code_slots"],
            function_metadata=document["function_metadata"],
            function_digest_seeds=seeds,
            local_classes={},
        )
        assert issue is None
        init = compiled_symbols.module_init_symbol(module)
        ops = next(
            function["ops"] for function in state.functions if function["name"] == init
        )
        slots = [op for op in ops if op["kind"] == "code_slot_set"]
        assert len(slots) == 1
        expected_slots[init] = deepcopy(slots[0])

    prepared, error = _prepare_backend_ir(
        publish_application_entries=lambda plan: fixture_application_entries(
            tmp_path, plan, version.minor
        ),
        validate_inputs=lambda: None,
        entry_module=entry_module,
        entry_execution_kind="script",
        module_graph=module_graph,
        logical_source_path_by_module={
            name: str(path) for name, path in module_graph.items()
        },
        namespace_portions_by_module={},
        known_modules=set(modules),
        stdlib_allowlist=set(),
        integration_state=state,
        fail=fail,
        json_output=True,
        module_order=modules,
        runtime_import_dispatch_roots=set(modules),
        spawn_enabled=False,
        pgo_profile_summary=None,
        runtime_feedback_summary=None,
        emit_ir_path=None,
        target_python=version,
        stdlib_profile=stdlib_profile,
        module_source_role_by_module={name: "user" for name in module_graph},
        facts_target=resolve_artifact_target(
            _select_codegen_backend(target, "auto", build_profile="release")[0]
        ),
    )
    assert error is None
    assert prepared is not None
    assert prepared.declarations is not None
    assert prepared.declarations.module_layouts == state.global_layouts
    assert not prepared.declarations.callables
    assert prepared.ir["code_slots"] == state.global_code_ids
    assert sorted(prepared.ir["code_slots"].values()) == list(
        range(len(state.global_code_ids))
    )
    functions = {function["name"]: function for function in prepared.ir["functions"]}
    assert all(
        functions[name].opaque
        for name in ("molt_main", "molt_host_init", "molt_isolate_bootstrap")
    )
    assert {"molt_main", "molt_host_init"} <= functions.keys()
    original = {seed.function["name"]: seed for seed in state.function_digest_seeds}
    retained = {seed.function["name"]: seed for seed in prepared.function_digest_seeds}
    assert original
    for name, seed in original.items():
        final = functions.get(name)
        if final is seed.function:
            assert retained[name] is seed
        else:
            assert name not in retained, "a rewritten body must lose its old digest"
    # Independently recompute all final bytes: a seed from a pre-rewrite body
    # must never silently qualify its replacement at the final consumer.
    owner = FunctionDigests(prepared.function_digest_seeds)
    for function in functions.values():
        assert owner.digest(function) == function_body_digest(
            owner.encoded_body(function)
        )
    for name, function in functions.items():
        expected = (
            "value"
            if name in {"molt_isolate_bootstrap", "molt_isolate_import"}
            else "void"
        )
        assert function["return_abi"] == expected, name
    for name in (
        "molt_main",
        "molt_host_init",
        "molt_isolate_bootstrap",
        "molt_isolate_import",
    ):
        if name not in functions:
            continue
        ops = functions[name]["ops"]
        if name in {"molt_main", "molt_host_init"}:
            assert ops[0]["kind"] == "check_exception"
            assert ops[-1] == {"kind": "ret_void", "unwind": True}
            assert not any(op["kind"] == "ret" for op in ops)
            assert not any(
                op["kind"] == "call" and op.get("s_value") == "molt_runtime_init"
                for op in ops
            )
        assert not any(
            op["kind"] in {"code_new", "namespace_code_compiled", "code_slot_set"}
            for op in ops
        )
        allocations = [op for op in ops if op["kind"] == "code_slots_init"]
        assert len(allocations) == 1
        assert allocations[0]["value"] == len(state.global_code_ids)
        for index, op in enumerate(ops):
            if op["kind"] == "code_slots_init":
                assert ops[index + 1]["kind"] == "check_exception"

    published = []
    for init, slot in expected_slots.items():
        ops = functions[init]["ops"]
        slots = [op for op in ops if op["kind"] == "code_slot_set"]
        assert slots == [slot]
        assert len(slot["args"]) == 2
        assert slot["s_value"] == init
        assert "value" not in slot
        published.append(slot["s_value"])
        producers = {op["out"]: op for op in ops if "out" in op}
        code = producers[slot["args"][0]]
        globals_dict = producers[slot["args"][1]]
        assert code["kind"] == "namespace_code_compiled"
        assert len(code["args"]) == 2
        declaration = compiled_declaration(bytes(producers[code["args"][0]]["bytes"]))
        assert declaration.filename.startswith("generated/")
        assert declaration.module_scope
        assert declaration.first_line == 1
        assert globals_dict["kind"] == "module_get_attr"
        assert producers[globals_dict["args"][1]]["s_value"] == "__dict__"
        enter_index = next(
            index for index, op in enumerate(ops) if op["kind"] == "trace_enter_slot"
        )
        assert ops.index(slot) < enter_index
        assert ops[enter_index]["s_value"] == slot["s_value"]
        assert "value" not in ops[enter_index]
    assert len(set(published)) == len(modules)
    assert sum(
        op["kind"] == "code_slot_set"
        for function in functions.values()
        for op in function["ops"]
    ) == len(modules)


def test_shared_module_code_payload_is_stable_when_an_earlier_module_is_added() -> None:
    source = "def shared(value):\n    return value + 1\nresult = shared(41)\n"
    changed_source = source.replace("value + 1", "value + 2")
    # CPython supplies the observable distinction for the body mutation below;
    # slot numbering is a compiler representation and must not alter that code.
    baseline_namespace: dict[str, object] = {}
    changed_namespace: dict[str, object] = {}
    exec(compile(source, "generated/common.py", "exec"), baseline_namespace)
    exec(compile(changed_source, "generated/common.py", "exec"), changed_namespace)
    assert baseline_namespace["result"] == 42
    assert changed_namespace["result"] == 43

    def integrate(modules: tuple[str, ...], common_source: str):
        state = _FrontendIntegrationState(functions=[], known_classes={})
        documents = {}
        for module in modules:
            generator = SimpleTIRGenerator(
                module_name=module,
                module_execution_kind="module" if module == "common" else "imported",
                known_modules={"earlier", "common"},
                source_path=f"generated/{module}.py",
                target_python=(3, 12),
                module_source_role="user",
            )
            generator.visit(
                generator.prepare_source(
                    common_source
                    if module == "common"
                    else "def extra():\n    return 7\n"
                )
            )
            document = generator.to_json(scope="module")
            documents[module] = deepcopy(document)
            assert sorted(document["code_slots"].values()) == list(
                range(len(document["code_slots"]))
            )
            assert (
                _integrate_module_frontend_result_with_state(
                    state,
                    module,
                    ir_functions=document["functions"],
                    func_code_ids=document["code_slots"],
                    function_metadata=document["function_metadata"],
                    local_classes={},
                )
                is None
            )
        return state, documents

    base, base_documents = integrate(("common",), source)
    expanded, expanded_documents = integrate(("earlier", "common"), source)
    mutated, _ = integrate(("earlier", "common"), changed_source)
    assert base_documents["common"] == expanded_documents["common"]
    common_names = {function["name"] for function in base.functions}
    assert base.functions == [
        function for function in expanded.functions if function["name"] in common_names
    ]
    assert base.functions != [
        function for function in mutated.functions if function["name"] in common_names
    ]
    shifted_by = len(expanded.global_code_ids) - len(base.global_code_ids)
    assert shifted_by > 0
    assert "molt_main" not in expanded.global_code_ids
    assert compiled_symbols.module_init_symbol("common") in base.global_code_ids
    for owner, slot in base.global_code_ids.items():
        assert expanded.global_code_ids[owner] == slot + shifted_by
    for state in (base, expanded, mutated):
        assert sorted(state.global_code_ids.values()) == list(
            range(len(state.global_code_ids))
        )
        symbols = {function["name"] for function in state.functions}
        calls = [
            op
            for function in state.functions
            for op in function["ops"]
            if op["kind"] in {"call", "call_internal"}
        ]
        runtime_imports = {op["s_value"] for op in calls} - symbols
        assert runtime_imports, "the fixture must exercise direct runtime calls"
        assert runtime_imports.isdisjoint(state.global_code_ids)
        assert all("value" not in op for op in calls)
        for function in state.functions:
            for op in function["ops"]:
                if op["kind"] in {"code_slot_set", "trace_enter_slot"}:
                    assert op["s_value"] in state.global_code_ids
                    # Code identity is the symbol. A synchronous frame's entry
                    # also carries its frame shape, a nonnegative integer.
                    shape = op.get("value")
                    assert shape is None or (
                        op["kind"] == "trace_enter_slot" and shape >= 0
                    )
