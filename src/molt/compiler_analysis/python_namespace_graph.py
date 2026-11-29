"""Shared namespace premises for closed Python source graphs (HF-226).

The syntax authority is ``python_namespace_writes``. This module projects those
summaries onto a caller-owned module topology; it never discovers modules or
reads source paths. Tooling discovery and fixed source inventories share this
aggregation, while each graph owner supplies package-child bindings and decides
when its premise has converged.
"""

from __future__ import annotations

from collections.abc import Callable, Collection, Iterable, Mapping
import ast
import re
import symtable
from molt.typed_cache import typed_cache
from dataclasses import dataclass, field, replace
from pathlib import Path
from types import MappingProxyType
from typing import Final

from molt.compiler_analysis.python_identity_catalog_generated import (
    MemberMask,
    NO_INVALID_MEMBERS,
    ALL_INVALID_MEMBERS,
)
from molt.compiler_analysis.python_binding_facts import ResolvedInitializer
from molt.compiler_analysis.python_binding_flow import (
    PythonBindingFlowPolicy,
    python_canonical_member_writes,
)
from molt.compiler_analysis.python_identity_catalog_generated import PythonMember
from molt.compiler_analysis.python_import_redirects import (
    IMPORT_SPEC_ATTRIBUTES,
    NO_IMPORT_REDIRECTS,
    UNKNOWN_IMPORT_REDIRECTS,
    ImportRedirectIndex,
    ImportRedirects,
    ImportWriter,
    import_redirects,
)
from molt.compiler_analysis.python_namespace_writes import PythonNamespaceWrite
from molt.compiler_analysis.python_source_keys import (
    PythonSourceKey,
    python_node_source_key,
)
from molt.compiler_analysis.python_lexical_scope import python_scope_declarations
from molt.compiler_analysis.python_value_identity import (
    canonical_import_binding_write_mask,
)


# Computed member writes affect every premise only when they can spell
# one of the names governing instance type or closure cell identity.
_IDENTITY_WRITE_NAMES: Final = ("__class__", "cell_contents")


# The frame-locals writer as a scan view states it: present, site elided.
_SCAN_FRAME_LOCALS_WRITER: Final = "a frame-locals writer in the graph"

# The premise fields a binding policy reads, each with the policy field it
# sets (``python_namespace_binding_policy``). A scan reads its premise only
# through this table and the ``__all__`` check's ``foreign_writes``, so a scan
# view keeps exactly these fields: its cache key holds nothing a scan does not
# read, and a field the policy does not read never re-keys a scan.
_BINDING_POLICY_FIELDS: Final = (
    ("normal_none_intrinsics", "normal_none_intrinsics"),
    ("foreign_writes", "foreign_namespace_writes"),
    ("foreign_universe", "foreign_namespace_universe"),
    ("member_writes", "callback_member_writes"),
    ("entry_member_writes", "entry_invalid_members"),
    ("noncanonical_imports", "noncanonical_imports"),
    ("opaque_activation_sources", "opaque_activation_sources"),
    ("code_rebinding", "code_rebinding"),
    ("frame_locals_writer", "frame_locals_writer"),
)


