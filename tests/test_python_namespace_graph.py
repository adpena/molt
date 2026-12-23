from __future__ import annotations

from dataclasses import FrozenInstanceError, replace
from itertools import permutations
from pathlib import Path

import pytest

from tests.namespace_summary_test_support import seeded_admission

from molt.target_python import _DEFAULT_TARGET_PYTHON_VERSION

from molt.compiler_analysis.python_identity_catalog_generated import (
    CANONICAL_IMPORT_IDENTITIES,
    ALL_INVALID_MEMBERS,
    NO_INVALID_MEMBERS,
    PythonMember,
)
from molt.compiler_analysis.python_namespace_graph import (
    NO_GRAPH_NAMESPACE_WRITES,
    PythonNamespacePremise,
    graph_python_namespace_writes,
    python_namespace_binding_policy,
)
from molt.compiler_analysis.python_binding_flow import PythonBindingPolicy
from molt.compiler_analysis.python_namespace_writes import PythonNamespaceWrite
from molt.compiler_analysis.python_source_keys import PythonSourceKey

pytestmark = pytest.mark.usefixtures("host_syntax_facts")

# A global import redirect makes every canonical provider noncanonical (M7).
ALL_CANONICAL = tuple(sorted(CANONICAL_IMPORT_IDENTITIES))


def test_namespace_graph_groups_source_aliases_and_package_bindings() -> None:
    shared = Path("shared.py")
    untouched = Path("untouched.py")
    topology = {"first": shared, "alias": shared, "other": untouched}
    writes = (
        PythonNamespaceWrite("first", "z", "attribute", 1),
        PythonNamespaceWrite("alias", "a", "setattr", 2),
        PythonNamespaceWrite(None, "shared_name", "namespace", 3),
    )
    for order in permutations(writes):
        graph = graph_python_namespace_writes(order, topology.get)
        assert graph.premise(shared, frozenset({"child"})) == PythonNamespacePremise(
            ("a", "child", "shared_name", "z"), 0, 0, ()
        )
        assert graph.premise(untouched, frozenset()) == PythonNamespacePremise(
            ("shared_name",), 0, 0, ()
        )
        assert graph.by_source == {shared: frozenset({"a", "z"})}


@pytest.mark.parametrize("computed_target", [False, True])
def test_computed_name_widens_its_target_without_losing_later_writes(
    computed_target: bool,
) -> None:
    first, second = Path("first.py"), Path("second.py")
    writes = (
        PythonNamespaceWrite(
            None if computed_target else "first", None, "namespace", 1
        ),
        PythonNamespaceWrite("first", "later", "attribute", 2),
        PythonNamespaceWrite("second", "other", "attribute", 3),
    )
    graph = graph_python_namespace_writes(
        writes, {"first": first, "second": second}.get
    )
    members = ALL_INVALID_MEMBERS if computed_target else 0
    # An unknown namespace write may rebind ``sys.modules`` itself.
    noncanonical = ALL_CANONICAL if computed_target else ()
    assert graph.premise(first, frozenset({"child"})) == PythonNamespacePremise(
        None, members, members, noncanonical
    )
    assert graph.premise(second, frozenset()) == PythonNamespacePremise(
        None if computed_target else ("other",), members, members, noncanonical
    )


def test_non_source_canonical_writes_still_invalidate_members() -> None:
    graph = graph_python_namespace_writes(
        (
            PythonNamespaceWrite("typing", "TYPE_CHECKING", "attribute", 1),
            PythonNamespaceWrite("sys", "meta_path", "import_hooks", 2),
            PythonNamespaceWrite("unrelated.object", "value", "attribute", 3),
        ),
        lambda _name: None,
    )
    assert not graph.by_source
    assert graph.premise(Path("entry.py"), frozenset()) == PythonNamespacePremise(
        (),
        int(PythonMember.TYPING_TYPE_CHECKING | PythonMember.IMPORT_HOOKS),
        int(PythonMember.TYPING_TYPE_CHECKING | PythonMember.IMPORT_HOOKS),
        ALL_CANONICAL,
    )


