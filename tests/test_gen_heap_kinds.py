"""Drift and semantic teeth for the heap-kind lifetime authority."""

from __future__ import annotations

import importlib
import re
from pathlib import Path

import pytest


ROOT = Path(__file__).resolve().parents[1]


def _gen():
    return importlib.import_module("tools.gen_heap_kinds")


def _rust_function(source: str, name: str) -> str:
    """Select one top-level function, not a region ending at its old neighbor."""
    signatures = list(re.finditer(rf"\bfn {re.escape(name)}(?=[(<])", source))
    assert len(signatures) == 1, f"expected one owning function {name}"
    body = source[signatures[0].end() :]
    assert "\n}" in body, f"missing top-level closing brace for {name}"
    return body.split("\n}", 1)[0]


def _rust_attributes(source: str, name: str) -> list[str]:
    """Attributes directly above one uniquely named function or method."""
    signature = f"fn {name}("
    assert source.count(signature) == 1, f"expected one owning function {name}"
    head = source.split(signature, 1)[0].rsplit("\n", 1)[0]
    attributes: list[str] = []
    for line in reversed(head.splitlines()):
        stripped = line.strip()
        if stripped.startswith("#["):
            attributes.append(stripped)
        elif not stripped.startswith("///"):
            break
    return attributes


def test_generated_outputs_are_byte_exact() -> None:
    gen = _gen()
    rendered = gen.render_all(gen.load_table())
    for path, expected in rendered.items():
        assert path.read_bytes() == expected.encode("utf-8"), (
            f"{path.relative_to(ROOT)} is stale; run `python tools/gen_heap_kinds.py --write`"
        )


def test_inventory_preserves_active_ids_and_retires_holes() -> None:
    kinds = _gen().load_table()
    assert [(row["name"], row["id"]) for row in kinds if row["id"] < 200] == [
        ("OBJECT", 100)
    ]
    dense = [row["id"] for row in kinds if row["id"] >= 200]
    assert dense == [
        value for value in range(200, 265) if value not in (205, 215, 217, 220, 231)
    ]
    assert next(row for row in kinds if row["name"] == "CELL")["id"] == 258
    by_name = {row["name"]: row for row in kinds}
    assert by_name["WEAKREF"]["id"] == 256
    assert by_name["NATIVE_DESCRIPTOR"]["id"] == 257
    assert by_name["FRAME_BINDINGS"]["id"] == 259
    assert by_name["CONTEXT_BITMAP_NODE"]["id"] == 260
    assert by_name["CONTEXT_COLLISION_NODE"]["id"] == 261
    assert by_name["FROZENDICT"]["id"] == 263
    assert kinds[-1]["name"] == "LAZY_IMPORT"
    assert by_name["LAZY_IMPORT"]["id"] == 264
    assert by_name["LAZY_IMPORT"]["edges"] == "fixed"
    assert by_name["ENCODING_MAP"]["id"] == 262
    assert by_name["ENCODING_MAP"]["edges"] == "none"


def test_green_reference_holders_carry_closed_acyclic_capabilities() -> None:
    kinds = _gen().load_table()
    green_ref_holders = [
        row for row in kinds if row["cycle"] == "never" and row["edges"] != "none"
    ]
    assert green_ref_holders
    capability_holders = [
        row for row in green_ref_holders if row["publication"] == "python"
    ]
    assert {row["name"]: row["acyclic_capability"] for row in capability_holders} == {
        "RANGE": "int_triplet",
        "BUFFER2D": "int_cells",
    }
    assert {
        row["name"]
        for row in green_ref_holders
        if row["publication"] == "linear_unpublished"
    } == {"LIST_BUILDER", "CALLARGS"}
    by_name = {row["name"]: row for row in kinds}
    assert by_name["RANGE"]["acyclic_slots"] == {
        "start": "int",
        "stop": "int",
        "step": "int",
    }
    assert by_name["CODE"]["acyclic_capability"] == "none"
    assert by_name["CODE"]["acyclic_slots"] == {}
    assert by_name["CODE"]["cycle"] == "dynamic"
    assert by_name["CODE"]["track"] == "code_dynamic"
    assert by_name["BUFFER2D"]["acyclic_slots"] == {"cell": "int"}


def test_code_payload_tracking_cannot_be_replaced_by_a_blanket_green_claim(
    tmp_path: Path,
) -> None:
    gen = _gen()
    source = gen.TABLE.read_text(encoding="utf-8")
    source = source.replace(
        'cycle = "dynamic"\ntrack = "code_dynamic"', 'cycle = "never"', 1
    )
    table = tmp_path / "heap_kinds.toml"
    table.write_text(source, encoding="utf-8")
    with pytest.raises(
        ValueError, match="GREEN ref-holder CODE requires an acyclic capability"
    ):
        gen.load_table(table)


