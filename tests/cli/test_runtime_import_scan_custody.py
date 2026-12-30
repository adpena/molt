from __future__ import annotations


import ast
from pathlib import Path

import pytest

from tests.namespace_summary_test_support import seeded_admission

from molt.cli.module_graph import _upstream_lib
from molt.compiler_analysis.python_import_scan import (
    SourceImportPurpose,
    _DynamicRelativeImportDiscovery,
    _collect_import_scan_requests,
    _collect_imports,
    _collect_imports_for_graph,
    _sealed_import_modules,
)
from molt.target_python import _DEFAULT_TARGET_PYTHON_VERSION
from molt.compiler_analysis.python_source_keys import (
    _PythonAstDigestAdmission,
)

# Runtime import custody compares a module's canonical digest (HF-888).
from molt.compiler_analysis.python_imports import (
    ImportScanMode,
    ModuleImportContext,
    ModuleImportState,
    StaticImportRequest,
    StaticMetadataValue,
    UnresolvedStaticImportError,
    UNKNOWN_VALUE,
    _ImportScanRequests,
)

from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from tests.namespace_summary_test_support import analyze_source_bindings

# The scanned module is the whole closed program, so no code holds a PEP 667
# frame-locals writer (HF-901) and callbacks leave its locals in SSA.
WHOLE_PROGRAM = PythonNamespacePremise((), 0, 0, ())


pytestmark = pytest.mark.usefixtures("isolated_molt_cache", "host_syntax_facts")


def _assert_not_admitted(
    requests: _ImportScanRequests,
    tree: ast.AST,
    module_name: str,
    *,
    error: str = "runtime import custody",
    catalog_only: str = "admitted.target",
    namespace_premise: PythonNamespacePremise | None = None,
    ast_digest_admission: _PythonAstDigestAdmission | None = None,
) -> None:
    """Custody that does not own this exact source grants nothing: the scan
    stays strict, with no catalog deferral or catalog-only row, and strict
    acceptance still rejects the runtime-dependent import. A closed premise
    needs the admission seeded with the module's own writes, as a build's
    scan seeds it."""
    assert requests.runtime_catalog is None
    assert catalog_only not in requests.imports
    with pytest.raises(UnresolvedStaticImportError, match=error):
        _collect_imports(
            tree,
            module_name,
            namespace_premise=namespace_premise,
            ast_digest_admission=ast_digest_admission,
        )


@pytest.mark.parametrize(
    "namespace_expression",
    [
        "{'__package__': __package__, '__name__': 'wrong.mod'}",
        "{**{'__package__': __package__}, '__name__': 'wrong.mod'}",
        "{'__package__': __package__, '__name__': (__package__ := 'inside')}",
    ],
)
@pytest.mark.parametrize(
    "later_effect",
    [
        "globals().__delitem__('__package__')",
        "globals().__setitem__('__package__', 'later')",
    ],
)
def test_captured_dictionary_metadata_precedes_later_argument_effects(
    namespace_expression, later_effect
) -> None:
    source = f"__import__('child', {namespace_expression}, {later_effect}, [], 1)\n"
    captured = []

    def importing(name, globals, locals, fromlist, level):
        captured.append((name, dict(globals), fromlist, level))

    namespace = {
        "__package__": "pkg",
        "__name__": "pkg.entry",
        "__import__": importing,
    }
    exec(compile(source, "<captured-import-metadata>", "exec"), namespace)
    assert captured[0][1]["__package__"] == "pkg"
    assert namespace.get("__package__") != "pkg"

    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="pkg.entry"
    )
    projection = _collect_imports_for_graph(
        parsed_admission.tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=parsed_admission,
    )
    assert "pkg.child" in projection.dynamic_relative_import_candidates
    assert not {"wrong.child", "later.child", "inside.child"} & set(
        projection.dynamic_relative_import_candidates
    )
    assert "pkg.child" not in projection.imports
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _collect_imports(ast.parse(source), "pkg.entry")


