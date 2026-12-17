"""Which code can rebind a module's globals outside its own statements (HF-226).

Molt's dynamic-execution policy (spec 0216) admits scoped mutation of a module
namespace and excludes unrestricted ``exec``/``eval``, arbitrary runtime
monkeypatching and unrestricted reflection. Under that contract a module's
globals change only through:

- the module's own statements, including deferred code that declares a name
  ``global`` and own-namespace item writes with literal keys;
- named writes from other modules: an attribute store, ``setattr`` or
  ``__dict__``/``vars`` item write on a module reference;
- the import system, which binds a package's submodules as its attributes.

The raw summary of that syntax is computed once per source, package and
support selection by the Rust compiler process (``molt-discovery``,
``namespace_summary.rs``; HF-938 Q1) and arrives with the source's syntax
facts (``molt.cli.syntax_facts``). This module owns its domain types, their
persisted codec and the binding-dependent refinement, which stays here until
the binding solve moves (HF-938 S). Design:
``docs/design/verified_namespace_premises.md``.
"""

from __future__ import annotations

from collections.abc import Iterable
from dataclasses import dataclass, field, replace
from typing import (
    TYPE_CHECKING,
    Any,
    Final,
    Literal,
    NamedTuple,
    TypeAlias,
    cast,
    get_args,
)

from molt.compiler_analysis.python_source_keys import (
    PythonSourceLocations,
    PythonSourceKey,
    _PythonAstDigestAdmission,
    decode_python_source_key,
)
from molt.compiler_analysis.python_string_facts import (
    PythonStringBound,
    decode_python_string_bound,
)

if TYPE_CHECKING:
    from molt.compiler_analysis.python_binding_facts import PythonBindingFacts
    from molt.compiler_analysis.python_imports import _SourceImportCacheWrite

# Persisted summaries carry this; bump it when the summary rows or their codec
# change. The Rust producer's fingerprint separately identifies the syntax it
# recognizes (``SyntaxFactsResponse.producer``).
SUMMARY_SCHEMA: Final = 26


PythonNamespaceWriteConstruct: TypeAlias = Literal[
    # ``module.name = value``, ``del module.name``, ``module.name += value``
    "attribute",
    # ``setattr``/``delattr`` or ``__setattr__``/``__delattr__`` on a module
    "setattr",
    # an item write on ``module.__dict__``, ``vars(module)`` or
    # ``sys.modules[...]``-reached namespaces
    "namespace",
    # a mutation of ``sys.modules``, ``sys.meta_path``, ``sys.path_hooks`` or
    # ``sys.path_importer_cache``: it changes what later imports bind
    "import_hooks",
    # A write or delete of one ``sys.modules`` entry (``module`` is
    # ``"sys.modules"``): ``name`` is the exact key, else ``key_bound`` bounds
    # it, else the key is unbounded. It redirects that row and its dotted
    # descendants (``python_import_redirects``).
    "import_binding",
    # An import under a handler that can swallow its failure (an ``except``
    # clause or a ``with`` body around it): ``module`` is the imported name,
    # else ``key_bound`` bounds it, else it is unbounded. A swallowed body
    # failure re-runs the body on the next import (static cells, C4).
    "guarded_import",
    # A read of a namespace mapping by identity, not a write: ``M.__dict__``,
    # ``vars(M)``, a ``sys.modules`` entry's ``__dict__``, a function's
    # ``__globals__`` or a frame's ``f_globals`` (``module`` None: any
    # module's), used other than by a literal dunder key. The mapping then
    # must hold every global, so the target keeps its dictionary namespace
    # (static module cells, call_anatomy.md 4.5a). ``name`` is always None.
    "reflection",
    # A read of a code object (``__code__``, ``f_code``, ``gi_code``,
    # ``cr_code``, ``ag_code``) used other than for ``co_*`` metadata.
    # ``FunctionType`` can run that code over another globals mapping, so
    # no function's global reads are its module's (call_anatomy.md 4.5a).
    # ``module`` and ``name`` are always None.
    "code",
    # A named attribute store or delete (``x.name = value``, a literal
    # ``setattr``/``delattr``) on a receiver that is not syntactically a module
    # reference. ``module`` is None. It writes a module only through a module
    # value that escaped (``module_escape``); the graph joins the two.
    "member_store",
    # The same on a receiver proven to hold a function or class object: a
    # function-local name whose every binding anywhere in the module is an
    # undecorated ``def``, a ``lambda`` assignment or a plain class statement
    # of that function (``wrapper.__doc__ = ...``). It is no module, so the
    # graph joins it with escaped module values only while a frame-locals
    # writer (``frame_locals``) could rebind that local. ``module`` is None.
    "local_definition_store",
    # The same with a computed name (``setattr(x, name, value)``,
    # ``x.__setattr__(name, value)``) on a receiver that is not a module
    # reference. ``module`` and ``name`` are None. Its spelling bound, if
    # present, says which attribute names may be written.
    "computed_member_store",
    # A use of a frame's ``f_locals`` (``frame.f_locals``, or the literal
    # name ``"f_locals"`` passed to a call such as ``getattr``) that may write
    # through it. From Python 3.13 (PEP 667) that value is a write-through
    # proxy of a running function's fast locals, so while one such use is
    # activated any callback may rebind a caller's local. An item store or
    # delete, a writing method, a return, a store, or a call argument that a
    # callee may write through is such a use; an item read, a read method,
    # membership, iteration or a whole-read builtin is not (``item_write``,
    # ``MappingFlow`` in ``namespace_summary.rs``, as for namespace mappings).
    # ``module`` and ``name`` are always None.
    "frame_locals",
    # A module value that escapes: a ``sys.modules[...]``/``sys.modules.get``,
    # ``importlib.import_module`` or import-name value that is stored,
    # returned, aliased past this function's reads, or passed to a call that
    # may keep it. ``module`` is its spelling, None for a computed key.
    "module_escape",
    # The same, for this module's own value (``sys.modules[__name__]``).
    # ``module`` and ``name`` are None; the graph owner names the source.
    "own_module_escape",
]


