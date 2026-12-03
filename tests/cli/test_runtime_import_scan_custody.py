from __future__ import annotations

from molt.compilation_target import admit_target

from molt.compiler_analysis import python_import_scan as _source_import_scan

import ast
from dataclasses import replace
from pathlib import Path

import pytest

from tests.namespace_summary_test_support import seeded_admission

from molt.cli.cache_fingerprints import _source_tree_fingerprint_transaction
from molt.cli.models import (
    _ModuleGraphScanAuthority,
    _RuntimeImportScanCustody,
)
from molt.cli.module_import_scanner import _complete_import_scan
from molt.compiler_analysis.python_import_scan import (
    SourceImportPurpose,
    collect_scan_premise_reads,
    ScanPremiseReads,
    _DynamicRelativeImportDiscovery,
    _collect_import_scan_requests,
    _collect_import_star_modules,
    _collect_imports,
    _collect_imports_for_graph,
    _sealed_import_modules,
)
from molt.cli.module_resolution import _ModuleResolutionCache
from tests.runtime_import_owner_test_support import scan_as_runtime_owner
from tests.source_record_test_support import replace_source_record, source_records
from molt.target_python import _DEFAULT_TARGET_PYTHON_VERSION
from molt.compiler_analysis.python_source_keys import (
    _PythonAstDigestAdmission,
    python_node_source_key,
)

# Runtime import custody compares a module's canonical digest (HF-888).
from molt.python_canonical_ast import canonical_module_digest
from molt.compiler_analysis.python_imports import (
    ImportScanMode,
    ModuleImportContext,
    ModuleImportState,
    StaticImportRequest,
    StaticMetadataValue,
    UnresolvedStaticImportError,
    UNKNOWN_VALUE,
    _ImportDiscoveryProjection,
    _ImportScanRequests,
)

from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from tests.namespace_summary_test_support import analyze_source_bindings

# The scanned module is the whole closed program, so no code holds a PEP 667
# frame-locals writer (HF-901) and callbacks leave its locals in SSA.
WHOLE_PROGRAM = PythonNamespacePremise((), 0, 0, ())


pytestmark = pytest.mark.usefixtures("isolated_molt_cache")


def _custody(
    tmp_path: Path,
    source: str = "__package__ = choose_package()\nfrom . import child\n",
) -> tuple[Path, _RuntimeImportScanCustody]:
    owner = (tmp_path / "entry.py").resolve()
    target = (tmp_path / "target.py").resolve()
    owner.write_text(source, encoding="utf-8")
    target.write_text("", encoding="utf-8")
    return owner, _RuntimeImportScanCustody(
        owners=(("pkg.entry", owner),),
        catalog=(("pkg.entry", owner), ("admitted.target", target)),
        owner_ast_digests=(("pkg.entry", canonical_module_digest(ast.parse(source))),),
    )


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
    "call,candidate,claim",
    [
        ("__import__('admitted.target', **options)", "admitted.target", "matching"),
        ("load_builtin('admitted.target', **options)", "admitted.target", "matching"),
        (
            "importlib.import_module('admitted.target', **options)",
            "admitted.target",
            "matching",
        ),
        (
            "importlib.util.find_spec('admitted.target', **options)",
            "admitted.target",
            "matching",
        ),
        ("load_builtin(*arguments, **options)", None, "matching"),
        (
            "load_builtin(*arguments, name='admitted.target')",
            "admitted.target",
            "matching",
        ),
        ("importlib.import_module('.target', **options)", None, "matching"),
        ("load_builtin('admitted.target', **options)", "admitted.target", "name"),
        ("load_builtin('admitted.target', **options)", "admitted.target", "path"),
        ("load_builtin('admitted.target', **options)", "admitted.target", "ast"),
        ("load_builtin('admitted.target', **options)", "admitted.target", "missing"),
        (
            "__import__('admitted.target', fromlist=options)",
            "admitted.target",
            "matching",
        ),
        (
            "load_builtin('admitted.target', fromlist=options)",
            "admitted.target",
            "matching",
        ),
        ("__import__('admitted.target', fromlist=[1])", "admitted.target", "matching"),
        (
            "__import__('admitted.target', fromlist=('*',))",
            "admitted.target",
            "matching",
        ),
        ("__import__('admitted.target', level=options)", "admitted.target", "matching"),
        ("__import__('admitted.target', fromlist=options)", "admitted.target", "name"),
        ("__import__('admitted.target', fromlist=options)", "admitted.target", "path"),
        ("__import__('admitted.target', fromlist=options)", "admitted.target", "ast"),
        (
            "__import__('admitted.target', fromlist=options)",
            "admitted.target",
            "missing",
        ),
    ],
)
def test_dynamic_import_operands_require_exact_runtime_source_custody(
    tmp_path: Path, call: str, candidate: str | None, claim: str
) -> None:
    source = (
        "import importlib\nimport importlib.util\n"
        "from builtins import __import__ as load_builtin\n"
        f"def deferred(arguments, options):\n    return {call}\n"
    )
    owner, custody = _custody(tmp_path, source)
    tree = ast.parse(source)
    projection = _collect_imports_for_graph(
        tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(source, tree, module_name="pkg.entry"),
    )
    assert projection.requires_runtime_package_anchor
    assert projection.dynamic_relative_import_candidates == (
        (candidate,) if candidate is not None else ()
    )
    assert "admitted.target" not in projection.imports
    tree_source = source
    if claim == "ast":
        tree_source = source + "changed = True\n"
        tree = ast.parse(tree_source)

    module_name = "other.entry" if claim == "name" else "pkg.entry"

    def collect() -> _ImportScanRequests:
        return scan_as_runtime_owner(
            tree,
            module_name,
            source_path=tmp_path / "other.py" if claim == "path" else owner,
            custody=None if claim == "missing" else custody,
            ast_digest_admission=seeded_admission(
                tree_source, tree, module_name=module_name
            ),
        )

    if claim == "matching":
        assert set(custody.modules) <= set(collect().imports)
    elif claim == "ast":
        with pytest.raises(ValueError, match="source AST changed"):
            collect()
    else:
        _assert_not_admitted(collect(), tree, module_name)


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