@dataclass(frozen=True, slots=True)
class PythonNamespacePremise:
    """One module's namespace premise, verified over a closed graph (HF-226).

    ``foreign_writes`` lists, sorted, the names graph code outside the module
    writes into its namespace: named writes and submodule bindings; ``None``
    when a written name is computed. ``member_writes`` lists the canonical
    members code anywhere in the graph writes. The binding flow keeps every
    other global and member fact across callbacks. ``namespace_reflected``
    holds when activated graph code may reach the module's namespace mapping
    by identity (a ``reflection`` row naming it or any module), so the mapping
    must hold every global. ``code_rebinding`` holds when activated graph code
    reads a code object (a ``code`` row) or a native extension can: then
    ``FunctionType`` may run any function over another globals mapping, so no
    function's global read is its module's. ``escape_writes`` pairs, sorted,
    each name some code stores as an attribute while the module's value has
    escaped (call_anatomy.md 4.5a) with its first writer site; those names are
    also in ``foreign_writes``.
    """

    foreign_writes: tuple[str, ...] | None
    member_writes: MemberMask
    entry_member_writes: MemberMask
    noncanonical_imports: tuple[str, ...]
    opaque_activation_sources: tuple[PythonSourceKey, ...] | None = None
    namespace_reflected: bool = False
    code_rebinding: bool = False
    escape_writes: tuple[tuple[str, str], ...] = ()
    # The first site that may assign ``__class__`` on an instance anywhere in
    # the graph: a named ``__class__`` store on a receiver that is not a
    # module, a computed-name attribute store, or a native extension. None:
    # no code can change an instance's class, so a constructor's result is
    # exactly its class for its whole lifetime (call_anatomy.md 4.5,
    # "Implementation (field slots)").
    instance_class_writer: str | None = None
    # The first site that may write a running function's locals through a
    # PEP 667 frame proxy: an ``f_locals`` use anywhere in the graph that may
    # write through it or hand it to code that may (a store, a delete, a
    # writing method, a return or an escape; a read is no writer), or a
    # native extension. None: no code can rebind a fast local behind its
    # function's back, so on a 3.13+ target a callback leaves a function's
    # locals in SSA as it does before 3.13 (HF-901).
    frame_locals_writer: str | None = None
    # Pairs (method source, class statement source), sorted: every entry of
    # the method binds its first parameter to an instance that class
    # statement built (`PythonSourceDemands.exact_receivers`), so the method
    # compiles with an exact `self` (design 78, 3.8).
    exact_receivers: tuple[tuple[PythonSourceKey, PythonSourceKey], ...] = ()
    # Set only on a scan view: the names its source can spell. ``foreign_writes``
    # then lists only those, and the binding analysis treats any other name a
    # computed key reaches as foreign-written (HF-926).
    foreign_universe: frozenset[str] | None = None
    # The first site that may write a closure cell behind the code that owns
    # it: a named ``cell_contents`` store or delete anywhere in the graph, a
    # computed-name attribute store, a frame-locals writer (a PEP 667 proxy
    # writes free variables), or a native extension. None: a cell changes only
    # through a ``nonlocal`` or class-statement binding its own scope spells,
    # so a method's ``__class__`` cell holds its class once the class statement
    # creates it (design 78, 5.10 step 4: static ``super()``).
    cell_writer: str | None = None
    normal_none_intrinsics: int = 0
    # Rows (initializer source, class statement source, construction sites),
    # sorted: only resolved constructions enter the class's initializer
    # (`PythonSourceDemands.resolved_initializers`, the generalization of
    # ``exact_receivers``), so no unseen caller runs its generic body once
    # each site enters it directly.
    resolved_initializers: tuple[ResolvedInitializer, ...] = ()
    # Pairs (class statement source, reason), sorted: the first entry or
    # exposure that refused each constructed class statement its row.
    initializer_refusals: tuple[tuple[PythonSourceKey, str], ...] = ()

    def scan_view(
        self, universe: frozenset[str] | None = None
    ) -> PythonNamespacePremise:
        """The premise a source scan reads, for a source naming ``universe``.

        A scan reads the premise only through its binding policy
        (``python_namespace_binding_policy``, not lowering) and the ``__all__``
        export check, so the view keeps the ``_BINDING_POLICY_FIELDS`` and
        every other field takes its default. Lowering-only facts
        (``exact_receivers``, escape writer sites, namespace reflection, the
        instance-class and cell writers) therefore never revise or re-key
        a scan. With ``universe`` (``python_namespace_name_universe``) the
        foreign names shrink to those the source can spell: the binding
        analysis reaches any other name only through a computed key, and then
        treats it as foreign-written. A write of a name the module never spells
        therefore neither revises nor re-keys its scan (HF-926).
        """
        if self.foreign_universe is not None:
            raise ValueError("a scan view is not a whole premise")
        foreign = self.foreign_writes
        if foreign is None or universe is None:
            universe = None
        else:
            foreign = tuple(name for name in foreign if name in universe)
        read = {name: getattr(self, name) for name, _policy in _BINDING_POLICY_FIELDS}
        read.update(
            foreign_writes=foreign,
            foreign_universe=universe,
            # A scan reads only whether a frame-locals writer exists, never
            # its site, so a site change re-keys no scan.
            frame_locals_writer=None
            if self.frame_locals_writer is None
            else _SCAN_FRAME_LOCALS_WRITER,
        )
        return PythonNamespacePremise(**read)

    def escape_writer(self, name: str) -> str | None:
        """The first site that may write ``name`` through an escaped value."""
        return dict(self.escape_writes).get(name)


# Module names the binding analysis and export check consult without a
# spelling in the source: loader metadata, builtins and export controls.
_IMPLICIT_MODULE_NAMES = frozenset(
    {
        "__name__",
        "__package__",
        "__spec__",
        "__path__",
        "__file__",
        "__cached__",
        "__loader__",
        "__doc__",
        "__builtins__",
        "__all__",
        "__annotations__",
        "__annotate__",
        "__conditional_annotations__",
        "__dict__",
        "__getattr__",
        "__dir__",
        "__class__",
        "__debug__",
    }
)
_IDENTIFIER = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")


def _module_scope_names(table: symtable.SymbolTable) -> set[str]:
    """Names that resolve in the module namespace from any scope: every
    module-level symbol, and each nested scope's global references."""
    names = {symbol.get_name() for symbol in table.get_symbols()}
    pending = list(table.get_children())
    while pending:
        child = pending.pop()
        names.update(
            symbol.get_name()
            for symbol in child.get_symbols()
            if symbol.is_global() or symbol.is_declared_global()
        )
        pending.extend(child.get_children())
    return names