class ModuleBorrowRequirement(NamedTuple):
    call: PythonSourceKey
    position: int


class PythonNamePremises(NamedTuple):
    """The graph facts a name taken from a finite string set rests on (HF-1306).

    ``local``: the set reads a local binding, which a frame-locals writer can
    rebind. ``builtins``: the builtins the set calls, sorted; a write to one
    voids the set. When either fails the graph reads the row's name as
    computed (``python_namespace_graph``).
    """

    local: bool
    builtins: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class PythonNamespaceWrite:
    """One named write to another module's namespace.

    ``module`` is the receiver's dotted spelling made absolute: the import
    binding plus its attribute chain. It names a module only when a module of
    that name exists; a consumer resolves it against its own module topology.
    ``None`` means a namespace reached through ``sys.modules`` by a computed
    key. ``name`` is ``None`` when the written name is computed.
    """

    module: str | None
    name: str | None
    construct: PythonNamespaceWriteConstruct
    line: int
    source_owner: PythonSourceKey | None = None
    source_site: PythonSourceKey | None = None
    # Spelling bound for a computed import key or member name.
    key_bound: PythonStringBound | None = None
    # A ``guarded_import``'s modules whose bodies have completed whenever it
    # runs: the unconditional top-level imports of its module that precede the
    # top-level statement holding it. Its handler cannot swallow their failure.
    initialized: tuple[str, ...] = ()
    # Source expression supplying a computed cache key or member name.
    key_source: PythonSourceKey | None = None
    # All these uses must borrow for the module value to stay local.
    borrowed_if: tuple[ModuleBorrowRequirement, ...] = ()
    # A name taken from a finite string set: the premises the set rests on.
    name_premises: PythonNamePremises | None = None

    @property
    def needs_binding_refinement(self) -> bool:
        return bool(self.borrowed_if) or self.key_source is not None


def python_namespace_write_payload(
    write: PythonNamespaceWrite,
    locations: PythonSourceLocations = PythonSourceLocations(),
) -> list[object]:
    return [
        write.module,
        write.name,
        write.construct,
        locations.line(write.line),
        None if write.source_owner is None else list(locations.key(write.source_owner)),
        None if write.source_site is None else list(locations.key(write.source_site)),
        None if write.key_bound is None else write.key_bound.payload(),
        list(write.initialized),
        None if write.key_source is None else list(locations.key(write.key_source)),
        [[list(locations.key(call)), position] for call, position in write.borrowed_if],
        None
        if write.name_premises is None
        else [write.name_premises.local, list(write.name_premises.builtins)],
    ]