def test_captured_name_fallback_uses_its_read_point() -> None:
    source = (
        "__import__('child', {'__package__': None, '__spec__': None, "
        "'__name__': __name__}, "
        "globals().__setitem__('__name__', 'wrong.mod'), [], 1)\n"
    )
    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="pkg.entry"
    )
    projection = _collect_imports_for_graph(
        parsed_admission.tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=parsed_admission,
    )
    assert "pkg.child" in projection.dynamic_relative_import_candidates
    assert "wrong.child" not in projection.dynamic_relative_import_candidates
    assert "wrong.child" not in projection.imports


def test_current_globals_mapping_retains_invocation_time_contents() -> None:
    source = (
        "__import__('child', globals(), "
        "globals().__setitem__('__package__', 'later'), [], 1)\n"
    )
    captured = []

    def importing(name, globals, locals, fromlist, level):
        captured.append(globals["__package__"])

    namespace = {"__package__": "pkg", "__import__": importing}
    exec(compile(source, "<live-import-metadata>", "exec"), namespace)
    assert captured == ["later"]
    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="pkg.entry"
    )
    projection = _collect_imports_for_graph(
        parsed_admission.tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=parsed_admission,
    )
    assert "later.child" in (
        *projection.imports,
        *projection.dynamic_relative_import_candidates,
    )


@pytest.mark.parametrize(
    ("body", "expected_candidate"),
    [
        ("from . import child\n", "pkg.child"),
        (
            "__import__('child', globals(), locals(), (), 1)\n",
            "pkg.child",
        ),
        (
            "import importlib\nimportlib.import_module('.child', __package__)\n",
            "pkg.child",
        ),
    ],
)
def test_graph_projection_keeps_dynamic_relative_candidates_out_of_semantics(
    body: str,
    expected_candidate: str,
) -> None:
    tree_source = "__package__ = choose_package()\n" + body
    tree = ast.parse(tree_source)
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _collect_imports(tree, "pkg.entry")

    projection = _collect_imports_for_graph(
        tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="pkg.entry"
        ),
    )

    assert projection.requires_runtime_package_anchor
    assert expected_candidate in projection.dynamic_relative_import_candidates
    assert expected_candidate not in projection.imports


@pytest.mark.parametrize(
    "body",
    [
        "__import__('child', foreign_globals, None, (), 1)\n",
        "import importlib\nimportlib.import_module('.child', foreign_package)\n",
    ],
)
def test_graph_projection_never_uses_lexical_package_for_foreign_metadata(
    body: str,
) -> None:
    tree_source = "__package__ = choose_package()\n" + body
    tree = ast.parse(tree_source)

    projection = _collect_imports_for_graph(
        tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="pkg.entry"
        ),
    )

    assert projection.requires_runtime_package_anchor
    assert projection.dynamic_relative_import_candidates == ()
    assert "pkg.child" not in projection.imports


@pytest.mark.parametrize(
    "body",
    [
        "__import__('child', {'__package__': 'foreign'}, None, (), 1)\n",
        "import importlib\nimportlib.import_module('.child', 'foreign')\n",
    ],
)
def test_foreign_relative_metadata_remains_semantic_not_lexical(body: str) -> None:
    parsed_admission = seeded_admission(body, ast.parse(body), module_name="pkg.entry")
    projection = _collect_imports_for_graph(
        parsed_admission.tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=parsed_admission,
    )

    assert not projection.requires_runtime_package_anchor
    assert projection.dynamic_relative_import_candidates == ()
    assert "foreign.child" in projection.imports


def test_graph_projection_does_not_hide_nondeferrable_statement_errors() -> None:
    top = StaticMetadataValue("invalid")
    module_name = StaticMetadataValue.known("pkg.entry")
    contexts = (
        ModuleImportContext(
            "pkg.entry",
            False,
            ModuleImportState(UNKNOWN_VALUE, UNKNOWN_VALUE, module_name, False),
        ),
        ModuleImportContext(
            "pkg.entry",
            False,
            ModuleImportState(top, top, module_name, False),
        ),
    )

    with pytest.raises(UnresolvedStaticImportError, match="invalid_package"):
        _sealed_import_modules(
            StaticImportRequest.statement("", level=2, fromlist=("child",)),
            contexts,
            dynamic_relative_import_discovery=_DynamicRelativeImportDiscovery(),
        )