def python_namespace_stability_reason(
    own_names: frozenset[str] | None, premise: PythonNamespacePremise | None, name: str
) -> str | None:
    """Why code may rebind ``name`` after initialization, or None."""
    if own_names is None:
        return "its module reflects its own namespace dynamically"
    if name in own_names:
        return "deferred code in its module writes it (global declaration)"
    if premise is None or premise.foreign_writes is None:
        return (
            "the program writes some module namespace by a computed name "
            "or mapping, so no module's foreign writers are known"
        )
    writer = premise.escape_writer(name)
    if writer is not None:
        return f"written at {writer} through an escaped module value"
    if name in premise.foreign_writes:
        return "another module writes it by name"
    return None


@dataclass(frozen=True, slots=True)
class PythonModulePublications:
    leading_imports: Mapping[str, str]
    functions: Mapping[str, PythonSourceKey]
    qualified_calls: Mapping[PythonSourceKey, tuple[str, str]]
    module_getattr: bool


def python_module_publications(tree: ast.Module) -> PythonModulePublications:
    """Ordinary source publications whose successful acquisition has one producer.

    An import preceding every executable declaration also precedes any call
    through code the module publishes, even when initialization is reentered.
    Count all module-scope binders (including deletes, branches and walruses)
    before admitting a name. A star import can replace every binding.
    """
    imports: dict[str, str] = {}
    functions: dict[str, PythonSourceKey] = {}
    calls = {}
    bound: set[str] = set()
    duplicate: set[str] = set()
    leading = True
    star = False
    for statement in tree.body:
        declarations = python_scope_declarations((statement,), eager_annotations=True)
        duplicate.update(bound & declarations.bound)
        bound.update(declarations.bound)
        if isinstance(statement, ast.Import) and leading:
            for alias in statement.names:
                name = alias.asname or alias.name
                if name in imports:
                    duplicate.add(name)
                if "." not in alias.name:
                    imports[name] = alias.name
                else:
                    duplicate.add(alias.asname or alias.name.partition(".")[0])
        elif isinstance(statement, ast.Expr) and isinstance(
            statement.value, ast.Constant
        ):
            pass
        elif isinstance(statement, ast.ImportFrom) and statement.module == "__future__":
            pass
        else:
            leading = False
        if (
            isinstance(statement, ast.FunctionDef)
            and not statement.decorator_list
            and not statement.type_params
        ):
            functions[statement.name] = python_node_source_key(statement)
        for node in ast.walk(statement):
            if isinstance(node, ast.Global):
                duplicate.update(node.names)
            if isinstance(node, ast.NamedExpr) and isinstance(node.target, ast.Name):
                # The target may become visible during a function's defaults
                # or an eager annotation, before its following STORE_NAME.
                duplicate.add(node.target.id)
            if isinstance(node, ast.ImportFrom) and any(
                a.name == "*" for a in node.names
            ):
                star = True
            if (
                isinstance(node, ast.Call)
                and isinstance(node.func, ast.Attribute)
                and isinstance(node.func.value, ast.Name)
            ):
                calls[python_node_source_key(node)] = (
                    node.func.value.id,
                    node.func.attr,
                )
    return PythonModulePublications(
        {
            name: module
            for name, module in imports.items()
            if not star and name not in duplicate
        },
        {
            name: key
            for name, key in functions.items()
            if not star and name not in duplicate
        },
        calls,
        star or "__getattr__" in bound or "__getattr__" in duplicate,
    )


@dataclass(frozen=True, slots=True)
class SourceModuleNames:
    universe: frozenset[str]
    initializer_bindings: frozenset[str]
    isolate_spawn_line: int | None
    callable_candidates: tuple[tuple[PythonSourceKey, str], ...]


@typed_cache(maxsize=512)
def python_source_module_names(text: str) -> SourceModuleNames | None:
    """Source namespace declarations shared by discovery and integration."""
    try:
        table = symtable.symtable(text, "<module>", "exec")
        tree = ast.parse(text)
    except (SyntaxError, ValueError):
        return None
    names = _module_scope_names(table) | _IMPLICIT_MODULE_NAMES
    isolate_spawn_line: int | None = None
    for node in ast.walk(tree):
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            # Literal keys, __all__ rows and string annotations name globals
            # by value; escapes are already decoded here.
            names.update(_IDENTIFIER.findall(node.value))
            if node.value == "molt_thread_spawn" and (
                isolate_spawn_line is None or node.lineno < isolate_spawn_line
            ):
                # The intrinsic loader admits this operation by literal id.
                # Any source that names it may enter another isolate.
                isolate_spawn_line = node.lineno
        annotation = (
            node.annotation
            if isinstance(node, (ast.arg, ast.AnnAssign))
            else node.returns
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
            else None
        )
        if annotation is not None:
            # PEP 563 annotations are never compiled, so the symbol table
            # omits their names; annotation introspection still reads them.
            names.update(
                name.id for name in ast.walk(annotation) if isinstance(name, ast.Name)
            )
    from molt.compiler_analysis.python_body_materialization import (
        flat_callable_declarations,
    )

    return SourceModuleNames(
        frozenset(names),
        frozenset(
            symbol.get_name()
            for symbol in table.get_symbols()
            if symbol.is_assigned() or symbol.is_imported() or symbol.is_namespace()
        ),
        isolate_spawn_line,
        flat_callable_declarations(tree),
    )


