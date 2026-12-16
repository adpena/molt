"""Binding reads in source loops before typed loop analysis (HF-1185).

The Rust issuer preserves the source iteration and store sites. Only TIR has
the facts to replace them. CPython observations live in fused_loop_semantics,
vec_reduction_in_function and locals_mutation_semantics.
"""

from __future__ import annotations

import inspect

import pytest

from tests.namespace_summary_test_support import rust_own_namespace_writes

from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.frontend import SimpleTIRGenerator

pytestmark = pytest.mark.usefixtures("host_syntax_facts")

TARGETS = [(3, 12), (3, 13), (3, 14)]


def _module_ops(
    source: str,
    target_python: tuple[int, int],
) -> dict[str, list[dict]]:
    gen = SimpleTIRGenerator(module_name="__main__", target_python=target_python)
    gen.visit(gen.prepare_source(source))
    functions = gen.to_json()["functions"]
    return {func["name"]: func["ops"] for func in functions}


def _function_ops(
    source: str,
    name: str,
    target_python: tuple[int, int],
) -> list[dict]:
    ops = _module_ops(source, target_python)
    return ops[f"py.__main__.{name}"]


def _kinds(ops: list[dict]) -> set[str]:
    return {op["kind"] for op in ops}


def _vector_kinds(ops: list[dict]) -> set[str]:
    return {kind for kind in _kinds(ops) if kind.startswith("vec_")}


REDUCTIONS = """
def reduce_list(callback):
    seq = [1, 2, 3]
    total = 0
    for item in seq:
        total += item
    return total, item

def reduce_tuple_product(callback):
    seq = (2, 3, 4)
    product = 1
    for item in seq:
        product = product * item
    return product

def reduce_min(callback):
    seq = [3, 1, 2]
    best = 10
    for item in seq:
        if item < best:
            best = item
    return best

def reduce_max(callback):
    seq = [3, 1, 2]
    best = -10
    for item in seq:
        if best < item:
            best = item
    return best

def reduce_list_after_call(callback):
    seq = [1, 2, 3]
    total = 0
    callback()
    for item in seq:
        total += item
    return total

def total_after_call(callback):
    total = 0.5
    callback()
    seq = [1, 2, 3]
    for item in seq:
        total += item
    return total

def reduce_parameter(seq):
    total = 0
    for item in seq:
        total += item
    return total

def reduce_set(callback):
    seq = {1, 2, 3}
    total = 0
    for item in seq:
        total += item
    return total

def reduce_str(callback):
    text = ""
    for char in "abc":
        text += char
    return text
"""


@pytest.mark.parametrize("target_python", TARGETS)
def test_reductions_preserve_source_iteration(
    target_python: tuple[int, int],
) -> None:
    functions = _module_ops(REDUCTIONS, target_python)
    for code in compile(REDUCTIONS, "<reductions>", "exec").co_consts:
        if inspect.iscode(code):
            ops = functions[f"py.__main__.{code.co_name}"]
            assert {"iter", "loop_start", "iter_next"} <= _kinds(ops), code.co_name
            assert not _vector_kinds(ops), code.co_name


SCOPES = """
seq = [1, 2, 3]
total = 0
for item in seq:
    total += item

class Namespace:
    values = [1, 2, 3]
    acc = 0
    for value in values:
        acc += value

async def reduce_async():
    seq = [1, 2, 3]
    total = 0
    for item in seq:
        total += item
    return total
"""


def test_namespace_and_coroutine_reductions_preserve_individual_stores() -> None:
    # A module's target is a module global, a class body's an entry of a
    # namespace mapping that may observe every store, and a coroutine's lives
    # across suspensions: one final store cannot stand for a store per item.
    for name, ops in _module_ops(SCOPES, (3, 12)).items():
        assert not _vector_kinds(ops), name


SHADOWED = """
def reduce_indexed(range, len):
    seq = [1, 2, 3]
    total = 0
    for i in range(len(seq)):
        total += seq[i]
    return total

def fill(bytearray):
    data = bytearray(16)
    i = 0
    while i < 16:
        data[i] = 97
        i += 1
    return data
"""


@pytest.mark.parametrize("target_python", TARGETS)
def test_fusion_never_follows_a_shadowed_builtin_spelling(
    target_python: tuple[int, int],
) -> None:
    for name in ("reduce_indexed", "fill"):
        ops = _function_ops(SHADOWED, name, target_python)
        assert not _vector_kinds(ops), name
        assert "bytearray_fill_range" not in _kinds(ops), name


@pytest.mark.parametrize(
    ("target_python", "frame_writer"),
    [
        ((3, 12), "observer:1"),
        ((3, 15), None),
        ((3, 15), "observer:1"),
    ],
)
def test_bytearray_fill_keeps_the_loop_and_index_store(
    target_python: tuple[int, int], frame_writer: str | None
) -> None:
    source = """
def fill():
    size = 16
    data = bytearray(size)
    i = 0
    while i < size:
        data[i] = 97
        i += 1
    return data, i
"""
    generator = SimpleTIRGenerator(
        module_name="__main__",
        target_python=target_python,
        namespace_premise=PythonNamespacePremise(
            (), 0, 0, (), (), frame_locals_writer=frame_writer
        ),
    )
    generator.namespace_own_writes = rust_own_namespace_writes(source)
    generator.visit(generator.prepare_source(source))
    (ops,) = [
        function["ops"]
        for function in generator.to_json()["functions"]
        if function["name"] == "py.__main__.fill"
    ]
    kinds = [op["kind"] for op in ops]
    assert (
        kinds.index("loop_start") < kinds.index("store_index") < kinds.index("loop_end")
    )
    assert "bytearray_fill_range" not in kinds