def test_file_loader_defers_its_resource_reader_dependency() -> None:
    stdlib = _upstream_lib(_DEFAULT_TARGET_PYTHON_VERSION).lib
    owner = stdlib / "importlib" / "_bootstrap_external.py"
    tree_source = owner.read_text(encoding="utf-8")
    tree = ast.parse(tree_source)

    available = _collect_imports_for_graph(
        tree,
        "importlib._bootstrap_external",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="importlib._bootstrap_external"
        ),
    )
    initialization = _collect_imports_for_graph(
        tree,
        "importlib._bootstrap_external",
        import_scan_mode="module_init",
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="importlib._bootstrap_external"
        ),
    )
    assert "importlib.readers" in available.imports
    assert "importlib.readers" not in initialization.imports
    assert not available.requires_runtime_package_anchor


def test_real_asyncio_graph_projection_retains_static_and_relative_discovery() -> None:
    stdlib = _upstream_lib(_DEFAULT_TARGET_PYTHON_VERSION).lib
    owner = stdlib / "asyncio" / "__init__.py"
    tree_source = owner.read_text(encoding="utf-8")
    tree = ast.parse(tree_source)

    projection = _collect_imports_for_graph(
        tree,
        "asyncio",
        purpose=SourceImportPurpose.INVENTORY,
        is_package=True,
        import_scan_mode="module_init",
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="asyncio", is_package=True
        ),
    )

    assert projection.requires_runtime_package_anchor
    assert "ssl" not in projection.imports
    assert "asyncio.exceptions" in projection.dynamic_relative_import_candidates
    assert "asyncio.base_events" in projection.imports
    assert "asyncio.coroutines" in projection.dynamic_relative_import_candidates
    assert "asyncio.exceptions" not in projection.imports

    # The pinned initializer uses star imports. After the first star, an
    # export can change __package__ even without a foreign namespace writer.
    # Compare the same edges under explicit bindings and a sealed namespace.
    tree_source = (
        "import sys\n"
        "from . import base_events, exceptions, sslproto\n"
        "if sys.platform == 'win32':\n"
        "    from . import windows_events\n"
        "else:\n"
        "    from . import unix_events\n"
    )
    tree = ast.parse(tree_source)
    sealed = _collect_imports_for_graph(
        tree,
        "asyncio",
        purpose=SourceImportPurpose.INVENTORY,
        is_package=True,
        import_scan_mode="module_init",
        namespace_premise=WHOLE_PROGRAM,
        target_sys_platform="wasi",
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="asyncio", is_package=True
        ),
    )
    assert not sealed.requires_runtime_package_anchor
    assert not sealed.dynamic_relative_import_candidates
    assert {
        "asyncio.exceptions",
        "asyncio.base_events",
        "asyncio.sslproto",
        "asyncio.unix_events",
    } <= set(sealed.imports)
    assert "asyncio.windows_events" not in sealed.imports

    provider = owner.with_name("sslproto.py")
    provider_source = provider.read_text(encoding="utf-8")
    provider_tree = ast.parse(provider_source)
    tls = _collect_imports_for_graph(
        provider_tree,
        "asyncio.sslproto",
        purpose=SourceImportPurpose.INVENTORY,
        import_scan_mode="module_init",
        ast_digest_admission=seeded_admission(
            provider_source, provider_tree, module_name="asyncio.sslproto"
        ),
    )
    assert "ssl" in tls.imports