def python_namespace_name_universe(text: str | None) -> frozenset[str] | None:
    """Every name a module's own code can reach in its namespace by spelling.

    The module's symbols and the global references of its nested scopes
    (function locals and parameters excluded), identifiers in its string
    literals, its annotation names, and the module dunders the analysis
    consults unspelled. A name outside it reaches the namespace only through a
    computed key, which the binding analysis treats as foreign-written under
    a scan view. None (no projection) when the text is unavailable or does not
    compile.
    """
    if text is None:
        return None
    names = python_source_module_names(text)
    return None if names is None else names.universe


def python_namespace_binding_policy[P: PythonBindingFlowPolicy](
    policy: P, premise: PythonNamespacePremise | None
) -> P:
    """Apply a closed graph's initial and future uncertainty together.

    A reached writer may already have run before the first acquisition. Its
    entry mask must travel with callback writes through every graph consumer.
    Standalone callers keep their explicit policy when no graph was proved.

    Exposure lets unknown code activate a definition. A code rebinder permits
    that activation to read another globals mapping. Discovery and lowering
    consume these independent facts from the same graph premise.
    """
    if premise is None:
        return policy
    values = {
        policy_field: getattr(premise, premise_field)
        for premise_field, policy_field in _BINDING_POLICY_FIELDS
    }
    return replace(policy, **values)


@dataclass(frozen=True, slots=True)
class PythonGraphNamespaceWrites:
    """Named namespace writes found in one walk of a closed graph."""

    # Target source -> names written into it; None when a name is computed.
    by_source: Mapping[Path, frozenset[str] | None]
    # Names written into a namespace reached by a computed ``sys.modules`` key.
    any_module: frozenset[str] | None
    members: MemberMask
    entry_members: MemberMask
    # Sources whose namespace mapping a reflection row reaches; None when one
    # reaches any module's (a computed key, ``__globals__``, ``f_globals``).
    reflected: frozenset[Path] | None = frozenset()
    # Whether some activated code reads a code object (a ``code`` row).
    code_rebinding: bool = False
    # Named attribute stores on receivers that are not module references,
    # each with its first writer site (``member_store`` rows).
    member_stores: Mapping[str, str] = field(default_factory=dict)
    # Sources whose module value escapes; None when a computed key's does.
    escaped: frozenset[Path] | None = frozenset()
    # First computed writer for each identity-sensitive member it may spell.
    computed_member_writes: Mapping[str, str] = field(default_factory=dict)
    # Who can change what an import yields (bedrock §13, D1): one graph fact.
    import_redirects: ImportRedirects = NO_IMPORT_REDIRECTS
    # The first ``frame_locals`` row's site (a PEP 667 frame proxy use that
    # may write).
    frame_locals_writer: str | None = None
    # Named attribute stores on a local proven to hold a function or class
    # object (``local_definition_store`` rows): module writes only while a
    # frame-locals writer could rebind that local (``_module_member_stores``).
    local_definition_stores: Mapping[str, str] = field(default_factory=dict)

    def premise(
        self,
        source: Path,
        children: frozenset[str],
        *,
        noncanonical_imports: tuple[str, ...] = (),
        opaque_activation_sources: tuple[PythonSourceKey, ...] | None = None,
        native_code: bool = False,
    ) -> PythonNamespacePremise:
        return _namespace_premise(
            self.by_source.get(source, frozenset()),
            self.any_module,
            self.members,
            self.entry_members,
            children,
            _redirected_canonical(
                noncanonical_imports, self.import_redirects.canonical_redirected()
            ),
            opaque_activation_sources,
            self.reflected is None or source in self.reflected,
            self.code_rebinding or native_code,
            _escape_writes(
                source,
                self.escaped,
                _module_member_stores(
                    self.member_stores,
                    self.local_definition_stores,
                    _frame_locals_writer(self.frame_locals_writer, native_code),
                ),
            ),
            _instance_class_writer(
                self.member_stores, self.computed_member_writes, native_code
            ),
            _frame_locals_writer(self.frame_locals_writer, native_code),
            _cell_writer(
                self.member_stores,
                self.computed_member_writes,
                self.frame_locals_writer,
                native_code,
            ),
        )