@pytest.mark.parametrize("statement", ["from . import child", "from . import *"])
def test_dynamic_package_uses_complete_catalog_not_lexical_package(
    tmp_path: Path, statement: str
) -> None:
    source = f"__package__ = choose_package()\n{statement}\n"
    owner, custody = _custody(tmp_path, source)
    tree = ast.parse(source)
    scan = scan_as_runtime_owner(
        tree,
        "pkg.entry",
        source_path=owner,
        custody=custody,
        ast_digest_admission=seeded_admission(source, tree, module_name="pkg.entry"),
    )
    assert set(scan.imports) == set(custody.modules)
    if statement.endswith("*"):
        assert set(scan.star_modules) == set(custody.modules)


@pytest.mark.parametrize("wrong_owner", ["name", "path", "missing"])
def test_runtime_custody_cannot_escape_source_owner(
    tmp_path: Path, wrong_owner: str
) -> None:
    owner, custody = _custody(tmp_path)
    tree_source = "__package__ = choose_package()\nfrom . import child\n"
    tree = ast.parse(tree_source)
    module_name = "other.entry" if wrong_owner == "name" else "pkg.entry"
    scan = scan_as_runtime_owner(
        tree,
        module_name,
        source_path=(
            tmp_path / "missing.py"
            if wrong_owner == "missing"
            else tmp_path / "other.py"
            if wrong_owner == "path"
            else owner
        ),
        custody=custody,
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name=module_name
        ),
    )
    _assert_not_admitted(scan, tree, module_name)


@pytest.mark.parametrize("claim", ["matching", "name", "path", "ast", "missing"])
def test_intrinsic_globals_escape_requires_exact_runtime_source_custody(
    tmp_path: Path, claim: str
) -> None:
    source = (
        "from _intrinsics import require_intrinsic as require\n"
        "require('molt_demo', globals())\n"
        "from . import child\n"
    )
    owner, custody = _custody(tmp_path, source)
    tree_source = (
        source.replace("molt_demo", "molt_other") if claim == "ast" else source
    )
    tree = ast.parse(tree_source)

    module_name = "other.entry" if claim == "name" else "pkg.entry"

    def collect() -> _ImportScanRequests:
        return scan_as_runtime_owner(
            tree,
            module_name,
            source_path=tmp_path / "other.py" if claim == "path" else owner,
            custody=None if claim == "missing" else custody,
            ast_digest_admission=seeded_admission(
                tree_source, tree, module_name=module_name
            ),
        )

    if claim == "matching":
        # Compiler-owned acquisitions produce no Python module body. Runtime
        # namespace escape still admits exactly the custodied catalog.
        assert set(collect().imports) == set(custody.modules)
    elif claim == "ast":
        with pytest.raises(ValueError, match="source AST changed"):
            collect()
    else:
        _assert_not_admitted(collect(), tree, module_name)


def test_graph_cache_keeps_custody_separate_from_strict_acceptance(
    tmp_path: Path,
) -> None:
    owner, custody = _custody(tmp_path)
    tree_source = "__package__ = choose_package()\nfrom . import child\n"
    tree = ast.parse(tree_source)
    cache = _ModuleResolutionCache()
    custodied = cache.collect_graph_imports(
        owner,
        tree,
        collector=_collect_imports_for_graph,
        module_name="pkg.entry",
        runtime_import_custody=custody,
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="pkg.entry"
        ),
    )
    # The owner scan is source-pure: it defers to the catalog without naming it.
    assert custodied.runtime_catalog is not None and custodied.runtime_catalog.imports
    assert not set(custodied.imports) & set(custody.modules)
    assert set(
        scan_as_runtime_owner(
            tree,
            "pkg.entry",
            source_path=owner,
            custody=custody,
            ast_digest_admission=seeded_admission(
                tree_source, tree, module_name="pkg.entry"
            ),
        ).imports
    ) == set(custody.modules)
    uncustodied = cache.collect_graph_imports(
        owner,
        tree,
        collector=_collect_imports_for_graph,
        module_name="pkg.entry",
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="pkg.entry"
        ),
    )
    assert uncustodied == _collect_imports_for_graph(
        tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="pkg.entry"
        ),
    )
    assert uncustodied != custodied
    assert uncustodied.requires_runtime_package_anchor
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _collect_imports(tree, "pkg.entry")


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


def test_graph_scan_cache_is_ast_digest_keyed_without_certifying_strict_imports(
    tmp_path: Path,
) -> None:
    owner = tmp_path / "entry.py"
    owner.write_text("pass\n", encoding="utf-8")
    cache = _ModuleResolutionCache()
    tree_source = "__package__ = choose_package()\nfrom . import first\n"
    tree = ast.parse(tree_source)

    first_projection = cache.collect_graph_imports(
        owner,
        tree,
        collector=_collect_imports_for_graph,
        module_name="pkg.entry",
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="pkg.entry"
        ),
    )
    imported = next(node for node in ast.walk(tree) if isinstance(node, ast.ImportFrom))
    imported.names[0].name = "second"
    second_projection = cache.collect_graph_imports(
        owner,
        tree,
        collector=_collect_imports_for_graph,
        module_name="pkg.entry",
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="pkg.entry"
        ),
    )

    assert "pkg.first" in first_projection.dynamic_relative_import_candidates
    assert "pkg.second" in second_projection.dynamic_relative_import_candidates
    assert first_projection != second_projection
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _collect_imports(tree, "pkg.entry")