@pytest.mark.parametrize("retired_id", [205, 215, 217, 220, 231])
def test_retired_heap_ids_cannot_be_reused_or_silently_removed(
    tmp_path: Path, retired_id: int
) -> None:
    gen = _gen()
    source = gen.TABLE.read_text(encoding="utf-8")
    table = tmp_path / "heap_kinds.toml"
    table.write_text(
        source.replace("id = 206", f"id = {retired_id}", 1), encoding="utf-8"
    )
    with pytest.raises(ValueError, match="never be reused"):
        gen.load_table(table)
    table.write_text(
        source.replace("retired_ids = [205, 215, 217, 220, 231]", "retired_ids = []"),
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="allocated ABI domain"):
        gen.load_table(table)
    rendered = gen.render_all(gen.load_table())
    assert rendered[gen.OUT_RUNTIME].count("None, // Retired ABI slot") == 5
    for output in rendered.values():
        assert "DICT_BUILDER" not in output and "SET_BUILDER" not in output
        assert "DictBuilder" not in output and "SetBuilder" not in output


def test_cpython_weakref_policy_is_explicit_and_exact() -> None:
    by_name = {row["name"]: row for row in _gen().load_table()}
    allowed = {name for name, row in by_name.items() if row["weakref"] == "allow"}
    assert allowed == {
        "MEMORYVIEW",
        "FUNCTION",
        "BOUND_METHOD",
        "MODULE",
        "TYPE",
        "GENERATOR",
        "SET",
        "FROZENSET",
        "CODE",
        "GENERIC_ALIAS",
        "ASYNC_GENERATOR",
    }
    assert {name for name, row in by_name.items() if row["weakref"] == "class"} == {
        "OBJECT",
        "LIST",
        "FOREIGN",
        "CLASSMETHOD",
        "STATICMETHOD",
        "PROPERTY",
    }
    for descriptor in ("LIST", "CLASSMETHOD", "STATICMETHOD", "PROPERTY"):
        assert by_name[descriptor]["layout"] == "object"
        assert by_name[descriptor]["shape"] == "class"
    for denied in ("DICT", "EXCEPTION", "SUPER", "UNION", "NATIVE_DESCRIPTOR"):
        assert by_name[denied]["weakref"] == "deny"
    # The generated facts enter native construction once. All registration,
    # including exact builtins, projects the sealed class-owned admission.
    storage = (ROOT / "runtime/molt-runtime/src/object/class_storage.rs").read_text(
        encoding="utf-8"
    )
    native = _rust_function(storage, "native")
    assert "heap_weakref_policy(type_id)" in native
    assert "HeapWeakrefPolicy::Allow" in native
    weakref = (ROOT / "runtime/molt-runtime/src/object/weakref.rs").read_text(
        encoding="utf-8"
    )
    supports = _rust_function(weakref, "object_supports_weakrefs")
    assert "heap_weakref_policy" not in supports
    assert "is_builtin_class_bits" not in supports
    assert "class_slots_info(_py, class_ptr)" in supports
    assert ".is_some_and(|info| info.allows_weakref)" in supports


def test_cycle_policy_models_cpython_dynamic_container_tracking() -> None:
    by_name = {row["name"]: row for row in _gen().load_table()}
    assert by_name["DICT"]["cycle"] == "dynamic"
    assert by_name["TUPLE"]["cycle"] == "dynamic"
    assert by_name["SLICE"]["cycle"] == "always"
    assert by_name["RANGE"]["cycle"] == "never"
    assert by_name["CODE"]["cycle"] == "dynamic"
    assert by_name["DICT"]["track"] == "dict_dynamic"
    assert by_name["TUPLE"]["track"] == "tuple_dynamic"
    assert by_name["OBJECT"]["track"] == "always"


def test_every_kind_gets_one_generated_direct_lifecycle_handler() -> None:
    gen = _gen()
    kinds = gen.load_table()
    rendered = gen.render_runtime(kinds)
    handler_body = rendered.split("pub(crate) const fn heap_lifecycle_handler", 1)[
        1
    ].split("pub(crate) const fn heap_kind_uses_object_layout", 1)[0]
    assert handler_body.count("=> Some(HeapLifecycleHandler::") == len(kinds)
    for row in kinds:
        variant = gen._variant(str(row["name"]).lower())
        assert (
            f"TYPE_ID_{row['name']} => Some(HeapLifecycleHandler::{variant})"
            in handler_body
        )

    for field in (
        "drop",
        "metrics",
        "weakref",
        "cycle",
        "layout",
        "shape",
        "publication",
        "external_gc",
        "acyclic_capability",
    ):
        policy_body = rendered.split(f"pub(crate) const fn heap_{field}_policy", 1)[
            1
        ].split("\n}\n", 1)[0]
        assert policy_body.count("=> Some(") == len(kinds), field