def _redirected_canonical(
    noncanonical_imports: tuple[str, ...], redirected: tuple[str, ...]
) -> tuple[str, ...]:
    """A canonical provider some writer redirects is not canonical (M7)."""
    if not redirected:
        return noncanonical_imports
    return tuple(sorted({*noncanonical_imports, *redirected}))


def _instance_class_writer(
    stores: Mapping[str, str], computed: Mapping[str, str], native_code: bool
) -> str | None:
    if "__class__" in stores:
        return stores["__class__"]
    site = computed.get("__class__")
    return site or ("a native extension module" if native_code else None)


def _cell_writer(
    stores: Mapping[str, str],
    computed: Mapping[str, str],
    frame_locals: str | None,
    native_code: bool,
) -> str | None:
    for site in (
        stores.get("cell_contents"),
        computed.get("cell_contents"),
        frame_locals,
    ):
        if site is not None:
            return site
    return "a native extension module" if native_code else None


def _frame_locals_writer(site: str | None, native_code: bool) -> str | None:
    if site is not None:
        return site
    return "a native extension module" if native_code else None


def _site_order(site: str) -> tuple[str, int]:
    label, _, line = site.rpartition(":")
    return (label, int(line)) if line.isdigit() else (site, 0)


def _earlier_site(known: str | None, site: str | None) -> bool:
    """Whether ``site`` is a first writer site to keep over ``known``."""
    return site is not None and (
        known is None or _site_order(site) < _site_order(known)
    )


def _earlier_sites(
    known: Mapping[str, str], batch: Mapping[str, str]
) -> dict[str, str]:
    """Each store name's first writer site by (module, line), whatever order
    discovery admits the writers in: a new name, or an earlier site."""
    return {
        name: site
        for name, site in batch.items()
        if _earlier_site(known.get(name), site)
    }


def _module_member_stores(
    stores: Mapping[str, str],
    local_definitions: Mapping[str, str],
    frame_locals_writer: str | None,
) -> Mapping[str, str]:
    """The named stores that may write an escaped module's namespace.

    A store on a local that holds only function or class objects writes no
    module unless a frame-locals writer can rebind that local to one (HF-926).
    """
    if frame_locals_writer is None or not local_definitions:
        return stores
    return {**local_definitions, **stores}


def _escape_writes(
    source: Path, escaped: Collection[Path] | None, stores: Mapping[str, str]
) -> tuple[tuple[str, str], ...]:
    if escaped is not None and source not in escaped:
        return ()
    return tuple(sorted(stores.items()))


NO_GRAPH_NAMESPACE_WRITES = PythonGraphNamespaceWrites(
    MappingProxyType({}), frozenset(), NO_INVALID_MEMBERS, NO_INVALID_MEMBERS
)
UNKNOWN_GRAPH_NAMESPACE_WRITES = PythonGraphNamespaceWrites(
    MappingProxyType({}),
    None,
    ALL_INVALID_MEMBERS,
    ALL_INVALID_MEMBERS,
    None,
    True,
    computed_member_writes=MappingProxyType(
        dict.fromkeys(_IDENTITY_WRITE_NAMES, "an unknown graph")
    ),
    import_redirects=UNKNOWN_IMPORT_REDIRECTS,
    frame_locals_writer="an unknown graph",
)


def _namespace_premise(
    named: frozenset[str] | set[str] | None,
    any_module: frozenset[str] | set[str] | None,
    members: MemberMask,
    entry_members: MemberMask,
    children: frozenset[str],
    noncanonical_imports: tuple[str, ...],
    opaque_activation_sources: tuple[PythonSourceKey, ...] | None,
    reflected: bool = False,
    code_rebinding: bool = False,
    escape_writes: tuple[tuple[str, str], ...] = (),
    instance_class_writer: str | None = None,
    frame_locals_writer: str | None = None,
    cell_writer: str | None = None,
    normal_none_intrinsics: int = 0,
) -> PythonNamespacePremise:
    return PythonNamespacePremise(
        None
        if named is None or any_module is None
        else tuple(
            sorted(children | named | any_module | {name for name, _ in escape_writes})
        ),
        members,
        entry_members,
        noncanonical_imports,
        opaque_activation_sources,
        reflected,
        code_rebinding,
        escape_writes,
        instance_class_writer,
        frame_locals_writer,
        cell_writer=cell_writer,
        normal_none_intrinsics=normal_none_intrinsics,
    )