def test_custody_seed_preserves_alias_names_for_one_shared_source(
    tmp_path: Path,
) -> None:
    from molt.cli import module_graph_discovery as discovery
    from molt.cli.module_source import PythonSourceSnapshot

    owner = (tmp_path / "shared.py").resolve()
    owner.write_text(
        "__package__ = choose_package()\nfrom . import child\n", encoding="utf-8"
    )
    first_child = (tmp_path / "first_child.py").resolve()
    second_child = (tmp_path / "second_child.py").resolve()
    first_child.write_text("pass\n", encoding="utf-8")
    second_child.write_text("pass\n", encoding="utf-8")
    tree = ast.parse(owner.read_text(encoding="utf-8"))
    custody = _RuntimeImportScanCustody(
        owners=(("first.owner", owner), ("second.owner", owner)),
        catalog=(
            ("first.owner", owner),
            ("first.child", first_child),
            ("second.owner", owner),
            ("second.child", second_child),
        ),
        owner_ast_digests=(
            ("first.owner", canonical_module_digest(tree)),
            ("second.owner", canonical_module_digest(tree)),
        ),
    )
    cache = _ModuleResolutionCache()
    operation = discovery._ModuleGraphDiscovery(cache, _DEFAULT_TARGET_PYTHON_VERSION)
    for name, path in (("first.child", first_child), ("second.child", second_child)):
        snapshot = PythonSourceSnapshot.capture(path)
        loaded = discovery._load_module_import_scan(
            path,
            purpose=SourceImportPurpose.EXECUTION,
            module_name=name,
            is_package=False,
            import_scan_mode="full",
            resolution_cache=cache,
            project_root=None,
            source_snapshot=snapshot,
        )
        bound = discovery._bind_precomputed_module_import_scan(
            path,
            purpose=SourceImportPurpose.EXECUTION,
            module_name=name,
            import_scan_mode="full",
            scan=loaded.scan,
            snapshot=snapshot,
            target_python=_DEFAULT_TARGET_PYTHON_VERSION,
        )
        discovery._discover_module_graph_from_paths(
            (path,),
            [tmp_path],
            [tmp_path],
            tmp_path,
            None,
            set(),
            resolver_cache=cache,
            discovery=operation,
            precomputed_scans_by_path={path: bound},
            full_scan_roots=True,
        )

    result = discovery._discover_module_graph_from_paths(
        (owner, owner),
        [tmp_path],
        [tmp_path],
        tmp_path,
        None,
        set(),
        full_scan_roots=True,
        runtime_import_custody=custody,
        resolver_cache=cache,
        discovery=operation,
    )

    assert result.graph["first.owner"] == owner
    assert result.graph["second.owner"] == owner


@pytest.mark.parametrize(
    "scope,message",
    [
        ("partial", "full-depth owner scans"),
        ("missing", "lacks live source discovery"),
        ("empty", "lacks live source discovery"),
    ],
)
def test_runtime_owners_require_full_depth_and_live_discovery(
    tmp_path: Path, scope: str, message: str
) -> None:
    from molt.cli.module_graph_discovery import _discover_module_graph_from_paths

    owner, custody = _custody(tmp_path)
    with pytest.raises(ValueError, match=message):
        _discover_module_graph_from_paths(
            (owner,),
            [tmp_path],
            [tmp_path],
            tmp_path / "stdlib",
            None,
            set(),
            full_scan_roots=scope != "partial",
            runtime_import_custody=custody,
            enclosing_scan_authority=(
                _ModuleGraphScanAuthority() if scope == "empty" else None
            ),
        )


def test_runtime_catalog_requires_source_and_survives_graph_unchanged(
    tmp_path: Path,
) -> None:
    owner, custody = _custody(tmp_path)
    custody.validate_graph(dict(custody.catalog))
    with pytest.raises(ValueError, match="lost source authority"):
        custody.validate_graph({"pkg.entry": owner})
    with pytest.raises(ValueError, match="lost source authority"):
        custody.validate_graph(
            {**dict(custody.catalog), "pkg.entry": tmp_path / "wrong.py"}
        )
    with pytest.raises(ValueError, match="requires a source"):
        _RuntimeImportScanCustody(
            owners=(("missing", tmp_path / "missing.py"),),
            catalog=(("missing", tmp_path / "missing.py"),),
            owner_ast_digests=(("missing", "missing"),),
        )
    # Reusing an immutable catalog must not reuse its old filesystem observation.
    dict(custody.catalog)["admitted.target"].unlink()
    with pytest.raises(ValueError, match="requires a source"):
        custody.validate_graph(dict(custody.catalog))
    dict(custody.catalog)["admitted.target"].mkdir()
    with pytest.raises(ValueError, match="requires a source"):
        custody.validate_graph(dict(custody.catalog))


def test_file_loader_owns_its_lazy_importlib_util_dependency() -> None:
    stdlib = Path(__file__).resolve().parents[2] / "src" / "molt" / "stdlib"
    owner = stdlib / "importlib" / "machinery.py"
    tree_source = owner.read_text(encoding="utf-8")
    tree = ast.parse(tree_source)

    available = _collect_imports_for_graph(
        tree,
        "importlib.machinery",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="importlib.machinery"
        ),
    )
    initialization = _collect_imports_for_graph(
        tree,
        "importlib.machinery",
        import_scan_mode="module_init",
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="importlib.machinery"
        ),
    )
    assert "importlib.util" in available.imports
    assert "importlib.util" not in initialization.imports
    assert not available.requires_runtime_package_anchor


def test_real_asyncio_graph_projection_retains_static_and_relative_discovery() -> None:
    stdlib = Path(__file__).resolve().parents[2] / "src" / "molt" / "stdlib"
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
    assert "asyncio.sslproto" in projection.dynamic_relative_import_candidates
    assert "asyncio.exceptions" not in projection.imports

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
    assert {"asyncio.exceptions", "asyncio.sslproto"} <= set(sealed.imports)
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


@pytest.mark.long_pole
# A cold whole-stdlib module-graph discovery (149 s in the 2026-11-20
# landing gate); postsubmit runs it until HF-938 makes discovery fast.
@pytest.mark.slow
def test_real_asyncio_and_importlib_dynamic_sources_join_runtime_custody(
    tmp_path: Path,
) -> None:
    from molt.cli.module_graph import _prepare_entry_module_graph

    entry = tmp_path / "entry.py"
    entry.write_text("import asyncio\nimport importlib.machinery\n", encoding="utf-8")
    stdlib = Path(__file__).resolve().parents[2] / "src" / "molt" / "stdlib"
    reasons: dict[str, set[str]] = {}

    prepared, error = _prepare_entry_module_graph(
        source_path=entry,
        entry_module="entry",
        module_roots=[tmp_path],
        stdlib_root=stdlib,
        project_root=None,
        entry_tree=ast.parse(entry.read_text(encoding="utf-8")),
        diagnostics_enabled=False,
        module_reasons=reasons,
        json_output=False,
        target=admit_target("native"),
        target_sys_platform=None,
    )

    assert error is None and prepared is not None
    assert "asyncio.events" in prepared.module_graph
    assert "asyncio._debug" not in prepared.module_graph
    assert not (stdlib / "asyncio" / "_debug.py").exists()
    custody = prepared.runtime_import_scan_custody
    assert custody is not None
    assert (
        custody.owners_by_module["asyncio"]
        == (stdlib / "asyncio" / "__init__.py").resolve()
    )
    assert (
        custody.owners_by_module["importlib.machinery"]
        == (stdlib / "importlib" / "machinery.py").resolve()
    )
    assert (
        prepared.scan_authority.mode_for("asyncio", prepared.module_graph["asyncio"])
        == "full"
    )
    assert (
        prepared.scan_authority.mode_for(
            "importlib.machinery", prepared.module_graph["importlib.machinery"]
        )
        == "full"
    )