def decode_python_namespace_write(raw: object) -> PythonNamespaceWrite:
    if not isinstance(raw, list) or len(raw) != 11:
        raise ValueError("invalid foreign namespace write")
    (
        module,
        name,
        raw_construct,
        line,
        owner,
        site,
        bound,
        initialized,
        key_source,
        borrows,
        premises,
    ) = raw
    if type(raw_construct) is not str or raw_construct not in get_args(
        PythonNamespaceWriteConstruct
    ):
        raise ValueError("invalid foreign namespace write construct")
    construct = cast(PythonNamespaceWriteConstruct, raw_construct)
    if key_source is not None and (
        construct not in {"import_binding", "computed_member_store"}
        or construct == "import_binding"
        and site is None
        or name is not None
        or bound is not None
    ):
        raise ValueError("invalid namespace key source")
    if not isinstance(initialized, list) or not all(
        type(item) is str for item in initialized
    ):
        raise ValueError("invalid foreign namespace write")
    if initialized and construct != "guarded_import":
        raise ValueError("invalid initialized imports")
    if (
        module is not None
        and type(module) is not str
        or name is not None
        and type(name) is not str
        or type(line) is not int
        or line < 1
    ):
        raise ValueError("invalid foreign namespace write")
    source_owner = None if owner is None else decode_python_source_key(owner)
    key_bound = None if bound is None else decode_python_string_bound(bound)
    if construct == "import_binding" and (
        module != "sys.modules" or key_bound is not None and name is not None
    ):
        raise ValueError("invalid import binding write")
    if construct == "guarded_import" and (
        name is not None or key_bound is not None and module is not None
    ):
        raise ValueError("invalid guarded import")
    if key_bound is not None and construct not in {
        "import_binding",
        "guarded_import",
        "computed_member_store",
    }:
        raise ValueError("invalid namespace write name bound")
    if source_owner is not None and source_owner[-1] not in {
        "FunctionDef",
        "AsyncFunctionDef",
        "Lambda",
        "GeneratorExp",
        "TypeAlias",
    }:
        raise ValueError("invalid namespace write source owner")
    source_site = None if site is None else decode_python_source_key(site)
    if source_site is not None and construct != "import_binding":
        raise ValueError("invalid namespace cache write site")
    if construct == "reflection" and name is not None:
        raise ValueError("invalid namespace reflection")
    if construct == "code" and (module is not None or name is not None):
        raise ValueError("invalid code reflection")
    if construct in {"member_store", "local_definition_store"} and (
        module is not None or name is None
    ):
        raise ValueError("invalid member store")
    if construct == "computed_member_store" and (
        module is not None or name is not None
    ):
        raise ValueError("invalid computed member store")
    if construct == "frame_locals" and (module is not None or name is not None):
        raise ValueError("invalid frame locals read")
    if construct == "module_escape" and name is not None:
        raise ValueError("invalid module escape")
    if construct == "own_module_escape" and (module is not None or name is not None):
        raise ValueError("invalid own module escape")
    if (
        not isinstance(borrows, list)
        or borrows
        and construct
        not in {
            "module_escape",
            "own_module_escape",
            "namespace",
        }
    ):
        raise ValueError("invalid module borrow requirements")
    borrowed_if = []
    for operand in borrows:
        if (
            not isinstance(operand, list)
            or len(operand) != 2
            or type(operand[1]) is not int
            or operand[1] < 0
        ):
            raise ValueError("invalid module borrow operand")
        call = decode_python_source_key(operand[0])
        if call[-1] != "Call":
            raise ValueError("invalid module borrow call")
        borrowed_if.append(ModuleBorrowRequirement(call, operand[1]))
    if borrowed_if != sorted(set(borrowed_if)):
        raise ValueError("noncanonical module borrow requirements")
    if (
        construct == "namespace"
        and borrowed_if
        and (name is not None or len(borrowed_if) != 1 or borrowed_if[0].position != 0)
    ):
        raise ValueError("invalid namespace update receiver")
    return PythonNamespaceWrite(
        module,
        name,
        construct,
        line,
        source_owner,
        source_site,
        key_bound,
        tuple(cast(list[str], initialized)),
        None if key_source is None else decode_python_source_key(key_source),
        tuple(borrowed_if),
        _decode_name_premises(premises, construct, name),
    )


def _decode_name_premises(
    raw: object, construct: PythonNamespaceWriteConstruct, name: str | None
) -> PythonNamePremises | None:
    if raw is None:
        return None
    if (
        not isinstance(raw, list)
        or len(raw) != 2
        or type(raw[0]) is not bool
        or not isinstance(raw[1], list)
        or not all(type(item) is str for item in raw[1])
        or raw[1] != sorted(set(raw[1]))
        or name is None
        or construct not in _SET_NAMED_CONSTRUCTS
    ):
        raise ValueError("invalid namespace write name premises")
    return PythonNamePremises(raw[0], tuple(raw[1]))