def join_python_namespace_premises(
    left: PythonNamespacePremise | None, right: PythonNamespacePremise | None
) -> PythonNamespacePremise | None:
    """Join scan authorities; an unverified namespace cannot grant precision."""
    if left is None or right is None:
        return None
    if left.foreign_universe is not None or right.foreign_universe is not None:
        raise ValueError("scan views do not join; join whole premises")
    names = (
        None
        if left.foreign_writes is None or right.foreign_writes is None
        else tuple(sorted(set(left.foreign_writes) | set(right.foreign_writes)))
    )
    return PythonNamespacePremise(
        names,
        left.member_writes | right.member_writes,
        left.entry_member_writes | right.entry_member_writes,
        tuple(sorted(set(left.noncanonical_imports) | set(right.noncanonical_imports))),
        None
        if left.opaque_activation_sources is None
        or right.opaque_activation_sources is None
        else tuple(
            sorted(
                set(left.opaque_activation_sources)
                | set(right.opaque_activation_sources)
            )
        ),
        left.namespace_reflected or right.namespace_reflected,
        left.code_rebinding or right.code_rebinding,
        tuple(
            sorted(
                {
                    **dict(right.escape_writes),
                    **dict(left.escape_writes),
                }.items()
            )
        ),
        left.instance_class_writer or right.instance_class_writer,
        left.frame_locals_writer or right.frame_locals_writer,
        tuple(sorted(set(left.exact_receivers) & set(right.exact_receivers))),
        cell_writer=left.cell_writer or right.cell_writer,
        normal_none_intrinsics=left.normal_none_intrinsics
        & right.normal_none_intrinsics,
        resolved_initializers=tuple(
            sorted(set(left.resolved_initializers) & set(right.resolved_initializers))
        ),
        initializer_refusals=tuple(
            sorted(
                {
                    **dict(right.initializer_refusals),
                    **dict(left.initializer_refusals),
                }.items()
            )
        ),
    )


class PythonGraphNamespaceIndex:
    """One mutable writer index for an operation's monotone discovery queue.

    Merging a source visits only that source's writes. A global delta is
    reported separately so graph owners can wake affected scans without copying
    or visiting every previously indexed target on each module admission.
    """

    def __init__(self, *, normal_none_intrinsics: int = 0) -> None:
        self.normal_none_intrinsics = normal_none_intrinsics
        self.by_source: dict[Path, set[str] | None] = {}
        self.any_module: set[str] | None = set()
        self.members = NO_INVALID_MEMBERS
        self.entry_members = NO_INVALID_MEMBERS
        self.reflected: set[Path] | None = set()
        self.code_rebinding = False
        self.member_stores: dict[str, str] = {}
        self.local_definition_stores: dict[str, str] = {}
        self.computed_member_writes: dict[str, str] = {}
        self.frame_locals_writer: str | None = None
        self.escaped: set[Path] | None = set()
        self._import_redirects = ImportRedirectIndex()

    @property
    def import_redirects(self) -> ImportRedirects:
        return self._import_redirects.snapshot()

    def has_import_redirect(self, module: str) -> bool:
        return self._import_redirects.may_redirect(module)

    def merge(self, batch: PythonGraphNamespaceWrites) -> frozenset[Path] | None:
        changed: set[Path] = set()
        # The graph fact is stored once here; a premise sees only its
        # canonical projection (M7), so only that projection wakes scans.
        canonical_change = self._import_redirects.merge(batch.import_redirects)
        new_stores = _earlier_sites(self.member_stores, batch.member_stores)
        self.member_stores.update(new_stores)
        new_local_stores = _earlier_sites(
            self.local_definition_stores, batch.local_definition_stores
        )
        self.local_definition_stores.update(new_local_stores)
        new_computed = _earlier_sites(
            self.computed_member_writes, batch.computed_member_writes
        )
        self.computed_member_writes.update(new_computed)
        escape_global = bool(new_computed) or any(
            name in new_stores for name in _IDENTITY_WRITE_NAMES
        )
        # The frame-locals writer is one fact of every premise.
        if batch.frame_locals_writer is not None and self.frame_locals_writer is None:
            self.frame_locals_writer = batch.frame_locals_writer
            escape_global = True
        if self.escaped is not None:
            if batch.escaped is None:
                self.escaped = None
                escape_global = (
                    escape_global
                    or bool(self.member_stores)
                    or bool(self.local_definition_stores)
                )
            else:
                added_sources = batch.escaped - self.escaped
                self.escaped.update(added_sources)
                if self.member_stores or self.local_definition_stores:
                    changed.update(added_sources)
        # A local-definition store reaches escaped modules only under a
        # frame-locals writer, which a native extension may supply per
        # premise; waking them is safe, as unchanged premises compare equal.
        if new_stores or new_local_stores:
            if self.escaped is None:
                escape_global = True
            else:
                changed.update(self.escaped)
        members = self.members | batch.members
        entry_members = self.entry_members | batch.entry_members
        global_change = (
            escape_global
            or canonical_change
            or members != self.members
            or entry_members != self.entry_members
        )
        self.members = members
        self.entry_members = entry_members
        if batch.code_rebinding and not self.code_rebinding:
            self.code_rebinding = True
            global_change = True
        if self.reflected is not None:
            if batch.reflected is None:
                self.reflected = None
                global_change = True
            else:
                added = batch.reflected - self.reflected
                self.reflected.update(added)
                changed.update(added)
        if self.any_module is not None:
            if batch.any_module is None:
                self.any_module = None
                global_change = True
            else:
                added = batch.any_module - self.any_module
                if added:
                    self.any_module.update(added)
                    global_change = True
        if self.any_module is None:
            # Unknown is absorbing for every target in this operation. Named
            # additions cannot change any premise, so retain no dead index.
            self.by_source.clear()
            return None if global_change else frozenset(changed)
        for source, names in batch.by_source.items():
            if source not in self.by_source:
                if names is None or names:
                    self.by_source[source] = None if names is None else set(names)
                    changed.add(source)
                continue
            previous = self.by_source[source]
            if previous is None:
                continue
            if names is None:
                self.by_source[source] = None
                changed.add(source)
            else:
                added = names - previous
                if added:
                    previous.update(added)
                    self.by_source[source] = previous
                    changed.add(source)
        return None if global_change else frozenset(changed)

    def premise(
        self,
        source: Path,
        children: frozenset[str],
        *,
        noncanonical_imports: tuple[str, ...] = (),
        opaque_activation_sources: tuple[PythonSourceKey, ...] | None = None,
        native_code: bool = False,
    ) -> PythonNamespacePremise:
        return _namespace_premise(
            self.by_source.get(source, frozenset()),
            self.any_module,
            self.members,
            self.entry_members,
            children,
            _redirected_canonical(
                noncanonical_imports, self._import_redirects.canonical_redirected
            ),
            opaque_activation_sources,
            self.reflected is None or source in self.reflected,
            self.code_rebinding or native_code,
            _escape_writes(
                source,
                self.escaped,
                _module_member_stores(
                    self.member_stores,
                    self.local_definition_stores,
                    _frame_locals_writer(self.frame_locals_writer, native_code),
                ),
            ),
            _instance_class_writer(
                self.member_stores, self.computed_member_writes, native_code
            ),
            _frame_locals_writer(self.frame_locals_writer, native_code),
            _cell_writer(
                self.member_stores,
                self.computed_member_writes,
                self.frame_locals_writer,
                native_code,
            ),
            normal_none_intrinsics=self.normal_none_intrinsics,
        )