def test_aggregation_and_empty_premise_are_immutable() -> None:
    source = Path("entry.py")
    assert NO_GRAPH_NAMESPACE_WRITES.premise(
        source, frozenset({"child"})
    ) == PythonNamespacePremise(("child",), 0, 0, ())
    graph = graph_python_namespace_writes(
        (PythonNamespaceWrite("entry", "flag", "attribute", 1),),
        {"entry": source}.get,
    )
    with pytest.raises(TypeError):
        graph.by_source[source] = frozenset()  # ty: ignore[invalid-assignment]
    with pytest.raises(FrozenInstanceError):
        graph.premise(source, frozenset()).foreign_writes = ()  # ty: ignore[invalid-assignment]


def test_function_exposure_and_foreign_globals_are_independent() -> None:
    import ast

    from molt.compiler_analysis.python_binding_flow import analyze_python_bindings
    from molt.compiler_analysis.python_identity_catalog_generated import PythonIdentity
    from molt.compiler_analysis.python_source_keys import (
        python_ast_digest,
        python_node_source_key,
    )

    from tests.namespace_summary_test_support import rust_own_namespace_writes

    text = (
        "from _intrinsics import require_intrinsic as require\n"
        "read = require('molt_namespace_entry_get')\n"
        "def reader(owner):\n"
        "    return read(owner, 'member', None)\n"
    )
    source = ast.parse(text)
    function = source.body[-1]
    assert isinstance(function, ast.FunctionDef)
    returned = function.body[0]
    assert isinstance(returned, ast.Return) and isinstance(returned.value, ast.Call)
    exposed = (python_node_source_key(function),)
    for rebinding in [False, True]:
        premise = PythonNamespacePremise(
            (), 0, 0, (), opaque_activation_sources=exposed, code_rebinding=rebinding
        )
        policy = python_namespace_binding_policy(
            PythonBindingPolicy(own_namespace_writes=rust_own_namespace_writes(text)),
            premise.scan_view(),
        )
        assert policy.opaque_activation_sources == exposed
        index = analyze_python_bindings(
            source, source_digest=python_ast_digest(source), policy=policy
        )
        fact = index.call_fact(returned.value)
        assert fact is not None
        assert (
            fact.callee_is(PythonIdentity.INTRINSIC_NAMESPACE_ENTRY_GET)
            is not rebinding
        )