# The rows a finite name set may name (``namespace_summary.rs``).
_SET_NAMED_CONSTRUCTS = frozenset(
    {"namespace", "member_store", "local_definition_store"}
)


@dataclass(frozen=True, slots=True)
class PythonNamespaceSummary:
    """Writes this module's code performs on module namespaces.

    ``own_names`` lists the globals the module's deferred code may rebind,
    including deferred item writes. ``None`` means a write may target
    any global in this module. ``own_reflection_line`` records its first site.
    ``foreign_writes`` lists named writes to other
    modules' namespaces in source order, one row per distinct write, and the
    ``reflection`` rows that reach a namespace mapping by identity.
    ``own_namespace_line`` is the first line whose code reaches this module's
    own mapping (``globals()``, a module-scope ``vars()``/``locals()``, or
    ``exec``/``eval`` on its globals) by any use, read or write; 0 for none.
    """

    own_names: frozenset[str] | None
    foreign_writes: tuple[PythonNamespaceWrite, ...]
    own_reflection_line: int = 0
    own_namespace_line: int = 0
    _refinements: dict[PythonSourceKey, tuple[PythonNamespaceWrite, ...]] = field(
        init=False, repr=False, compare=False
    )

    def __post_init__(self) -> None:
        rows: dict[PythonSourceKey, list[PythonNamespaceWrite]] = {}
        for write in self.foreign_writes:
            if write.source_owner is not None and write.needs_binding_refinement:
                rows.setdefault(write.source_owner, []).append(write)
        object.__setattr__(
            self,
            "_refinements",
            {owner: tuple(writes) for owner, writes in rows.items()},
        )

    def refinement_writes(
        self, owner: PythonSourceKey
    ) -> tuple[PythonNamespaceWrite, ...]:
        return self._refinements.get(owner, ())


@dataclass(frozen=True, slots=True)
class PythonOwnNamespaceWrites:
    """The globals a module's own deferred code may rebind
    (``PythonNamespaceSummary.own_names``): ``names`` is None when the code
    may write an unknown global. It does not depend on the package.

    ``deletes`` holds the ``(line, col, end_line, end_col)`` of each
    module-scope ``globals().pop(k, d)`` statement the program proves reaches
    no mapping (``ProgramLoweringModule.own_namespace_deletes``, HF-1189).
    The initializer lowers each one to a delete of ``k`` if bound."""

    names: frozenset[str] | None
    deletes: frozenset[tuple[int, int, int, int]] = frozenset()

    @classmethod
    def of(cls, summary: PythonNamespaceSummary) -> PythonOwnNamespaceWrites:
        return cls(summary.own_names)

    @staticmethod
    def payload_of(
        writes: PythonOwnNamespaceWrites | None,
    ) -> dict[str, list[Any] | None] | None:
        """The exact JSON form for worker payloads and lowering identities."""
        if writes is None:
            return None
        return {
            "names": None if writes.names is None else sorted(writes.names),
            "deletes": [list(site) for site in sorted(writes.deletes)],
        }

    @classmethod
    def decode(cls, raw: object) -> PythonOwnNamespaceWrites | None:
        if raw is None:
            return None
        if not isinstance(raw, dict) or set(raw) != {"names", "deletes"}:
            raise ValueError("invalid own namespace writes")
        deletes = raw["deletes"]
        if not isinstance(deletes, list) or not all(
            isinstance(site, list)
            and len(site) == 4
            and all(type(part) is int for part in site)
            for site in deletes
        ):
            raise ValueError("invalid own namespace deletes")
        sites = frozenset((site[0], site[1], site[2], site[3]) for site in deletes)
        names = raw["names"]
        if names is None:
            return cls(None, sites)
        if not isinstance(names, list) or not all(type(name) is str for name in names):
            raise ValueError("invalid own namespace write names")
        return cls(frozenset(names), sites)


def admitted_own_namespace_writes(
    admission: _PythonAstDigestAdmission | None, *, target_python: tuple[int, int]
) -> PythonOwnNamespaceWrites:
    """The own writes of the summary seeded into ``admission`` for the target,
    under any package (the own part never depends on it)."""
    if admission is not None:
        for (version, _package), summary in admission.namespace_summaries.items():
            if version == target_python:
                return PythonOwnNamespaceWrites.of(summary)
    raise LookupError(
        "a closed foreign write set needs the module's own namespace writes:"
        " pass them on the policy or seed the admission's summary"
    )