def bind_namespace_writer(
    write: PythonNamespaceWrite, module: str
) -> PythonNamespaceWrite:
    """Name the writing module of an own-module escape for a flattened graph walk.

    An ``own_module_escape`` row means the writer's own module value escaped;
    a caller that aggregates many modules' rows at once names it here.
    """
    if write.construct != "own_module_escape":
        return write
    return replace(write, module=module, construct="module_escape")


def graph_python_namespace_writes(
    writes: Iterable[PythonNamespaceWrite],
    resolve_module: Callable[[str], Path | None],
    *,
    entry: bool = True,
    writer: tuple[str, Path] | None = None,
) -> PythonGraphNamespaceWrites:
    """Aggregate named writes against the caller's admitted source topology.

    Source capture, package children, graph discovery and fixpoint scheduling
    remain with the graph owner; this function performs no filesystem work.
    """
    by_source: dict[Path, set[str] | None] = {}
    any_module: set[str] | None = set()
    reflected: set[Path] | None = set()
    code_rebinding = False
    members = NO_INVALID_MEMBERS
    member_stores: dict[str, str] = {}
    local_definition_stores: dict[str, str] = {}
    computed_member_writes: dict[str, str] = {}
    frame_locals: tuple[int, str] | None = None
    escaped: set[Path] | None = set()
    label = writer[0] if writer is not None else "<module>"
    global_writers: list[ImportWriter] = []
    key_writers: list[tuple[str, ImportWriter]] = []
    bound_writers = []
    guarded = []
    # D2b spec facts (python_import_redirects.ImportRedirects.closed_writers).
    spec_writers: list[tuple[str | None, ImportWriter]] = []
    spec_member_stores: list[ImportWriter] = []
    escaped_names: set[str] | None = set()
    import_hook_writers: list[ImportWriter] = []
    for write in writes:
        site = f"{label}:{write.line}"
        if write.construct in {"attribute", "setattr", "namespace"} and (
            write.name is None or write.name in IMPORT_SPEC_ATTRIBUTES
        ):
            spec_writers.append(
                (
                    write.module,
                    ImportWriter(
                        site, f"{write.construct} store of {write.name or 'a name'}"
                    ),
                )
            )
        elif write.construct == "reflection":
            # A namespace mapping reached by identity may store any name; the
            # ``sys`` mapping can rebind ``sys.modules`` itself.
            spec_writers.append(
                (
                    None if write.module in (None, "sys") else write.module,
                    ImportWriter(site, "a namespace reflection"),
                )
            )
        elif write.construct == "member_store" and write.name == "_initializing":
            spec_writers.append((None, ImportWriter(site, "an _initializing store")))
        elif write.construct == "member_store" and write.name in IMPORT_SPEC_ATTRIBUTES:
            # Joined with escaped module values as the premise joins named
            # stores (``_escape_writes``); a computed store on a non-module
            # receiver writes no module namespace there either.
            spec_member_stores.append(ImportWriter(site, f"a store of {write.name}"))
        if write.construct == "module_escape" and escaped_names is not None:
            if write.module is None:
                escaped_names = None
            else:
                escaped_names.add(write.module)
        elif write.construct == "own_module_escape" and escaped_names is not None:
            if writer is None:
                escaped_names = None
            else:
                escaped_names.add(writer[0])
        if write.construct == "guarded_import":
            guarded.append(
                (
                    write.module if write.key_bound is None else write.key_bound,
                    ImportWriter(site, "an import under a swallowing handler"),
                    write.initialized,
                )
            )
            continue
        if write.construct == "frame_locals":
            if frame_locals is None or write.line < frame_locals[0]:
                frame_locals = (write.line, f"{label}:{write.line}")
            continue
        if write.construct == "computed_member_store":
            for name in _IDENTITY_WRITE_NAMES:
                if (
                    write.key_bound is None or write.key_bound.admits(name)
                ) and _earlier_site(computed_member_writes.get(name), site):
                    computed_member_writes[name] = site
            continue
        if write.construct == "member_store":
            assert write.name is not None
            member_stores.setdefault(write.name, f"{label}:{write.line}")
            continue
        if write.construct == "local_definition_store":
            assert write.name is not None
            local_definition_stores.setdefault(write.name, f"{label}:{write.line}")
            continue
        if write.construct in {"module_escape", "own_module_escape"}:
            if escaped is None:
                continue
            spelling = write.module
            if write.construct == "own_module_escape":
                # Without its writer's source the value is any module's.
                if writer is None:
                    escaped = None
                else:
                    escaped.add(writer[1])
            elif spelling is None:
                escaped = None
            elif (target := resolve_module(spelling)) is not None:
                escaped.add(target)
            continue
        if write.construct == "code":
            code_rebinding = True
            continue
        if write.construct == "reflection":
            if write.module is None:
                reflected = None
            elif reflected is not None:
                target = resolve_module(write.module)
                if target is not None:
                    reflected.add(target)
            continue
        if write.construct == "import_binding":
            key = write.name if write.key_bound is None else write.key_bound
            members |= canonical_import_binding_write_mask(key)
            if write.name is not None:
                key_writers.append(
                    (
                        write.name,
                        ImportWriter(site, f"sys.modules[{write.name!r}] write"),
                    )
                )
            elif write.key_bound is not None:
                bound = write.key_bound
                bound_writers.append(
                    (
                        bound,
                        ImportWriter(
                            site,
                            f"sys.modules write of a key {bound.prefix!r}...{bound.suffix!r}",
                        ),
                    )
                )
            else:
                global_writers.append(
                    ImportWriter(site, "sys.modules write of an unbounded key")
                )
            continue
        written = python_canonical_member_writes(write.module, write.name)
        members |= written
        if written & int(
            PythonMember.SYS_MODULES
            | PythonMember.IMPORT_HOOKS
            | PythonMember.BUILTINS_IMPORT
        ):
            member_writer = ImportWriter(site, f"write of {write.module}.{write.name}")
            global_writers.append(member_writer)
            if written & int(PythonMember.BUILTINS_IMPORT):
                import_hook_writers.append(member_writer)
        if write.module is None:
            if write.name is None or any_module is None:
                any_module = None
            else:
                any_module.add(write.name)
            continue
        target = resolve_module(write.module)
        if target is None:
            # Not a local module: an attribute of some object, or a module
            # outside this graph's sources.
            continue
        names = by_source.setdefault(target, set())
        if write.name is None or names is None:
            by_source[target] = None
        else:
            names.add(write.name)
    return PythonGraphNamespaceWrites(
        MappingProxyType(
            {
                source: None if names is None else frozenset(names)
                for source, names in by_source.items()
            }
        ),
        None if any_module is None else frozenset(any_module),
        members,
        members if entry else NO_INVALID_MEMBERS,
        None if reflected is None else frozenset(reflected),
        code_rebinding,
        MappingProxyType(member_stores),
        None if escaped is None else frozenset(escaped),
        MappingProxyType(computed_member_writes),
        import_redirects(
            global_writers,
            key_writers,
            bound_writers,
            guarded,
            spec_writers,
            spec_member_stores,
            escaped_names,
            import_hook_writers,
        ),
        None if frame_locals is None else frame_locals[1],
        MappingProxyType(local_definition_stores),
    )