@pytest.mark.parametrize(
    ("source", "rows"),
    [
        # Uses that may write through the proxy, or hand it to code that may.
        ("import sys\ndef f():\n    sys._getframe(1).f_locals['x'] = 1\n", 1),
        ("def f(frame, key):\n    getattr(frame, key)['x'] = 1\n", 1),
        (
            "import builtins\ndef f(frame, key):\n    builtins.getattr(frame, key)['x'] = 1\n",
            1,
        ),
        (
            "from builtins import getattr as read\ndef f(frame, key):\n    read(frame, key)['x'] = 1\n",
            1,
        ),
        ("def f(obj, key):\n    return getattr(obj, key)\n", 0),
        ("def f(obj, key):\n    getattr(obj, f'other_{key}')['x'] = 1\n", 0),
        ("def f(obj, key):\n    proxy = getattr(obj, key)\n    proxy['x'] = 1\n", 1),
        ("def f(obj, key):\n    getattr(obj, key).update(x=1)\n", 1),
        ("def f(g):\n    return g.gi_frame\n", 0),
        ("def f(g):\n    send(g.gi_frame)\n", 1),
        ("def f(g):\n    return g.gi_frame.f_locals\n", 1),
        (
            "import sys\ndef f():\n    read = sys._getframe\n    frame = read(1)\n    return frame.f_code\n",
            0,
        ),
        (
            "import sys\ndef f():\n    get = sys._getframe\n    caller = get(1)\n    return send(caller)\n",
            1,
        ),
        (
            "import sys\ndef f():\n    caller = sys._getframe(1)\n    return lambda: caller\n",
            1,
        ),
        (
            "import sys\ndef f():\n    frame = getattr(sys, '_getframe', None)\n    if frame is None: return\n    caller = frame(2)\n    while caller is not None:\n        caller = getattr(caller, 'f_back', None)\n    return getattr(caller, 'f_lineno', 0)\n",
            0,
        ),
        ("import sys\ndef f(attr):\n    return sink(getattr(sys, attr)(1))\n", 1),
        (
            "import sys\ndef f():\n    provider = sys\n    return sink(provider._getframe(1))\n",
            1,
        ),
        ("import sys\ndef f():\n    return sys._getframe(1).f_globals\n", 0),
        ("import sys\ndef f():\n    return read(sys._getframe(1), key)\n", 1),
        ("from inspect import currentframe as here\nsink(here())\n", 1),
        ("def f(tb):\n    sink(tb.tb_frame)\n", 1),
        ("def f(provider, callback):\n    provider.settrace(callback)\n", 1),
        ("import sys\ndef f(callback):\n    sys.settrace(callback)\n", 1),
        ("read = getattr\n", 1),
        ("def f(frame, key):\n    return getattr(frame, key)['x']\n", 0),
        ("def f(frame):\n    return getattr(frame, 'f_locals')\n", 1),
        (
            "import operator\nread = operator.attrgetter('f_locals')\n",
            1,
        ),
        ("def f(frame):\n    return frame.f_locals\n", 1),
        ("def f(frame):\n    del frame.f_locals['x']\n", 1),
        ("def f(frame):\n    frame.f_locals.update(x=1)\n", 1),
        ("def f(frame, sink):\n    sink(frame.f_locals)\n", 1),
        ("def f(frame):\n    proxy = frame.f_locals\n    proxy['x'] = 1\n", 1),
        # Reads: no local can change through them.
        ("import sys\ndef f():\n    return sys._getframe(1).f_locals.get('x')\n", 0),
        ("def f(frame):\n    return frame.f_locals['x']\n", 0),
        ("def f(frame):\n    return 'x' in frame.f_locals\n", 0),
        ("def f(frame):\n    return dict(frame.f_locals)\n", 0),
        ("def f(frame):\n    return sorted(frame.f_locals.items())\n", 0),
        ("def f(frame):\n    for name in frame.f_locals:\n        print(name)\n", 0),
        ("def f(frame):\n    return getattr(frame, 'f_locals').copy()\n", 0),
        ("def f(frame):\n    names = frame.f_locals\n    return names.get('x')\n", 0),
        ("def f(frame):\n    return frame.f_globals, frame.f_code.co_name\n", 0),
        ("def f():\n    return locals()\n", 0),
    ],
)
def test_frame_locals_writes_are_namespace_rows(source: str, rows: int) -> None:
    from tests.namespace_summary_test_support import rust_namespace_summary

    summary = rust_namespace_summary(source, target_python=(3, 15))
    found = [
        write for write in summary.foreign_writes if write.construct == "frame_locals"
    ]
    assert len(found) == rows
    assert all(write.module is None and write.name is None for write in found)


@pytest.mark.parametrize(
    ("source", "rows"),
    [
        # The class of a code object is all that a one-argument type call reads.
        ("def f(): pass\nCodeType = type(f.__code__)\n", 0),
        ("def f(g):\n    return type(getattr(g, '__code__'))\n", 0),
        # Another callee may keep the code object or run it.
        ("def f(g, type):\n    return type(g.__code__)\n", 1),
        ("type = sink\ndef f(g):\n    return type(g.__code__)\n", 1),
        ("def f(g):\n    return type(g.__code__, (), {})\n", 1),
        # A store rebinds the code, whatever the assigned value is.
        ("def f(g, code):\n    g.__code__ = code\n", 1),
        ("def f(g, code):\n    setattr(g, '__code__', code)\n", 1),
    ],
)
def test_reading_the_class_of_a_code_object_rebinds_no_code(
    source: str, rows: int
) -> None:
    from tests.namespace_summary_test_support import rust_namespace_summary

    summary = rust_namespace_summary(source, target_python=(3, 15))
    assert [write.construct for write in summary.foreign_writes].count("code") == rows