def test_runtime_visit_and_clear_dispatch_are_exhaustive_without_wildcards() -> None:
    gen = _gen()
    source = (ROOT / "runtime/molt-runtime/src/object/heap_lifecycle.rs").read_text(
        encoding="utf-8"
    )
    visit = _rust_function(source, "visit_payload_owned_values")
    clear = _rust_function(source, "clear_cycle_edges_with_sink")
    for row in gen.load_table():
        variant = f"HeapLifecycleHandler::{gen._variant(str(row['name']).lower())}"
        assert variant in visit, f"visit dispatch omits {row['name']}"
        assert variant in clear, f"clear dispatch omits {row['name']}"
    assert "_ =>" not in visit
    assert "_ =>" not in clear
    projection = _rust_function(source, "visit_owned_values")
    local_edges = _rust_function(source, "visit_local_owned_gc_edges")
    assert "visit_local_owned_gc_edges(py, ptr," in projection
    assert "visit_payload_owned_values(py, ptr," in local_edges
    assert "visit_physical_owned_edges(ptr, visit)" in local_edges


def test_gc_deleted_legacy_type_id_traverse_and_clear_switches() -> None:
    source = (ROOT / "runtime/molt-runtime/src/object/gc.rs").read_text(
        encoding="utf-8"
    )
    traverse = source.split("pub(crate) unsafe fn molt_traverse", 1)[1].split(
        "/// molt's `tp_clear`", 1
    )[0]
    clear = source.split("pub(crate) unsafe fn molt_clear", 1)[1].split(
        "// The collector", 1
    )[0]
    assert "match type_id" not in traverse
    assert "match type_id" not in clear
    assert "heap_lifecycle::visit_owned_edges" in traverse
    assert "heap_lifecycle::clear_cycle_edges" in clear


def test_gc_reentrancy_is_runtime_owned_and_free_thread_fails_before_snapshot() -> None:
    gc = (ROOT / "runtime/molt-runtime/src/object/gc.rs").read_text(encoding="utf-8")
    state = (ROOT / "runtime/molt-runtime/src/state/runtime_state.rs").read_text(
        encoding="utf-8"
    )
    assert "static GC_RUNNING" not in gc
    assert "pub(crate) gc_running: AtomicBool" in state
    assert "runtime_state(py).gc_running" in gc
    collector = gc.split("pub(crate) unsafe fn collect_generation", 1)[1].split(
        "pub(crate) unsafe fn collect_cycles", 1
    )[0]
    free_thread = collector.split('if cfg!(feature = "free-threaded")', 1)[1].split(
        "// Reentrancy guard", 1
    )[0]
    assert "GcCollectStatus::UnsupportedConcurrency" in free_thread
    assert "CollectStats::failure" in free_thread
    assert "snapshot_tracked_registry" not in free_thread


@pytest.mark.parametrize(
    ("kind", "projection"),
    [
        ("DICT", "dict_dynamic"),
        ("TUPLE", "tuple_dynamic"),
        ("FOREIGN", "foreign_dynamic"),
    ],
)
def test_dynamic_tracking_requires_explicit_projection(
    tmp_path: Path, kind: str, projection: str
) -> None:
    gen = _gen()
    source = gen.TABLE.read_text(encoding="utf-8").replace(
        f'track = "{projection}"\n', "", 1
    )
    table = tmp_path / "heap_kinds.toml"
    table.write_text(source, encoding="utf-8")
    with pytest.raises(ValueError, match=f"dynamic heap kind {kind}"):
        gen.load_table(table)


def test_object_shape_abi_is_generated_from_same_authority() -> None:
    gen = _gen()
    shapes = gen.load_object_shapes()
    assert shapes[0] == {
        "name": "PLAIN",
        "id": 0,
        "family": "plain",
        "resource_slot0": "none",
        "class_fields": True,
        "object_new": True,
        "extends": None,
    }
    assert {row["name"] for row in shapes} >= {
        "GENERIC_TASK_PAYLOAD",
        "DICT_SUBCLASS",
        "FUNCTOOLS_PARTIAL",
        "ITERTOOLS_ZIP_LONGEST",
    }
    rendered = gen.render_all(gen.load_table())[gen.OUT_CORE]
    assert "pub enum ObjectShapeId" in rendered
    assert rendered.count("=> Self::") == len(shapes)
    core = (ROOT / "runtime/molt-runtime-core/src/lib.rs").read_text(encoding="utf-8")
    assert "pub enum ObjectShapeId" not in core
    assert "ObjectShapeId" in core
    assert "object_shape_lifecycle_family" in core