def admitted_namespace_summary(
    admission: _PythonAstDigestAdmission,
    *,
    target_python: tuple[int, int],
    package: str | None,
) -> PythonNamespaceSummary:
    """The raw summary seeded into a scan generation's AST admission.

    The Rust producer computes it from the source text
    (``SyntaxFactsTable.namespace_summary``); the scan that owns ``admission``
    seeds it before analysis. A missing seed is a defect in that scan's
    custody, never a reason to recompute.
    """
    summary = admission.namespace_summaries.get((target_python, package))
    if summary is None:
        raise LookupError(
            "the namespace summary of this source was not seeded from its syntax"
            f" facts (target {target_python}, package {package!r})"
        )
    return summary


def _source_order(
    write: PythonNamespaceWrite,
) -> tuple[
    int,
    str,
    str,
    str,
    PythonSourceKey,
    PythonSourceKey,
    PythonSourceKey,
    tuple[str, str, int],
    tuple[ModuleBorrowRequirement, ...],
]:
    absent: PythonSourceKey = (-1, -1, -1, -1, "")
    bound = write.key_bound
    return (
        write.line,
        write.module or "",
        write.name or "",
        write.construct,
        write.source_owner or absent,
        write.source_site or absent,
        write.key_source or absent,
        ("", "", -1) if bound is None else (bound.prefix, bound.suffix, bound.minimum),
        write.borrowed_if,
    )


def python_package_name(module: str, *, is_package: bool) -> str:
    """The ``__package__`` a module of this identity executes with."""

    return module if is_package else module.rpartition(".")[0]


def refine_namespace_writes(
    summary: PythonNamespaceSummary,
    cache_writes: Iterable[_SourceImportCacheWrite],
    bindings: PythonBindingFacts | None = None,
    *,
    initializer_only: bool = False,
) -> PythonNamespaceSummary:
    """Apply typed cache keys and borrowed operands at their captured sites.

    Raw syntax remains policy-independent. A missing, uncertain or differently
    captured operation cannot narrow its write; same-line operations never
    share a source-site identity. All alternatives of one operation join. A
    key's own value fact is valid independently of the import-cache receiver.
    """
    keys_by_site = {}
    for site, keys, *_origins in cache_writes:
        if site not in keys_by_site:
            keys_by_site[site] = keys
        else:
            previous = keys_by_site[site]
            keys_by_site[site] = (
                None
                if previous is None or keys is None
                else tuple(sorted(set(previous) | set(keys)))
            )
    rows = []
    escapes: dict[
        tuple[str | None, PythonNamespaceWriteConstruct, PythonSourceKey | None],
        PythonNamespaceWrite,
    ] = {}
    computed_stores: dict[
        tuple[PythonSourceKey | None, PythonStringBound | None], PythonNamespaceWrite
    ] = {}
    for write in summary.foreign_writes:
        if (
            initializer_only
            and write.source_owner is not None
            and write.needs_binding_refinement
        ):
            rows.append(write)
            continue
        if (
            bindings is not None
            and write.borrowed_if
            and all(
                bindings.module_operand_is_borrowed(*operand)
                for operand in write.borrowed_if
            )
        ):
            continue
        if write.construct in {"module_escape", "own_module_escape"}:
            key = (write.module, write.construct, write.source_owner)
            # Raw rows are already in source order. Only the first surviving
            # escape of this value class is needed by graph publication.
            if key not in escapes:
                escapes[key] = replace(write, borrowed_if=())
            continue
        keys = keys_by_site.get(write.source_site)
        if write.construct == "import_binding" and keys is not None:
            rows.extend(
                replace(write, name=key, key_bound=None, key_source=None)
                for key in keys
            )
            continue
        if bindings is not None and write.key_source is not None:
            fact = bindings.expression_fact_at(write.key_source)
            key = fact.static_value if fact is not None else None
            if isinstance(key, PythonStringBound):
                write = replace(write, key_bound=key, key_source=None)
            elif isinstance(key, str):
                write = replace(
                    write,
                    name=key,
                    construct="member_store"
                    if write.construct == "computed_member_store"
                    else write.construct,
                    key_source=None,
                )
            else:
                write = replace(write, key_source=None)
        if write.construct == "computed_member_store":
            # The evaluated spelling is the graph input. Discard the
            # source-scoped query coordinate once its answer is consumed.
            computed_stores.setdefault(
                (write.source_owner, write.key_bound), replace(write, key_source=None)
            )
            continue
        rows.append(replace(write, borrowed_if=()) if write.borrowed_if else write)
    rows.extend(escapes.values())
    rows.extend(computed_stores.values())
    refined = tuple(sorted(set(rows), key=_source_order))
    return (
        summary
        if refined == summary.foreign_writes
        else replace(summary, foreign_writes=refined)
    )