def test_source_claim_cannot_authorize_substituted_ast_or_cache_hit(
    tmp_path: Path,
) -> None:
    owner, custody = _custody(tmp_path)
    cache = _ModuleResolutionCache()
    owner_source = owner.read_text(encoding="utf-8")
    owner_tree = ast.parse(owner_source)
    cache.collect_graph_imports(
        owner,
        owner_tree,
        collector=_collect_imports_for_graph,
        module_name="pkg.entry",
        runtime_import_custody=custody,
        ast_digest_admission=seeded_admission(
            owner_source, owner_tree, module_name="pkg.entry"
        ),
    )
    substituted_tree_source = "__package__ = attacker()\nfrom . import secret\n"
    substituted_tree = ast.parse(substituted_tree_source)
    with pytest.raises(ValueError, match="source AST changed"):
        cache.collect_graph_imports(
            owner,
            substituted_tree,
            collector=_collect_imports_for_graph,
            module_name="pkg.entry",
            runtime_import_custody=custody,
            ast_digest_admission=seeded_admission(
                substituted_tree_source, substituted_tree, module_name="pkg.entry"
            ),
        )

    def owner_scan(tree: ast.AST, source: str) -> _ImportScanRequests:
        admission = seeded_admission(source, tree, module_name="pkg.entry")
        return _collect_import_scan_requests(
            _collect_imports_for_graph(
                tree,
                "pkg.entry",
                runtime_catalog_owner=True,
                ast_digest_admission=admission,
            ),
            tree,
            is_package=owner.name == "__init__.py",
            module_name="pkg.entry",
            import_scan_mode="full",
            target_python=_DEFAULT_TARGET_PYTHON_VERSION,
            ast_digest_admission=admission,
        )

    # A source-pure owner scan of another AST, fresh or persisted, names that
    # AST: this custody cannot complete it.
    with pytest.raises(ValueError, match="source AST changed"):
        custody.complete_owner_scan(
            "pkg.entry", owner, owner_scan(substituted_tree, substituted_tree_source)
        )
    admitted_tree = ast.parse(owner.read_text(encoding="utf-8"))
    admission = _PythonAstDigestAdmission(admitted_tree)
    with pytest.raises(ValueError, match="different tree"):
        _collect_imports(substituted_tree, "pkg.entry", ast_digest_admission=admission)
    imported = next(
        node for node in ast.walk(admitted_tree) if isinstance(node, ast.ImportFrom)
    )
    imported.names[0].name = "mutated"
    with pytest.raises(ValueError, match="source AST changed"):
        custody.complete_owner_scan(
            "pkg.entry", owner, owner_scan(admitted_tree, owner_source)
        )


def _widened(custody: _RuntimeImportScanCustody, tmp_path: Path):
    later = (tmp_path / "later.py").resolve()
    later.write_text("", encoding="utf-8")
    return _RuntimeImportScanCustody(
        owners=custody.owners,
        catalog=(*custody.catalog, ("admitted.later", later)),
        owner_ast_digests=custody.owner_ast_digests,
    )


def test_custody_generations_share_one_owner_scan(tmp_path: Path) -> None:
    owner, custody = _custody(tmp_path)
    widened = _widened(custody, tmp_path)
    tree_source = owner.read_text(encoding="utf-8")
    tree = ast.parse(tree_source)
    cache = _ModuleResolutionCache()

    def projection(generation: _RuntimeImportScanCustody):
        return cache.collect_graph_imports(
            owner,
            tree,
            collector=_collect_imports_for_graph,
            module_name="pkg.entry",
            runtime_import_custody=generation,
            ast_digest_admission=seeded_admission(
                tree_source, tree, module_name="pkg.entry"
            ),
        )

    assert projection(widened) is projection(custody), "the scan names no catalog"
    assert set(
        scan_as_runtime_owner(
            tree,
            "pkg.entry",
            source_path=owner,
            custody=widened,
            ast_digest_admission=seeded_admission(
                tree_source, tree, module_name="pkg.entry"
            ),
        ).imports
    ) == set(widened.modules)


def test_owner_inventory_persists_source_pure_and_completes_each_catalog(
    tmp_path: Path,
) -> None:
    from molt.cli import module_graph_discovery, module_graph_cache

    owner, custody = _custody(tmp_path)
    widened = _widened(custody, tmp_path)

    def analyze(generation: _RuntimeImportScanCustody):
        return module_graph_discovery._load_module_import_scan(
            owner,
            module_name="pkg.entry",
            is_package=False,
            import_scan_mode="full",
            source=None,
            source_filename=str(owner),
            purpose=SourceImportPurpose.INVENTORY,
            resolution_cache=_ModuleResolutionCache(),
            project_root=tmp_path,
            runtime_import_custody=generation,
            namespace_premise=None,
        )

    first = analyze(custody)
    assert set(first.scan.imports) == set(custody.modules)
    assert not first.cache_hit, "the first analysis scans the owner"
    second = analyze(widened)
    assert second.cache_hit, "a later custody generation reuses the persisted scan"
    assert set(second.scan.imports) == set(widened.modules)
    record = module_graph_cache._read_import_scan_record(
        module_graph_cache._import_scan_cache_key(
            owner,
            purpose=SourceImportPurpose.INVENTORY,
            module_name="pkg.entry",
            is_package=False,
            import_scan_mode="full",
            runtime_catalog_owner=True,
        ),
    )
    assert record is not None
    assert b"admitted.target" not in record.payload
    assert b"admitted.later" not in record.payload