def test_no_manual_heap_policy_or_shape_authority_survives() -> None:
    runtime = ROOT / "runtime"
    object_shape_enums = []
    policy_enums = []
    for path in runtime.rglob("*.rs"):
        source = path.read_text(encoding="utf-8")
        if "enum ObjectShapeId" in source:
            object_shape_enums.append(path.relative_to(ROOT).as_posix())
        if "enum HeapLifecycleHandler" in source:
            policy_enums.append(path.relative_to(ROOT).as_posix())
    assert sorted(object_shape_enums) == [
        "runtime/molt-runtime-core/src/heap_kinds_generated.rs"
    ]
    assert sorted(policy_enums) == [
        "runtime/molt-runtime/src/object/heap_kinds_generated.rs"
    ]
    assert all(
        set(row)
        == {
            "name",
            "id",
            "family",
            "resource_slot0",
            "class_fields",
            "object_new",
            "extends",
        }
        for row in _gen().load_object_shapes()
    ), "shape lifecycle and native-resource facts must remain generated"
    descriptor_consumers = []
    for path in (runtime / "molt-runtime/src").rglob("*.rs"):
        if path.name == "heap_kinds_generated.rs":
            continue
        production = path.read_text(encoding="utf-8").split(
            "#[cfg(test)]\nmod tests {", 1
        )[0]
        if "heap_kind_descriptor(" in production:
            descriptor_consumers.append(path.relative_to(ROOT).as_posix())
    assert descriptor_consumers == [], (
        "cold audit descriptor leaked back into runtime dispatch: "
        f"{descriptor_consumers}"
    )


def test_every_generated_object_shape_has_visit_clear_and_terminal_dispatch() -> None:
    gen = _gen()
    source = (ROOT / "runtime/molt-runtime/src/object/mod.rs").read_text(
        encoding="utf-8"
    )
    generated = (
        ROOT / "runtime/molt-runtime-core/src/heap_kinds_generated.rs"
    ).read_text(encoding="utf-8")
    visit = source.split("pub(crate) unsafe fn object_shape_visit_owned_edges", 1)[
        1
    ].split("pub(crate) unsafe fn object_shape_clear_cycle_edges", 1)[0]
    clear = source.split("pub(crate) unsafe fn object_shape_clear_cycle_edges", 1)[
        1
    ].split("pub(crate) unsafe fn dec_ref_ptr", 1)[0]
    for row in gen.load_object_shapes():
        variant = f"ObjectShapeId::{gen._variant(str(row['name']).lower())}"
        assert generated.count(variant) >= 2, (
            f"generated projections omit {row['name']}"
        )
    assert "object_shape_lifecycle_family(shape)" in visit
    assert "object_shape_lifecycle_family(shape)" in clear
    assert "DetachedResource::Functools" in clear
    assert "DetachedResource::Itertools" in clear
    assert "Vec::with_capacity" not in clear
    assert "DetachedEdgeSink" in clear


def test_variable_gc_edges_use_one_prereserved_detach_sink() -> None:
    lifecycle = (ROOT / "runtime/molt-runtime/src/object/heap_lifecycle.rs").read_text(
        encoding="utf-8"
    )
    gc = (ROOT / "runtime/molt-runtime/src/object/gc.rs").read_text(encoding="utf-8")
    generator_clear = lifecycle.split("unsafe fn detach_generator_owned_edges", 1)[
        1
    ].split("pub(crate) unsafe fn clear_cycle_edges", 1)[0]
    assert "detach_if_heap" in generator_clear
    assert "GeneratorEdgeSlot::ALL" in generator_clear
    assert "for slot in generator_capture_slots(ptr)" in generator_clear
    captures = _rust_function(lifecycle, "generator_capture_slots")
    assert "GENERATOR_CONTROL_BYTES as usize..payload_size" in captures
    assert ".step_by(SEQUENCE_STORAGE_WORD_BYTES)" in captures
    delete_garbage = _rust_function(gc, "collect_generation")
    clear_node = _rust_function(gc, "clear_node")
    runtime_clear = clear_node.split("GcNode::Runtime(ptr) =>", 1)[1].split(
        "GcNode::Native(address) =>", 1
    )[0]
    assert "clear_cycle_edges_with_sink(py, ptr.0, detached)" in runtime_clear
    assert "native_gc_node_clear(address)" in clear_node
    assert "release_all" not in clear_node
    assert "DetachedEdgeSink::try_with_capacities" not in clear_node
    assert "DetachedEdgeSink::try_with_capacities" in delete_garbage
    assert (
        "clear_node(py, scratch.candidates[candidate_index].node, &mut detached)"
        in delete_garbage
    )
    assert (
        "detached.try_ensure_capacities(required_edges, required_resources)"
        in delete_garbage
    )
    assert "detached.release_all(py)" in delete_garbage
    reserve_pos = delete_garbage.index("DetachedEdgeSink::try_with_capacities")
    revalidate_pos = delete_garbage.index("detached.try_ensure_capacities")
    clear_pos = delete_garbage.index("clear_node(")
    release_pos = delete_garbage.index("detached.release_all(py)")
    assert reserve_pos < revalidate_pos < clear_pos < release_pos
    release_boundary = "molt_cpython_abi::api::errors::with_preserved_error(|| detached.release_all(py))"
    assert release_boundary in delete_garbage
    detach_loop = delete_garbage[
        delete_garbage.rfind(
            "for &candidate_index", 0, clear_pos
        ) : delete_garbage.index(release_boundary)
    ]
    assert "&scratch.final_unreachable" in detach_loop
    assert detach_loop.rstrip().endswith("}"), (
        "release must follow the whole detach phase"
    )