def test_name_universe_keeps_module_scope_names_only() -> None:
    from molt.cli.syntax_facts import default_syntax_facts_table

    table = default_syntax_facts_table()
    universe = table.universe(
        "from __future__ import annotations\n"
        "import os.path\n"
        "KEYS = ('\\x41BC',)\n"
        "def f(x: Foo, y: 'Str[int]') -> Bar:\n"
        "    local = obj.attribute + f'{inner}'\n"
        "    return local\n",
        _DEFAULT_TARGET_PYTHON_VERSION,
    )
    assert universe is not None
    # Module bindings, global reads from nested scopes, PEP 563 annotation
    # names and decoded string identifiers stay.
    assert {"os", "KEYS", "f", "Foo", "Str", "Bar", "obj", "inner", "ABC"} <= universe
    # The binding analysis also reads loader metadata and builtins unspelled.
    assert {"__name__", "__spec__", "__builtins__", "__all__"} <= universe
    # Locals, parameters and attribute names never resolve in the namespace.
    assert not {"x", "y", "local", "attribute", "path"} & universe
    assert table.universe("def broken(:\n", _DEFAULT_TARGET_PYTHON_VERSION) is None
    assert table.universe(None, _DEFAULT_TARGET_PYTHON_VERSION) is None


_SCAN_VIEW_MODULES = (
    ("asyncio", "asyncio/__init__.py"),
    ("asyncio.events", "asyncio/events.py"),
    ("asyncio.tasks", "asyncio/tasks.py"),
    ("collections", "collections/__init__.py"),
    ("logging", "logging/__init__.py"),
    ("typing", "typing.py"),
    ("os", "os.py"),
    ("enum", "enum.py"),
    ("dataclasses", "dataclasses.py"),
)