@pytest.mark.long_pole
@pytest.mark.parametrize(
    "source,needs_custody",
    [
        ("print(1)\n", False),
        (
            "import importlib.machinery\nfrom math import isqrt\nprint(isqrt(4))\n",
            True,
        ),
    ],
    ids=["print-only", "runtime-import"],
)
@_source_tree_fingerprint_transaction()
def test_graph_import_plan_and_full_frontend_share_runtime_custody(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, source: str, needs_custody: bool
) -> None:
    # Match build()'s transaction: frontend cache reads/writes share one source
    # fingerprint instead of repeatedly scanning the compiler during this test.
    from molt.cli.frontend_pipeline import _prepare_frontend_analysis
    from molt.cli.module_graph import (
        _materialize_import_plan,
        _prepare_entry_module_graph,
    )

    # A print-only micro program no longer imports runtime protocol owners as a
    # side effect of builtin publication. The positive case owns a real import.
    entry = tmp_path / "demo.py"
    entry.write_text(source, encoding="utf-8")
    stdlib = Path(__file__).resolve().parents[2] / "src" / "molt" / "stdlib"
    reasons: dict[str, set[str]] = {}
    graph, error = _prepare_entry_module_graph(
        source_path=entry,
        entry_module="demo",
        module_roots=[tmp_path],
        stdlib_root=stdlib,
        project_root=None,
        entry_tree=ast.parse(entry.read_text(encoding="utf-8")),
        diagnostics_enabled=False,
        module_reasons=reasons,
        json_output=False,
        target=admit_target("native"),
        stdlib_profile="micro",
        target_sys_platform=None,
    )
    assert error is None and graph is not None
    plan = _materialize_import_plan(
        prepared_module_graph=graph,
        module_reasons=reasons,
        stdlib_root=stdlib,
        artifacts_root=tmp_path / "tmp" / "acceptance" / "runs" / "custody" / "build",
        entry_module="demo",
        diagnostics_enabled=False,
    )
    assert plan.runtime_import_scan_custody is graph.runtime_import_scan_custody
    custody = plan.runtime_import_scan_custody
    assert (custody is not None) is needs_custody
    assert plan.runtime_import_dispatch_roots <= plan.known_modules
    if custody is not None:
        custody.validate_graph(plan.module_graph)
        assert set(custody.modules).issubset(plan.runtime_import_dispatch_roots)
        # A from-list operand can request a submodule before resolution knows
        # it is a plain attribute. Its missing lookup carries no initializer.
        assert "math.isqrt" in plan.explicit_imports
        assert "math.isqrt" not in plan.runtime_import_dispatch_roots
        assert "math" in plan.runtime_import_dispatch_roots
    analysis, error = _prepare_frontend_analysis(
        module_graph=plan.module_graph,
        scan_authority=plan.scan_authority,
        module_graph_metadata=plan.module_graph_metadata,
        module_resolution_cache=plan.module_resolution_cache,
        roots=plan.roots,
        stdlib_root=stdlib,
        stdlib_allowlist=set(plan.stdlib_allowlist),
        project_root=tmp_path,
        entry_module="demo",
        json_output=False,
        target_python=graph.target_python,
        dependency_known_modules=plan.known_modules,
        runtime_import_scan_custody=custody,
    )
    assert error is None and analysis is not None
    assert "demo" in analysis.module_order
    if custody is not None:
        assert "importlib.machinery" in analysis.module_order
        # Registry availability and this initializer's dependency edges
        # have independent witnesses. Only the program imports math.
        assert "sys" in analysis.module_deps["importlib.machinery"]
        assert "math" not in analysis.module_deps["importlib.machinery"]
    else:
        assert "importlib.machinery" not in analysis.module_order


@pytest.mark.parametrize("mode", ["module_init"])
@pytest.mark.parametrize("consumer", ["scanner", "cache", "loader"])
def test_every_owner_scan_entry_rejects_incomplete_depth(
    tmp_path: Path,
    mode: ImportScanMode,
    consumer: str,
) -> None:
    from molt.cli.module_graph_discovery import _load_module_import_scan

    owner, custody = _custody(tmp_path)
    tree_source = owner.read_text(encoding="utf-8")
    tree = ast.parse(tree_source)
    with pytest.raises(ValueError, match="full-depth owner scans"):
        if consumer == "scanner":
            _collect_imports_for_graph(
                tree,
                "pkg.entry",
                import_scan_mode=mode,
                runtime_catalog_owner=True,
                ast_digest_admission=seeded_admission(
                    tree_source, tree, module_name="pkg.entry"
                ),
            )
        elif consumer == "cache":
            _ModuleResolutionCache().collect_graph_imports(
                owner,
                tree,
                collector=_collect_imports_for_graph,
                module_name="pkg.entry",
                import_scan_mode=mode,
                runtime_import_custody=custody,
                ast_digest_admission=seeded_admission(
                    tree_source, tree, module_name="pkg.entry"
                ),
            )
        else:
            _load_module_import_scan(
                owner,
                purpose=SourceImportPurpose.EXECUTION,
                module_name="pkg.entry",
                is_package=False,
                import_scan_mode=mode,
                resolution_cache=_ModuleResolutionCache(),
                project_root=None,
                tree=tree,
                runtime_import_custody=custody,
            )


@pytest.mark.parametrize("fromlist", ["names", "[1]", "('*',)"])
@pytest.mark.parametrize("prefix", ["", "__package__ = choose_package()\n"])
def test_dynamic_fromlist_keeps_known_relative_level(
    tmp_path: Path, fromlist: str, prefix: str
) -> None:
    source = (
        prefix + "def load(names):\n"
        f"    return __import__('child', globals(), None, {fromlist}, 1)\n"
    )
    owner, custody = _custody(tmp_path, source)
    tree = ast.parse(source)
    projection = _collect_imports_for_graph(
        tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(source, tree, module_name="pkg.entry"),
    )

    assert projection.requires_runtime_package_anchor
    assert projection.dynamic_relative_import_candidates == ("pkg.child",)
    assert "child" not in projection.imports
    assert "pkg.child" not in projection.imports
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _collect_imports(tree, "pkg.entry")
    assert set(custody.modules) <= set(
        scan_as_runtime_owner(
            tree,
            "pkg.entry",
            source_path=owner,
            custody=custody,
            ast_digest_admission=seeded_admission(
                source, tree, module_name="pkg.entry"
            ),
        ).imports
    )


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
    "spelling",
    ["_MOLT_IMPORTLIB_IMPORT_TRANSACTION", "molt_importlib_import_transaction"],
)
def test_import_transaction_spelling_neither_grants_nor_blocks_identity(
    spelling: str,
) -> None:
    body = f"{spelling}('child', globals(), None, ('*',), 1)\n"
    fake_source = f"{spelling} = object()\n" + body
    fake = ast.parse(fake_source)
    projection = _collect_imports_for_graph(
        fake,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(
            fake_source, fake, module_name="pkg.entry"
        ),
    )
    assert projection.imports == ()
    assert projection.dynamic_relative_import_candidates == ()
    assert not projection.requires_runtime_package_anchor
    assert _collect_import_star_modules(fake, "pkg.entry") == ()

    canonical_source = f"from builtins import __import__ as {spelling}\n" + body
    canonical = ast.parse(canonical_source)
    projection = _collect_imports_for_graph(
        canonical,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(
            canonical_source, canonical, module_name="pkg.entry"
        ),
    )
    assert projection.requires_runtime_package_anchor
    assert projection.dynamic_relative_import_candidates == ("pkg.child",)
    assert "child" not in projection.imports