@pytest.mark.parametrize(
    "globals_expr,candidates",
    [
        ("{'__package__': 'foreign'}", ("foreign.child",)),
        ("foreign_globals", ()),
    ],
)
def test_dynamic_fromlist_preserves_explicit_globals_authority(
    globals_expr: str, candidates: tuple[str, ...]
) -> None:
    tree_source = (
        "def load(names):\n"
        f"    return __import__('child', {globals_expr}, None, names, 1)\n"
    )
    tree = ast.parse(tree_source)
    projection = _collect_imports_for_graph(
        tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="pkg.entry"
        ),
    )
    assert projection.requires_runtime_package_anchor
    assert projection.dynamic_relative_import_candidates == candidates
    assert "pkg.child" not in projection.imports
    assert "foreign.child" not in projection.imports


@pytest.mark.parametrize(
    "source,mode,expected_base,expected_children,expected_unresolved",
    [
        (
            "__import__('bundle', fromlist=('*',))\n",
            "full",
            "bundle",
            ("bundle.child",),
            False,
        ),
        (
            "import bundle\n__import__('bundle', fromlist=('*',))\n",
            "full",
            "bundle",
            ("bundle.child",),
            False,
        ),
        (
            "from builtins import __import__ as load\n"
            "load('bundle', fromlist=('*',))\n",
            "full",
            "bundle",
            ("bundle.child",),
            False,
        ),
        (
            "from builtins import __import__ as load\n"
            "def helper(name):\n    return load(name, fromlist=('*',))\n"
            "helper('bundle')\n",
            "module_init",
            "bundle",
            ("bundle.child",),
            True,
        ),
        (
            "__package__ = choose_package()\n"
            "__import__('bundle', globals(), None, ('*',), 1)\n",
            "full",
            "pkg.bundle",
            ("pkg.bundle.child",),
            True,
        ),
        (
            "__import__('bundle', fromlist=('named', '*'))\n",
            "full",
            "bundle",
            ("bundle.named", "bundle.child"),
            False,
        ),
    ],
)
def test_call_star_uses_live_all_expansion_without_promoting_discovery(
    tmp_path: Path,
    source: str,
    mode: ImportScanMode,
    expected_base: str,
    expected_children: tuple[str, ...],
    expected_unresolved: bool,
) -> None:
    package = tmp_path.joinpath(*expected_base.split("."))
    package.mkdir(parents=True)
    if expected_base.startswith("pkg."):
        (tmp_path / "pkg" / "__init__.py").write_text("", encoding="utf-8")
    init = package / "__init__.py"
    init.write_text("__all__ = ['child']\n", encoding="utf-8")
    for child in ("child", "named", "later"):
        (package / f"{child}.py").write_text("VALUE = 1\n", encoding="utf-8")
    owner = tmp_path / "entry.py"
    owner.write_text(source, encoding="utf-8")
    tree = ast.parse(source)
    target = _DEFAULT_TARGET_PYTHON_VERSION
    projection = _collect_imports_for_graph(
        tree,
        "pkg.entry",
        import_scan_mode=mode,
        purpose=SourceImportPurpose.INVENTORY,
        namespace_premise=WHOLE_PROGRAM,
        ast_digest_admission=seeded_admission(source, tree, module_name="pkg.entry"),
    )
    requests = _collect_import_scan_requests(
        projection,
        tree,
        is_package=owner.name == "__init__.py",
        module_name="pkg.entry",
        import_scan_mode=mode,
        target_python=target,
        ast_digest_admission=_PythonAstDigestAdmission(tree),
        namespace_premise=WHOLE_PROGRAM,
    )
    assert requests.star_modules == ()
    assert requests.dynamic_star_modules == (expected_base,)
    from molt.stdlib_intrinsic_policy import (
        classify_stdlib_module_statuses,
        import_site_unresolved,
    )

    def complete():
        return classify_stdlib_module_statuses(
            {
                "pkg.entry": owner,
                expected_base: init,
                **{
                    f"{expected_base}.{child}": package / f"{child}.py"
                    for child in ("child", "named", "later")
                },
            },
            target_python=target,
        ).import_evidence["pkg.entry"]

    completed = complete()
    # An unknown package or dynamic argument cannot promote a lexical
    # guess. When the call is known, the current package supplies __all__.
    site = completed.sites[-1]
    init.write_text("__all__ = ['later']\n", encoding="utf-8")
    changed = complete()
    assert import_site_unresolved(site) is expected_unresolved
    if expected_unresolved:
        assert import_site_unresolved(changed.sites[-1])
        assert expected_base + ".child" not in completed.proven_modules
        assert expected_base + ".later" not in changed.proven_modules
    else:
        assert expected_base in site.owner_plan.modules
        assert set(expected_children) <= set(site.plan.modules)
        assert expected_base + ".later" in changed.proven_modules
        assert expected_base + ".child" not in changed.proven_modules