def test_opaque_activation_cutoff_survives_binding_cache_eviction(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import ast
    from molt.compiler_analysis import python_binding_flow as binding
    from molt.compiler_analysis.python_imports import _ImportDiscoveryProjection
    from molt.compiler_analysis.python_import_scan import (
        _collect_imports_for_graph,
        collect_scan_premise_reads,
    )
    from molt.compiler_analysis.python_source_keys import python_node_source_key

    source = (
        "from builtins import __import__ as load_module\n"
        "__all__ = ('selected',)\n"
        "def selected():\n    return load_module('fixture')\n"
        "def sibling():\n    return None\n"
    )
    tree = ast.parse(source)
    selected, sibling = map(python_node_source_key, tree.body[-2:])
    admission = seeded_admission(source, tree, module_name="example")
    base = PythonNamespacePremise(
        (),
        NO_INVALID_MEMBERS,
        NO_INVALID_MEMBERS,
        (),
        opaque_activation_sources=(),
        code_rebinding=True,
    )

    def scan(premise: PythonNamespacePremise) -> _ImportDiscoveryProjection:
        return _collect_imports_for_graph(
            tree,
            "example",
            import_scan_mode="module_init",
            source_owner=selected,
            namespace_premise=premise,
            ast_digest_admission=admission,
        )

    with collect_scan_premise_reads(base) as freeze:
        original = scan(base)
    reads = freeze()
    assert original.imports == ("fixture",)
    monkeypatch.setattr(binding, "_CORE_CACHE", binding._BindingCache(max_entries=1))

    # The read set answers by lookups, never by recomputing an analysis.
    unrelated = replace(base, opaque_activation_sources=(sibling,))
    assert reads.holds_under(unrelated)
    affected = replace(base, opaque_activation_sources=(selected,))
    assert not reads.holds_under(affected)
    assert binding._CORE_CACHE.computation_count() == 0
    assert scan(unrelated) == original


@pytest.mark.parametrize(
    ("module", "relative"),
    (
        ("collections", "collections/__init__.py"),
        ("enum", "enum.py"),
        ("dataclasses", "dataclasses.py"),
    ),
)
def test_premise_read_log_cuts_off_only_unchanged_scans(
    module: str, relative: str
) -> None:
    """HF-926 early-cutoff oracle: scan real stdlib module code and function
    bodies under one premise with the read log on, then scan each again,
    in full, under premises that write one module name, activate one
    function from unknown code, or write every name. Wherever the log says
    its answers hold, the full scan must equal the logged one; the cases must
    include a premise whose scan really changes, so the check is not vacuous."""
    import ast
    import sys

    from molt.cli.module_graph import _upstream_lib
    from molt.compiler_analysis.python_import_scan import (
        ScanPremiseReads,
        _collect_imports_for_graph,
        collect_scan_premise_reads,
    )
    from molt.compiler_analysis.python_source_keys import python_node_source_key

    from molt.target_python import resolve_target_python_for_oracle

    # The scanner consumes a real host AST. Use its grammar for the pinned
    # Lib source, the namespace summary and every rescan.
    target = resolve_target_python_for_oracle(sys.version_info[:2])
    path = _upstream_lib(target).lib / relative
    text = path.read_text(encoding="utf-8")
    tree = ast.parse(text, filename=str(path))
    functions = [node for node in tree.body if isinstance(node, ast.FunctionDef)][:3]
    names = sorted(
        {
            target.id
            for node in tree.body
            if isinstance(node, ast.Assign)
            for target in node.targets
            if isinstance(target, ast.Name)
        }
        | {
            node.name
            for node in tree.body
            if isinstance(node, (ast.FunctionDef, ast.ClassDef))
        }
    )[:10]
    base = PythonNamespacePremise(
        (), NO_INVALID_MEMBERS, NO_INVALID_MEMBERS, (), opaque_activation_sources=()
    )
    alternatives = (
        [replace(base, foreign_writes=(name,)) for name in names]
        + [
            replace(base, opaque_activation_sources=(python_node_source_key(node),))
            for node in functions
        ]
        + [replace(base, foreign_writes=None)]
    )

    def scan(premise: PythonNamespacePremise, owner: PythonSourceKey | None) -> object:
        tree = ast.parse(text, filename=str(path))
        is_package = relative.endswith("__init__.py")
        return _collect_imports_for_graph(
            tree,
            module,
            is_package,
            import_scan_mode="module_init",
            target_python=target,
            source_owner=owner,
            namespace_premise=premise,
            ast_digest_admission=seeded_admission(
                text,
                tree,
                module_name=module,
                is_package=is_package,
                target_python=target,
            ),
        )

    kept = changed = 0
    for owner in [None, *(python_node_source_key(node) for node in functions)]:
        with collect_scan_premise_reads(base) as freeze:
            logged = scan(base, owner)
        log: ScanPremiseReads = freeze()
        for premise in alternatives:
            full = scan(premise, owner)
            if log.holds_under(premise):
                assert full == logged, (owner, premise)
                kept += 1
            else:
                changed += full != logged
    assert kept and changed


def test_unread_slots_keep_scans_with_an_explicit_global_writer() -> None:
    import ast

    from molt.compiler_analysis.python_import_scan import (
        _collect_imports_for_graph,
        collect_scan_premise_reads,
    )
    from molt.compiler_analysis.python_source_keys import python_node_source_key

    source = (
        "def selected(): pass\n"
        "def local_only(): pass\n"
        "def subject():\n"
        "    global exported\n"
        "    exported = selected\n"
        "    local = local_only\n"
    )
    tree = ast.parse(source)
    selected, _, subject = map(python_node_source_key, tree.body)
    base = PythonNamespacePremise(
        (),
        NO_INVALID_MEMBERS,
        NO_INVALID_MEMBERS,
        (),
        opaque_activation_sources=(),
        foreign_universe=frozenset(
            {"independent", "exported", "selected", "local_only"}
        ),
    )
    revised = replace(base, foreign_writes=("independent",))
    with collect_scan_premise_reads(base) as freeze:
        logged = _collect_imports_for_graph(
            tree,
            "provider",
            False,
            import_scan_mode="module_init",
            source_owner=subject,
            namespace_premise=base,
            ast_digest_admission=seeded_admission(source, tree, module_name="provider"),
        )
    log = freeze()
    fresh = ast.parse(source)
    actual = _collect_imports_for_graph(
        fresh,
        "provider",
        False,
        import_scan_mode="module_init",
        source_owner=subject,
        namespace_premise=revised,
        ast_digest_admission=seeded_admission(source, fresh, module_name="provider"),
    )
    assert {
        demand.source for demand in logged.source_demands if demand.phase == "expose"
    } == {selected}
    assert actual == logged
    assert log.holds_under(revised)


_ESCAPED_MODULE = "import sys\nkeep(sys.modules[__name__])\n"
_DEFINITION_STORES = (
    "def deco(f):\n"
    "    def wrapper():\n"
    "        return f()\n"
    "    wrapper.__doc__ = f.__doc__\n"
    "    setattr(wrapper, '__annotate__', None)\n"
    "    return wrapper\n"
)