def test_gc_clear_handlers_are_detach_only_until_sink_release() -> None:
    lifecycle = (ROOT / "runtime/molt-runtime/src/object/heap_lifecycle.rs").read_text(
        encoding="utf-8"
    )
    # Both production detach authorities must remain release-free. Selecting
    # their bodies also excludes the later Rust tests' legitimate teardown.
    clear = "\n".join(
        _rust_function(lifecycle, name)
        for name in ("clear_cycle_edges_with_sink", "detach_terminal_owned_edges")
    )
    for forbidden in (
        "dec_ref_bits(",
        "dec_ref_ptr(",
        "weakref_object_release(",
        "weakcontainer_clear_state(",
        "asyncgen_clear_owned_edges(",
        "exception_release_detached_edges(",
        "release_all(",
    ):
        assert forbidden not in clear, f"detach authority releases through {forbidden}"
    assert "weakref_object_detach_owned_edges" in clear
    assert "weakcontainer_detach_state" in clear
    assert "asyncgen_detach_owned_edges" in clear


@pytest.fixture
def detach_audit_source(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    path = tmp_path / "runtime/molt-runtime/src/object/heap_lifecycle.rs"
    path.parent.mkdir(parents=True)
    path.write_text(
        """pub(crate) unsafe fn clear_cycle_edges_with_sink() {
    weakref_object_detach_owned_edges();
    weakcontainer_detach_state();
    asyncgen_detach_owned_edges();
    if nested_condition {
        for edge in edges {
            sink.detach_if_heap(edge);
        }
    }
    // inject mutable release
}

pub(crate) unsafe fn detach_terminal_owned_edges() {
    clear_cycle_edges_with_sink();
    if nested_condition {
        for edge in immutable_edges {
            sink.detach_if_heap(edge);
        }
    }
    // inject terminal release
}

fn actual_release_boundary() {
    sink.release_all(py);
}

#[cfg(test)]
mod tests {
    fn legitimate_teardown() {
        dec_ref_bits(py, value);
        dec_ref_ptr(py, ptr);
        weakref_object_release(py, ptr);
        weakcontainer_clear_state(py, ptr);
        asyncgen_clear_owned_edges(py, ptr);
        exception_release_detached_edges(py, edges);
    }
}
""",
        encoding="utf-8",
    )
    monkeypatch.setitem(globals(), "ROOT", tmp_path)
    return path


def test_detach_audit_excludes_later_release_and_test_teardown(
    detach_audit_source: Path,
) -> None:
    test_gc_clear_handlers_are_detach_only_until_sink_release()


@pytest.mark.parametrize("owner", ["mutable", "terminal"])
@pytest.mark.parametrize(
    "forbidden",
    [
        "dec_ref_bits(",
        "dec_ref_ptr(",
        "weakref_object_release(",
        "weakcontainer_clear_state(",
        "asyncgen_clear_owned_edges(",
        "exception_release_detached_edges(",
        "release_all(",
    ],
)
def test_detach_audit_still_rejects_release_inside_each_authority(
    detach_audit_source: Path, owner: str, forbidden: str
) -> None:
    source = detach_audit_source.read_text(encoding="utf-8")
    marker = f"// inject {owner} release"
    assert source.count(marker) == 1
    detach_audit_source.write_text(
        source.replace(marker, f"{forbidden}py, value);"), encoding="utf-8"
    )
    with pytest.raises(AssertionError, match=re.escape(forbidden)):
        test_gc_clear_handlers_are_detach_only_until_sink_release()


def test_terminal_object_shape_dealloc_has_no_rediscovery_lane() -> None:
    source = (ROOT / "runtime/molt-runtime/src/object/mod.rs").read_text(
        encoding="utf-8"
    )
    physical = source.split("match heap_drop_policy(type_id)", 1)[1].split(
        "release_ptr(ptr)", 1
    )[0]
    assert "HeapDropPolicy::ObjectShape" in physical
    for forbidden in (
        "object_poll_fn",
        "poll_fn_addr",
        "issubclass_bits",
        "operator_drop_instance",
        "itertools_drop_instance",
        "functools_drop_instance",
        "types_drop_instance",
    ):
        assert forbidden not in physical


def test_terminal_dealloc_has_one_detach_authority_and_no_release_switch() -> None:
    source = (ROOT / "runtime/molt-runtime/src/object/mod.rs").read_text(
        encoding="utf-8"
    )
    terminal = source.split("let class_edge = match retirement {", 1)[1].split(
        "release_ptr(ptr);", 1
    )[0]
    assert terminal.count("detach_terminal_owned_edges(py, ptr") == 1
    assert "TerminalRetirement::ReleaseInPlace =>" in terminal
    assert "heap_lifecycle::release_owned_in_place(py, ptr)" in terminal
    assert terminal.index(
        "if retirement == heap_lifecycle::TerminalRetirement::Detach"
    ) < terminal.index("detach_terminal_owned_edges")
    assert terminal.index("detach_terminal_owned_edges") < terminal.index(
        "terminal_edges.release_all(py)"
    )
    physical = terminal.split("match heap_drop_policy(type_id)", 1)[1]
    assert "dec_ref_bits(" not in physical
    assert "dec_ref_ptr(" not in physical
    assert "object_shape_terminal_drop" not in source
    assert "object_shape_drop_detached_resources" not in source
    assert "DetachedResource::RuntimeView" in terminal
    assert "runtime_object_destroyed" not in source


def test_terminal_metrics_commit_only_after_no_unwind_resource_teardown() -> None:
    source = (ROOT / "runtime/molt-runtime/src/object/mod.rs").read_text(
        encoding="utf-8"
    )
    terminal = _rust_function(source, "dec_ref_ptr_terminal_body")
    teardown = terminal.index("terminal_resource_drop_no_unwind")
    release = terminal.index("release_ptr(ptr)")
    metrics = terminal.index("record_terminal_deallocation")
    assert teardown < release < metrics
    guard = _rust_function(source, "terminal_resource_drop_no_unwind")
    assert "catch_unwind" in guard
    assert "std::process::abort()" in guard


def test_refcount_edges_inline_only_the_release_fast_path() -> None:
    """Every runtime ``dec_ref``/``inc_ref`` call site inlines these edges.

    Rejected-header aborts, C-view bridge transactions, diagnostics and the
    rc->0 finalize/free transaction stay out of line: an inlined copy of the
    terminal transaction costs kilobytes of code at every call site.
    """
    source = (ROOT / "runtime/molt-runtime/src/object/mod.rs").read_text(
        encoding="utf-8"
    )
    release = _rust_function(source, "dec_ref_ptr_with_validated_type_id")
    retain = _rust_function(source, "inc_ref_ptr")
    for edge in (release, retain):
        for cold in (
            "eprintln!",
            "std::env::var",
            "Backtrace",
            "GLOBAL_BRIDGE",
            "run_object_finalizer_in_revival_window",
            "weakref_clear_for_ptr",
            "heap_drop_policy",
        ):
            assert cold not in edge, f"inlined refcount edge carries {cold}"
    # The inline(always) header transitions those edges expand stay cold-free.
    for method in ("retain_owned_mirrored", "release_owned"):
        assert source.count(f"fn {method}(") == 1
        body = source.split(f"fn {method}(", 1)[1].split("\n    }\n", 1)[0]
        assert "eprintln!" not in body and "GLOBAL_BRIDGE" not in body
    assert "dec_ref_ptr_terminal(" in release
    for outlined in (
        "dec_ref_ptr_terminal",
        "release_abi_view_owner",
        "retain_owned_abi_view",
    ):
        assert "#[inline(never)]" in _rust_attributes(source, outlined)
    # One cached gate admits the outlined tracers; a knob outside it is dead.
    knob = re.compile(r"\b((?:trace|debug)_[a-z_]+)\(\)")
    gate = set(knob.findall(_rust_function(source, "rc_transition_trace_enabled")))
    for tracer in (
        "trace_dec_ref_transition",
        "trace_inc_ref_before",
        "trace_inc_ref_after",
    ):
        used = set(knob.findall(_rust_function(source, tracer)))
        assert used and used <= gate, f"{tracer} reads knobs outside the gate"


def test_opaque_external_custody_is_explicit_not_silently_dynamic() -> None:
    by_name = {row["name"]: row for row in _gen().load_table()}
    assert by_name["NATIVE_HANDLE"]["external_gc"] == "opaque_rust_arc"
    assert by_name["FOREIGN"]["external_gc"] == "cpython_bridge"
    for name in ("NATIVE_HANDLE", "FOREIGN"):
        assert by_name[name]["edges"] == "none"
    assert by_name["NATIVE_HANDLE"]["cycle"] == "never"
    assert by_name["NATIVE_HANDLE"]["track"] == "never"
    assert by_name["FOREIGN"]["cycle"] == "dynamic"
    assert by_name["FOREIGN"]["track"] == "foreign_dynamic"
    foreign = (ROOT / "runtime/molt-runtime/src/object/foreign.rs").read_text(
        encoding="utf-8"
    )
    bridge = (ROOT / "runtime/molt-cpython-abi/src/bridge.rs").read_text(
        encoding="utf-8"
    )
    foreign_new = _rust_function(foreign, "foreign_new")
    assert "molt_foreign_object_is_gc_capable(c_ptr)" in foreign_new
    assert "&& !super::gc::native_gc_is_enrolled(c_ptr)" in foreign_new
    assert foreign_new.index("native_gc_is_enrolled") < foreign_new.index(
        "alloc_object_zeroed_unpublished_with_aux"
    )
    assert foreign_new.index("*(ptr as *mut usize) = c_ptr") < foreign_new.index(
        "gc_publish_initialized"
    )
    lifecycle = (ROOT / "runtime/molt-runtime/src/object/heap_lifecycle.rs").read_text(
        encoding="utf-8"
    )
    projection = _rust_function(lifecycle, "projected_track_state")
    foreign_projection = projection.split("HeapTrackProjection::ForeignDynamic =>", 1)[
        1
    ].split("HeapTrackProjection::DictDynamic", 1)[0]
    assert "molt_foreign_object_is_gc_capable(address)" in foreign_projection
    assert "&& super::gc::native_gc_is_enrolled(address)" in foreign_projection
    # No Molt payload edges does not mean no cross-runtime custody edge. The
    # shared collector traverses the enrolled C identity through its own ABI.
    gc = (ROOT / "runtime/molt-runtime/src/object/gc.rs").read_text(encoding="utf-8")
    traverse = _rust_function(gc, "traverse_node")
    assert "super::TYPE_ID_FOREIGN" in traverse
    assert "if native_gc_is_enrolled(address)" in traverse
    assert "visit(GcNode::Native(address))" in traverse
    assert "visit_native_owned_edges(address," in traverse
    native_visit = _rust_function(gc, "visit_native_owned_edges")
    assert "molt_cpython_abi::native_gc_node_visit(" in native_visit
    assert "native_gc_visit_edge" in native_visit
    assert "result == 0" in native_visit
    assert "tp_is_gc" in bridge and "Py_TPFLAGS_HAVE_GC" in bridge
    native = (ROOT / "runtime/molt-runtime/src/object/native_handle.rs").read_text(
        encoding="utf-8"
    )
    assert "unsafe trait NativeHandleNoMoltEdges" in native
    assert "native_handle_new<T: NativeHandleNoMoltEdges>" in native


def test_generator_rejects_missing_or_unknown_acyclic_capability(
    tmp_path: Path,
) -> None:
    gen = _gen()
    source = gen.TABLE.read_text(encoding="utf-8").replace(
        'acyclic_capability = "int_triplet"\n',
        "",
        1,
    )
    table = tmp_path / "heap_kinds.toml"
    table.write_text(source, encoding="utf-8")
    with pytest.raises(ValueError, match="GREEN ref-holder RANGE"):
        gen.load_table(table)
    table.write_text(
        gen.TABLE.read_text(encoding="utf-8").replace(
            'acyclic_capability = "int_triplet"',
            'acyclic_capability = "hand_wavy_prose"',
            1,
        ),
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="invalid acyclic capability for RANGE"):
        gen.load_table(table)
    table.write_text(
        gen.TABLE.read_text(encoding="utf-8").replace(
            'start = "int"',
            'start = "nested_tuple"',
            1,
        ),
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="invalid acyclic edge domains for RANGE"):
        gen.load_table(table)


def test_canonical_heap_cache_is_runtime_owned_and_has_no_losing_candidate_lane() -> (
    None
):
    builders = (ROOT / "runtime/molt-runtime/src/object/builders.rs").read_text(
        encoding="utf-8"
    )
    runtime_state_source = (
        ROOT / "runtime/molt-runtime/src/state/runtime_state.rs"
    ).read_text(encoding="utf-8")
    classifier = (ROOT / "runtime/molt-runtime/src/object/string_intern.rs").read_text(
        encoding="utf-8"
    )
    sys_ext = (ROOT / "runtime/molt-runtime/src/builtins/sys_ext.rs").read_text(
        encoding="utf-8"
    )
    lifecycle = (ROOT / "runtime/molt-runtime/src/state/lifecycle.rs").read_text(
        encoding="utf-8"
    )

    assert "pub(crate) struct CanonicalObjectCache" in builders
    assert "canonical_objects: CanonicalObjectCache" in runtime_state_source
    assert (
        "crate::object::builders::intern_string_owned(_py, source)"
        in _rust_function(sys_ext, "molt_sys_intern_attached_body")
    )
    intern = _rust_function(builders, "intern_string_owned")
    assert "alloc_interned_string(py, bytes)" in intern
    assert "runtime_state(py).canonical_objects" in intern
    assert "clear_builder_singletons(_py, state)" in lifecycle
    for deleted in (
        "EMPTY_TUPLE_PTR",
        "EMPTY_STRING_PTR",
        "EMPTY_BYTES_PTR",
        "ASCII_CHARS",
        "molt_string_intern_pool",
        "InternedPtr",
        "leaks harmlessly",
        "intern_table",
    ):
        assert deleted not in builders + sys_ext
    assert "Box::leak" not in classifier
    clear = builders.split("pub(crate) fn clear_builder_singletons", 1)[1].split(
        "pub(crate) fn alloc_bytearray", 1
    )[0]
    assert "std::collections::HashSet" not in clear and "released.insert" not in clear
    compact_clear = re.sub(r"\s+", "", clear)
    assert "singleton_ptrs" in clear and ".chain(owned_interned)" in compact_clear
    assert "entry.custody==InternedStringCustody::PoolImmortal" in compact_clear
    assert "interned.into_values()" in compact_clear


def test_raw_object_publication_is_explicit_on_every_backend_representation() -> None:
    builders = (ROOT / "runtime/molt-runtime/src/object/builders.rs").read_text(
        encoding="utf-8"
    )
    allocator = (ROOT / "runtime/molt-runtime/src/object/mod.rs").read_text(
        encoding="utf-8"
    )
    arena = (ROOT / "runtime/molt-runtime/src/arena.rs").read_text(encoding="utf-8")
    walker = (ROOT / "runtime/molt-backend-native/src/codegen_ssa/direct.rs").read_text(
        encoding="utf-8"
    )
    wasm_manifest = (ROOT / "runtime/runtime_abi.toml").read_text(encoding="utf-8")

    assert builders.count("alloc_object_zeroed_unpublished_with_aux(") >= 2
    # HF-198: the runtime body is attached and its C export is generated.
    assert "fn molt_object_publish_initialized_attached_body(" in builders
    attached_export = (
        ROOT / "runtime/molt-runtime/src/attached_exports_generated/object/builders.rs"
    ).read_text(encoding="utf-8")
    assert (
        'pub unsafe extern "C" fn molt_object_publish_initialized(' in attached_export
    )
    unpublished_allocator = allocator.split(
        "fn alloc_object_zeroed_with_aux_policy", 1
    )[1].split("pub(crate) fn alloc_object(", 1)[0]
    assert unpublished_allocator.index(
        "initialize_flags_gc_unpublished(header, head_flag)"
    ) < unpublished_allocator.index("gc_track_if_cyclic")
    assert "gc_mark_unpublished" not in allocator
    arena_alloc = _rust_function(arena, "molt_arena_alloc_object_attached_body")
    assert "crate::object::alloc_scoped_boxed_object(_py, size_bits" in arena_alloc
    assert "initialize_flags_gc_unpublished" not in arena_alloc
    scoped_allocator = _rust_function(allocator, "alloc_scoped_boxed_object")
    size_check = scoped_allocator.index("boxed_object_total_size(py, payload_bits)")
    plan_check = scoped_allocator.index("object_allocation_plan(total_size)")
    layout_check = scoped_allocator.index("plan.storage(kind, GC_HEAD)")
    allocation = scoped_allocator.index("allocate(layout.size())")
    assert size_check < plan_check < layout_check < allocation
    plan_refusal = scoped_allocator[plan_check:allocation]
    assert "record_memory_error_without_allocation(py)" in plan_refusal
    assert "return MoltObject::none().bits()" in plan_refusal
    assert "HEADER_FLAG_SCOPED | HEADER_FLAG_RAW_ALLOC" in scoped_allocator
    assert scoped_allocator.index(
        "initialize_flags_gc_unpublished"
    ) < scoped_allocator.index("gc::gc_track_if_cyclic")
    assert "gc_publish_initialized" not in scoped_allocator
    assert "gc_mark_unpublished" not in scoped_allocator
    assert "gc_mark_unpublished" not in arena
    allocation = walker.split(" fn alloc_op(", 1)[1].split("\n    }", 1)[0]
    assert (
        allocation.index("RuntimeFn::Alloc,")
        < allocation.index("RuntimeFn::ObjectPublishInitialized")
        < allocation.index("self.bind(")
    )
    assert 'runtime_name = "molt_object_publish_initialized"' in wasm_manifest


@pytest.mark.parametrize("policy", [None, '"managed"', "1"])
def test_object_shape_requires_explicit_physical_field_policy(
    tmp_path: Path, policy: str | None
) -> None:
    gen = _gen()
    source = gen.TABLE.read_text(encoding="utf-8")
    table = tmp_path / "heap_kinds.toml"
    for field in ("class_fields", "object_new"):
        assert f"{field} = true\n" in source
        replacement = "" if policy is None else f"{field} = {policy}\n"
        changed = source.replace(f"{field} = true\n", replacement, 1)
        table.write_text(changed, encoding="utf-8")
        with pytest.raises(ValueError, match=f"object-shape {field}"):
            gen.load_object_shapes(table)