@pytest.mark.parametrize("level", ["+1", "-(-1)", "~~1", "True", "+True"])
def test_numeric_unary_and_bool_import_levels_preserve_foreign_package(
    level: str,
) -> None:
    tree_source = f"__import__('child', {{'__package__': 'foreign'}}, level={level})\n"
    tree = ast.parse(tree_source)
    projection = _collect_imports_for_graph(
        tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="pkg.entry"
        ),
    )
    assert "foreign.child" in projection.imports
    assert "pkg.child" not in projection.imports
    assert projection.dynamic_relative_import_candidates == ()
    assert not projection.requires_runtime_package_anchor


@pytest.mark.parametrize("expression", ["None", "False", "0", "''", "()", "[]"])
def test_proven_falsy_fromlist_is_not_an_unknown_import_operand(
    expression: str,
) -> None:
    tree_source = f"__import__('pkg.child', fromlist={expression})\n"
    tree = ast.parse(tree_source)
    projection = _collect_imports_for_graph(
        tree,
        "entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(tree_source, tree, module_name="entry"),
    )
    assert "pkg.child" in projection.imports
    assert not projection.requires_runtime_package_anchor
    assert projection.dynamic_relative_import_candidates == ()
    assert "pkg.child" in _collect_imports(tree, "entry")


def test_bound_none_fromlist_retains_the_null_fact() -> None:
    tree_source = "children = None\n__import__('pkg.child', fromlist=children)\n"
    tree = ast.parse(tree_source)
    projection = _collect_imports_for_graph(
        tree,
        "entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(tree_source, tree, module_name="entry"),
    )
    assert "pkg.child" in projection.imports
    assert not projection.requires_runtime_package_anchor


def test_local_package_parameter_never_borrows_module_metadata() -> None:
    tree_source = (
        "import importlib\ndef load(__package__):\n"
        "    return importlib.import_module('.child', __package__)\n"
    )
    tree = ast.parse(tree_source)
    projection = _collect_imports_for_graph(
        tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="pkg.entry"
        ),
    )
    assert projection.requires_runtime_package_anchor
    assert projection.dynamic_relative_import_candidates == ()
    assert "pkg.child" not in projection.imports


@pytest.mark.parametrize("operator", ["+", "-", "~"])
def test_unary_index_callbacks_keep_dynamic_level_custody(operator: str) -> None:
    source = "level = unknown\n__import__('child', level=" + operator + "level)\n"
    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="pkg.entry"
    )
    projection = _collect_imports_for_graph(
        parsed_admission.tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=parsed_admission,
    )
    assert projection.requires_runtime_package_anchor
    assert projection.dynamic_relative_import_candidates == ("child",)
    assert "child" not in projection.imports


def test_shadowed_globals_call_never_acquires_current_package_authority() -> None:
    source = "def globals():\n    return foreign_mapping\n__import__('child', globals(), level=1)\n"
    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="pkg.entry"
    )
    projection = _collect_imports_for_graph(
        parsed_admission.tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=parsed_admission,
    )
    assert projection.requires_runtime_package_anchor
    assert projection.dynamic_relative_import_candidates == ()
    assert "pkg.child" not in projection.imports