COUNTED = """
def counted(callback):
    i = 0
    last = -1
    while i < 10:
        last = 7
        i += 1
    return i, last

def counted_with_call(callback):
    i = 0
    while i < 10:
        callback()
        i += 1
    return i

def counted_from(start, callback):
    i = start
    while i < 10:
        i += 1
    return i
"""


@pytest.mark.parametrize("target_python", TARGETS)
def test_while_condition_is_evaluated_in_the_loop(
    target_python: tuple[int, int],
) -> None:
    for name in ("counted", "counted_with_call", "counted_from"):
        kinds = [op["kind"] for op in _function_ops(COUNTED, name, target_python)]
        assert kinds.index("loop_start") < kinds.index("loop_break_if_false"), name
        assert "loop_index_start" not in kinds, name


SPLIT_COUNTS = """
def count_words(line, callback):
    counts = {}
    for word in line.split():
        counts[word] = counts.get(word, 0) + 1
    return counts

def count_fields_after_call(line, callback):
    counts = {}
    step = 2
    callback()
    for field in line.split("|"):
        counts[field] = counts.get(field, 0) + step
    return counts

def count_maybe_unbound(line, flag):
    if flag:
        counts = {}
    for word in line.split():
        counts[word] = counts.get(word, 0) + 1
    return counts

def count_reversed(line, callback):
    counts = {}
    for word in line.split():
        counts[word] = 1 + counts.get(word, 0)
    return counts

def count_by_target(line, callback):
    counts = {}
    for word in line.split():
        counts[word] = counts.get(word, 0) + word
    return counts
"""

_SPLIT_KINDS = {"string_split_ws_dict_inc", "string_split_sep_dict_inc"}


@pytest.mark.parametrize("target_python", TARGETS)
def test_split_count_keeps_iteration_before_the_dictionary_store(
    target_python: tuple[int, int],
) -> None:
    for name in (
        "count_words",
        "count_fields_after_call",
        "count_maybe_unbound",
        "count_reversed",
        "count_by_target",
    ):
        ops = _function_ops(SPLIT_COUNTS, name, target_python)
        kinds = [op["kind"] for op in ops]
        assert kinds.index("iter_next") < kinds.index("store_index"), name
        assert not _kinds(ops) & _SPLIT_KINDS, name


INCREMENTS = """
COUNTS = {}

def increment(counts, key, step):
    counts[key] = counts.get(key, 0) + step

def increment_after_call(counts, key, callback):
    callback()
    counts[key] = counts.get(key, 0) + 1

def increment_maybe_unbound(key, flag):
    if flag:
        counts = {}
    counts[key] = counts.get(key, 0) + 1

def increment_reversed(counts, key):
    counts[key] = 1 + counts.get(key, 0)

def increment_cell(key, callback):
    counts = {}
    def reset():
        nonlocal counts
        del counts
    callback()
    counts[key] = counts.get(key, 0) + 1
    return reset

def increment_global(key, callback):
    callback()
    COUNTS[key] = COUNTS.get(key, 0) + 1
"""


@pytest.mark.parametrize("target_python", TARGETS)
def test_dict_increment_keeps_the_item_store(
    target_python: tuple[int, int],
) -> None:
    for name in ("increment", "increment_after_call"):
        kinds = _kinds(_function_ops(INCREMENTS, name, target_python))
        assert "store_index" in kinds, name
        assert "dict_str_int_inc" not in kinds, name


@pytest.mark.parametrize("target_python", TARGETS)
def test_dict_increment_declines_reads_it_cannot_move(
    target_python: tuple[int, int],
) -> None:
    # The fused op reads the dict, key and delta before ``d.get``: none of
    # those reads may raise. A callback may delete a cell or a global.
    for name in (
        "increment_maybe_unbound",
        "increment_reversed",
        "increment_cell",
        "increment_global",
    ):
        ops = _function_ops(INCREMENTS, name, target_python)
        assert "dict_str_int_inc" not in _kinds(ops), name


@pytest.mark.parametrize("target_python", TARGETS)
@pytest.mark.parametrize(
    "source",
    [
        """
def after_empty():
    total = 0
    for item in []:
        total += item
    return item
""",
        """
def after_empty():
    for item in []:
        pass
    return item
""",
        """
def after_empty():
    for item in range(0):
        pass
    return item
""",
        """
def after_empty():
    item = 1
    if True:
        del item
    return item
""",
        """
def after_empty():
    def capture():
        return item
    for item in []:
        pass
    return item
""",
        """
async def after_empty():
    for item in []:
        pass
    return item
""",
    ],
)
def test_source_binding_fact_guards_empty_loop_and_deleted_local(source, target_python):
    # The source program establishes the oracle independently of emitter state.
    # Lowering must preserve that local-read failure across every storage form.
    namespace = {}
    exec(compile(source, "<binding-oracle>", "exec"), namespace)
    function = namespace["after_empty"]
    if inspect.iscoroutinefunction(function):
        coroutine = function()
        try:
            with pytest.raises(UnboundLocalError) as error:
                coroutine.send(None)
        finally:
            coroutine.close()
    else:
        with pytest.raises(UnboundLocalError) as error:
            function()
    ops = _module_ops(source, target_python)
    assert any(
        op["kind"] == "const_str" and op["s_value"] == str(error.value)
        for name, body in ops.items()
        if name.startswith("py.__main__.after_empty")
        for op in body
    )