@pytest.mark.parametrize(
    "source,mode,expected_base,expected_children",
    [
        (
            "__import__('bundle', fromlist=('*',))\n",
            "full",
            "bundle",
            ("bundle.child",),
        ),
        (
            "import bundle\n__import__('bundle', fromlist=('*',))\n",
            "full",
            "bundle",
            ("bundle.child",),
        ),
        (
            "from builtins import __import__ as load\n"
            "load('bundle', fromlist=('*',))\n",
            "full",
            "bundle",
            ("bundle.child",),
        ),
        (
            "from builtins import __import__ as load\n"
            "def helper(name):\n    return load(name, fromlist=('*',))\n"
            "helper('bundle')\n",
            "module_init",
            "bundle",
            ("bundle.child",),
        ),
        (
            "__package__ = choose_package()\n"
            "__import__('bundle', globals(), None, ('*',), 1)\n",
            "full",
            "pkg.bundle",
            ("pkg.bundle.child",),
        ),
        (
            "__import__('bundle', fromlist=('named', '*'))\n",
            "full",
            "bundle",
            ("bundle.named", "bundle.child"),
        ),
    ],
)
def test_call_star_uses_live_all_expansion_without_promoting_discovery(
    tmp_path: Path,
    source: str,
    mode: ImportScanMode,
    expected_base: str,
    expected_children: tuple[str, ...],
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
    cache = _ModuleResolutionCache()

    def complete():
        return _complete_import_scan(
            requests,
            source_path=owner,
            roots=[tmp_path],
            stdlib_root=tmp_path,
            stdlib_allowlist=set(),
            resolution_cache=cache,
            target_python=target,
        )

    completed = complete()
    assert expected_base in completed.dynamic_relative_import_candidates
    assert all(
        child in completed.dynamic_relative_import_candidates
        for child in expected_children
    )
    assert all(child not in completed.imports for child in expected_children)
    assert (expected_base in completed.imports) == source.startswith("import bundle\n")
    # Filesystem-derived __all__ expansion remains live, not cached source closure.
    init.write_text("__all__ = ['later']\n", encoding="utf-8")
    changed = complete()
    assert expected_base + ".later" in changed.dynamic_relative_import_candidates
    assert expected_base + ".child" not in changed.dynamic_relative_import_candidates


@pytest.mark.parametrize(
    "call,error",
    [
        ("__import__('child', level=-1)", "negative_level"),
        ("__import__('child', level=1)", "missing_globals"),
        ("importlib.import_module('.child')", "no_parent"),
        ("importlib.import_module('.child', package=1)", "invalid_package"),
    ],
)
@pytest.mark.parametrize("claim", ["matching", "missing", "name", "path", "ast"])
def test_catchable_call_resolution_errors_require_exact_custody(
    tmp_path: Path,
    call: str,
    error: str,
    claim: str,
) -> None:
    source = (
        "import importlib\ndef caught():\n    try:\n"
        f"        return {call}\n"
        "    except (ValueError, TypeError, ImportError):\n        return 'caught'\n"
    )
    owner, custody = _custody(tmp_path, source)
    tree = ast.parse(source)
    projection = _collect_imports_for_graph(
        tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(source, tree, module_name="pkg.entry"),
    )
    assert projection.requires_runtime_package_anchor
    assert projection.dynamic_relative_import_candidates == ()
    assert "child" not in projection.imports
    tree_source = source
    if claim == "ast":
        tree_source = source + "changed = True\n"
        tree = ast.parse(tree_source)

    module_name = "other.entry" if claim == "name" else "pkg.entry"

    def collect() -> _ImportScanRequests:
        return scan_as_runtime_owner(
            tree,
            module_name,
            source_path=tmp_path / "other.py" if claim == "path" else owner,
            custody=None if claim == "missing" else custody,
            ast_digest_admission=seeded_admission(
                tree_source, tree, module_name=module_name
            ),
        )

    if claim == "matching":
        assert set(custody.modules) <= set(collect().imports)
    elif claim == "ast":
        with pytest.raises(ValueError, match="source AST changed"):
            collect()
    else:
        _assert_not_admitted(collect(), tree, module_name, error=error)


@pytest.mark.parametrize(
    "prefix,statement,error",
    [
        ("", "from .. import child", "beyond_top"),
        ("__package__ = ''\n", "from . import child", "no_parent"),
        ("", "from .. import *", "beyond_top"),
    ],
)
@pytest.mark.parametrize("claim", ["matching", "missing", "name", "path", "ast"])
def test_catchable_relative_statement_errors_require_exact_custody(
    tmp_path: Path,
    prefix: str,
    statement: str,
    error: str,
    claim: str,
) -> None:
    source = prefix + "try:\n    " + statement + "\nexcept ImportError:\n    pass\n"
    owner, custody = _custody(tmp_path, source)
    tree = ast.parse(source)
    projection = _collect_imports_for_graph(
        tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(source, tree, module_name="pkg.entry"),
    )
    assert projection.requires_runtime_package_anchor
    assert projection.imports == ()
    assert projection.dynamic_relative_import_candidates == ()
    tree_source = source
    if claim == "ast":
        tree_source = source + "changed = True\n"
        tree = ast.parse(tree_source)

    module_name = "other.entry" if claim == "name" else "pkg.entry"

    def collect() -> _ImportScanRequests:
        return scan_as_runtime_owner(
            tree,
            module_name,
            source_path=tmp_path / "other.py" if claim == "path" else owner,
            custody=None if claim == "missing" else custody,
            ast_digest_admission=seeded_admission(
                tree_source, tree, module_name=module_name
            ),
        )

    if claim == "matching":
        assert set(custody.modules) <= set(collect().imports)
    elif claim == "ast":
        with pytest.raises(ValueError, match="source AST changed"):
            collect()
    else:
        _assert_not_admitted(collect(), tree, module_name, error=error)


def test_relative_statement_invalid_metadata_stays_rejected_under_custody(
    tmp_path: Path,
) -> None:
    source = "__package__ = 1\nfrom . import child\n"
    owner, custody = _custody(tmp_path, source)
    tree = ast.parse(source)
    with pytest.raises(UnresolvedStaticImportError, match="invalid_package"):
        _collect_imports_for_graph(
            tree,
            "pkg.entry",
            purpose=SourceImportPurpose.INVENTORY,
            ast_digest_admission=seeded_admission(
                source, tree, module_name="pkg.entry"
            ),
        )
    with pytest.raises(UnresolvedStaticImportError, match="invalid_package"):
        scan_as_runtime_owner(
            tree,
            "pkg.entry",
            source_path=owner,
            custody=custody,
            ast_digest_admission=seeded_admission(
                source, tree, module_name="pkg.entry"
            ),
        )


@pytest.mark.parametrize("damage", [None, "missing", "invalid", "old_schema"])
def test_persisted_scan_retains_explicit_dynamic_star_provenance(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    damage: str | None,
) -> None:
    from molt.cli import module_graph_cache, module_source
    from molt.cli.module_graph_discovery import _load_module_import_scan

    owner = tmp_path / "entry.py"
    owner.write_text(
        "import bundle\n__import__('bundle', fromlist=('*',))\n", encoding="utf-8"
    )
    monkeypatch.setattr(
        module_graph_cache,
        "_import_scan_tooling_fingerprint",
        lambda: "star-provenance",
    )
    requests = _load_module_import_scan(
        owner,
        purpose=SourceImportPurpose.EXECUTION,
        module_name="entry",
        is_package=False,
        import_scan_mode="full",
        resolution_cache=_ModuleResolutionCache(),
        project_root=None,
        roots=[tmp_path],
        stdlib_root=tmp_path / "stdlib",
        stdlib_allowlist=set(),
    ).scan.source_requests
    assert requests.imports == ("bundle",)
    assert requests.requires_runtime_package_anchor
    assert requests.star_modules == ()
    assert requests.dynamic_star_modules == ("bundle",)
    module_graph_cache._write_persisted_import_scan(
        owner,
        module_name="entry",
        is_package=False,
        import_scan_mode="full",
        scan=requests,
        snapshot=module_source.PythonSourceSnapshot.capture(owner),
    )
    if damage is not None:
        key = module_graph_cache._import_scan_cache_key(
            owner,
            module_name="entry",
            is_package=False,
            import_scan_mode="full",
        )
        payload = source_records("import-scan")[key]
        if damage == "missing":
            del payload["dynamic_star_modules"]
        elif damage == "invalid":
            payload["dynamic_star_modules"] = [1]
        else:
            payload["version"] -= 1
        replace_source_record("import-scan", key, payload)
    restored = module_graph_cache._read_persisted_import_scan_record(
        owner,
        module_name="entry",
        is_package=False,
        import_scan_mode="full",
    )
    if damage is None:
        assert restored == requests
        assert restored.star_modules == ()
        assert restored.dynamic_star_modules == ("bundle",)
    else:
        assert restored is None


@pytest.mark.parametrize(
    "setup,call,error",
    [
        ("", "__import__('child', level=~0)", "negative_level"),
        ("level = -1\n", "__import__('child', level=level)", "negative_level"),
        ("level = +1\n", "__import__('child', level=-level)", "negative_level"),
        ("", "__import__('child', level=1.5)", "invalid_level"),
        ("level = None\n", "__import__('child', level=level)", "invalid_level"),
        (
            "bad = -1\n",
            "__import__('child', {'__package__': bad}, level=1)",
            "invalid_package",
        ),
        (
            "bad = +1.5\n",
            "__import__('child', {'__name__': bad}, level=1)",
            "invalid_name",
        ),
        ("bad = -1\n", "importlib.import_module('.child', bad)", "invalid_package"),
    ],
)
@pytest.mark.parametrize("claim", ["matching", "missing", "name", "path", "ast"])
def test_known_scalar_import_errors_keep_no_candidate_and_exact_custody(
    tmp_path: Path,
    setup: str,
    call: str,
    error: str,
    claim: str,
) -> None:
    # Locals keep source-owned scalar facts independently of imported-module
    # initialization and the function's replaceable global namespace.
    source = (
        "import importlib\ndef caught():\n"
        + "".join("    " + line + "\n" for line in setup.splitlines())
        + "    try:\n        return "
        + call
        + "\n    except (ValueError, TypeError, ImportError):\n        return 'caught'\n"
    )
    owner, custody = _custody(tmp_path, source)
    tree = ast.parse(source)
    projection = _collect_imports_for_graph(
        tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        namespace_premise=WHOLE_PROGRAM,
        ast_digest_admission=seeded_admission(source, tree, module_name="pkg.entry"),
    )
    assert projection.requires_runtime_package_anchor
    assert projection.dynamic_relative_import_candidates == ()
    assert "child" not in projection.imports
    tree_source = source
    if claim == "ast":
        tree_source = source + "changed = True\n"
        tree = ast.parse(tree_source)

    module_name = "other.entry" if claim == "name" else "pkg.entry"

    def collect() -> _ImportScanRequests:
        return scan_as_runtime_owner(
            tree,
            module_name,
            source_path=tmp_path / "other.py" if claim == "path" else owner,
            custody=None if claim == "missing" else custody,
            namespace_premise=WHOLE_PROGRAM,
            ast_digest_admission=seeded_admission(
                tree_source, tree, module_name=module_name
            ),
        )

    if claim == "matching":
        assert set(custody.modules) <= set(collect().imports)
    elif claim == "ast":
        with pytest.raises(ValueError, match="source AST changed"):
            collect()
    else:
        _assert_not_admitted(
            collect(),
            tree,
            module_name,
            error=error,
            namespace_premise=WHOLE_PROGRAM,
            ast_digest_admission=seeded_admission(
                tree_source, tree, module_name=module_name
            ),
        )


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


def test_graph_cache_reuses_only_still_valid_premise_reads(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    source = "import os\n__all__ = ['VALUE']\nVALUE = 1\ndef helper():\n    return 2\n"
    path = tmp_path / "mod.py"
    path.write_text(source, encoding="utf-8")
    tree = ast.parse(source)
    admission = seeded_admission(source, tree, module_name="mod")
    cache = _ModuleResolutionCache()
    base = replace(WHOLE_PROGRAM, opaque_activation_sources=()).scan_view(
        frozenset({"__all__", "VALUE", "helper", "os"})
    )
    exposed = replace(
        base, opaque_activation_sources=(python_node_source_key(tree.body[-1]),)
    )
    writer = replace(exposed, foreign_writes=("__all__",))
    checks = 0
    original = ScanPremiseReads.holds_under

    def holds_under(
        self: ScanPremiseReads, premise: PythonNamespacePremise | None
    ) -> bool:
        nonlocal checks
        checks += 1
        return original(self, premise)

    monkeypatch.setattr(
        _source_import_scan.ScanPremiseReads, "holds_under", holds_under
    )

    def scan(premise: PythonNamespacePremise) -> _ImportDiscoveryProjection:
        return cache.collect_graph_imports(
            path,
            tree,
            collector=_collect_imports_for_graph,
            module_name="mod",
            import_scan_mode="module_init",
            ast_digest_admission=admission,
            namespace_premise=premise,
        )

    initial = scan(base)
    assert initial.all_exports.status == "known"
    assert scan(base) is initial
    assert checks == 0
    with collect_scan_premise_reads(exposed) as freeze:
        assert scan(exposed) is initial
        replay = freeze()
    assert checks == 1
    assert replay.bindings
    assert replay.export_answers == frozenset({False})
    assert scan(exposed) is initial
    assert checks == 1

    changed = scan(writer)
    assert changed is not initial
    assert changed.all_exports.status == "unknown"
    assert scan(writer) is changed
    assert scan(base) is initial


def test_star_requests_share_one_cached_custodied_graph_pass(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from molt.cli.module_graph_discovery import _load_module_import_scan

    source = "__import__('bundle', fromlist=('*',))\n"
    owner = (tmp_path / "entry.py").resolve()
    owner.write_text(source, encoding="utf-8")
    package = tmp_path / "bundle"
    package.mkdir()
    init = (package / "__init__.py").resolve()
    init.write_text("__all__ = ['child']\n", encoding="utf-8")
    (package / "child.py").write_text("VALUE = 1\n", encoding="utf-8")
    tree = ast.parse(source)
    custody = _RuntimeImportScanCustody(
        owners=(("pkg.entry", owner),),
        catalog=(("pkg.entry", owner), ("bundle", init)),
        owner_ast_digests=(("pkg.entry", canonical_module_digest(tree)),),
    )
    via = tmp_path / "via"
    via.mkdir()
    raw_path = via / ".." / owner.name
    cache = _ModuleResolutionCache()
    original = _source_import_scan._collect_imports
    calls = 0

    def collect(*args, **kwargs):
        nonlocal calls
        calls += 1
        return original(*args, **kwargs)

    monkeypatch.setattr(_source_import_scan, "_collect_imports", collect)
    for path in (raw_path, owner):
        loaded = _load_module_import_scan(
            path,
            purpose=SourceImportPurpose.EXECUTION,
            module_name="pkg.entry",
            is_package=False,
            import_scan_mode="full",
            resolution_cache=cache,
            project_root=None,
            tree=tree,
            source=source,
            roots=[tmp_path],
            stdlib_root=tmp_path,
            stdlib_allowlist=set(),
            runtime_import_custody=custody,
        )
        assert "bundle.child" in loaded.scan.imports
        assert "bundle.child" not in loaded.scan.dynamic_relative_import_candidates
    assert calls == 1
    ((projection, _reads),) = next(
        iter(cache.graph_import_scan_cache.values())
    ).values()
    assert "bundle" in projection.star_modules
    assert projection.dynamic_star_modules == ()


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


@pytest.mark.parametrize(
    "source",
    [
        "items.attribute\nfrom . import child\n",
        "items.attribute\n__import__('child', globals(), level=1)\n",
        "from . import sibling\nfrom . import child\n",
        "import importlib\nfrom . import sibling\nimportlib.import_module('.child', __package__)\n",
        "def load():\n    from . import child\n",
        "__import__('child', {'__package__': __package__, '__name__': 'other.mod'}, globals().__delitem__('__package__'), [], 1)\n",
    ],
)
@pytest.mark.parametrize("claim", ["matching", "name", "path", "ast", "missing"])
def test_statement_and_expression_metadata_share_exact_catalog_custody(
    tmp_path, source, claim
):
    owner, original = _custody(tmp_path, source)
    child = tmp_path / "child.py"
    child.write_text("", encoding="utf-8")
    custody = _RuntimeImportScanCustody(
        owners=original.owners,
        catalog=(*original.catalog, ("pkg.child", child.resolve())),
        owner_ast_digests=original.owner_ast_digests,
    )
    tree = ast.parse(source)
    projection = _collect_imports_for_graph(
        tree,
        "pkg.entry",
        purpose=SourceImportPurpose.INVENTORY,
        ast_digest_admission=seeded_admission(source, tree, module_name="pkg.entry"),
    )
    assert projection.requires_runtime_package_anchor
    assert "pkg.child" in projection.dynamic_relative_import_candidates
    assert "pkg.child" not in projection.imports
    assert "other.child" not in projection.imports
    assert "other.child" not in projection.dynamic_relative_import_candidates
    tree_source = source
    if claim == "ast":
        tree_source = source + "changed = True\n"
        tree = ast.parse(tree_source)

    module_name = "other.entry" if claim == "name" else "pkg.entry"

    def collect() -> _ImportScanRequests:
        return scan_as_runtime_owner(
            tree,
            module_name,
            source_path=tmp_path / "other.py" if claim == "path" else owner,
            custody=None if claim == "missing" else custody,
            ast_digest_admission=seeded_admission(
                tree_source, tree, module_name=module_name
            ),
        )

    if claim == "matching":
        assert set(custody.modules) <= set(collect().imports)
    elif claim == "ast":
        with pytest.raises(ValueError, match="source AST changed"):
            collect()
    else:
        _assert_not_admitted(collect(), tree, module_name)