def test_current_globals_alias_preserves_its_canonical_package_identity() -> None:
    source = "namespace = globals\n__import__('child', namespace(), level=1)\n"
    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="pkg.entry"
    )
    projection = _collect_imports_for_graph(
        parsed_admission.tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=parsed_admission,
    )
    assert "pkg.child" in projection.imports
    assert not projection.requires_runtime_package_anchor


@pytest.mark.parametrize(
    "source",
    [
        "def read():\n    return globals()\n",
        "def read():\n    def anchor(): pass\n    return anchor.__globals__\n",
        "def read():\n    import inspect\n    return inspect.currentframe().f_globals\n",
        "def read():\n    from builtins import globals as current_globals\n"
        "    return current_globals()\n",
    ],
)
def test_possible_globals_provenance_is_only_a_discovery_alternative(source) -> None:
    from molt.compiler_analysis.python_imports import (
        dunder_globals_state_from_expression,
    )

    tree = ast.parse(source)
    index = analyze_source_bindings(source)
    expression = tree.body[0].body[-1].value
    context = ModuleImportContext("pkg.entry", False)
    assert (
        dunder_globals_state_from_expression(
            expression, context, expression_fact=index.expression_fact
        )
        is None
    )
    discovery = dunder_globals_state_from_expression(
        expression,
        context,
        expression_fact=index.expression_fact,
        allow_possible_current_globals=True,
    )
    assert discovery is not None
    assert discovery.package == StaticMetadataValue.known("pkg")


@pytest.mark.parametrize(
    "name,expected", [("__package__", "pkg"), ("__name__", "pkg.entry")]
)
def test_explicit_metadata_global_load_requires_stable_activation(
    name, expected
) -> None:
    from molt.compiler_analysis.python_imports import metadata_value_from_expression

    context = ModuleImportContext("pkg.entry", False)
    source = f"def read():\n    return {name}\n"
    tree = ast.parse(source)
    expression = tree.body[0].body[0].value
    index = analyze_source_bindings(source)
    fact = index.expression_fact(expression)
    assert fact is not None and not fact.module_metadata.activation_namespace_stable
    assert (
        metadata_value_from_expression(
            expression, context, expression_fact=index.expression_fact
        )
        == UNKNOWN_VALUE
    )
    assert metadata_value_from_expression(
        expression,
        context,
        expression_fact=index.expression_fact,
        allow_activation_metadata_for_discovery=True,
    ) == StaticMetadataValue.known(expected)


def test_deferred_import_module_package_load_keeps_candidate_without_authority() -> (
    None
):
    source = (
        "import importlib\ndef load():\n"
        "    return importlib.import_module('.child', __package__)\n"
    )
    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="pkg.entry"
    )
    projection = _collect_imports_for_graph(
        parsed_admission.tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=parsed_admission,
    )
    assert projection.requires_runtime_package_anchor
    assert "pkg.child" in projection.dynamic_relative_import_candidates
    assert "pkg.child" not in projection.imports
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _collect_imports(ast.parse(source), module_name="pkg.entry")


def test_proven_local_metadata_remains_authoritative_in_deferred_activation() -> None:
    source = (
        "import importlib\ndef load():\n"
        "    loader = importlib.import_module\n"
        "    __package__ = 'explicit.pkg'\n"
        "    return loader('.child', __package__)\n"
    )
    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="pkg.entry"
    )
    projection = _collect_imports_for_graph(
        parsed_admission.tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        namespace_premise=WHOLE_PROGRAM,
        ast_digest_admission=parsed_admission,
    )
    assert "explicit.pkg.child" in projection.imports
    assert not projection.requires_runtime_package_anchor


def test_definitely_shadowed_globals_never_acquires_discovery_namespace() -> None:
    source = (
        "def load(globals):\n"
        "    return __import__('child', globals(), None, ('*',), 1)\n"
    )
    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="pkg.entry"
    )
    projection = _collect_imports_for_graph(
        parsed_admission.tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=parsed_admission,
    )
    assert projection.requires_runtime_package_anchor
    assert projection.dynamic_relative_import_candidates == ()
    assert "pkg.child" not in projection.imports
