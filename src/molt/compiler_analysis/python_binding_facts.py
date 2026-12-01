"""Dense immutable facts for source-ordered Python binding analysis.

The representation is intentionally raw-mask based, matching
``python_effects_generated``: joins are integer ORs and facts are cheap to copy,
hash, and share across compiler consumers.
"""

from __future__ import annotations

from molt.compiler_analysis.python_function_kind import FunctionKind

import ast
from bisect import bisect_left
from dataclasses import dataclass, field, fields, replace
from enum import Enum, IntFlag, StrEnum, auto
from operator import attrgetter
from threading import Lock
from types import MappingProxyType
from collections.abc import Callable, Iterator, Sequence
from typing import TYPE_CHECKING, Final, Literal, Mapping, NamedTuple, TypeAlias

from molt.compiler_analysis.literal_identity import literal_identity_key
from molt.compiler_analysis.python_identity_catalog_generated import (
    BUILTIN_NAMES_BY_IDENTITY,
    BUILTIN_SHAPE_NAMES_BY_IDENTITY,
    IdentityMask,
    PythonIdentity,
)
from molt.compiler_analysis.python_value_identity import (
    SOURCE_CALLABLE_IDENTITIES,
    identity_fact_is_exact,
    identity_fact_may_be,
)
from molt.compiler_analysis.python_effects_generated import EffectMask
from molt.compiler_analysis.python_source_keys import (
    PythonSourceKey,
    PythonSourceProjection,
    python_node_source_key,
)
from molt.compiler_analysis.python_identity_catalog_generated import (
    PythonElementProtocol,
)
from molt.compiler_analysis.python_string_facts import PythonStringBound
from molt.compiler_analysis.static_truth import (
    DeferredExecution,
    StaticExpressionResult,
    UNKNOWN_EXPRESSION_RESULT,
    iterable_element_result,
    join_static_expression_results,
)

if TYPE_CHECKING:
    from molt.compiler_analysis.python_imports import ModuleImportFlow


PythonImportCallKind: TypeAlias = Literal["import_module", "dunder_import"]


@dataclass(frozen=True, slots=True)
class PythonParameterRef:
    name: str


@dataclass(frozen=True, slots=True)
class PythonStringAlternatives:
    """Finite alternatives for one string value, not a sequence value."""

    values: frozenset[str]


@dataclass(frozen=True, slots=True)
class PythonStringWitnesses:
    """Known spellings on some normal paths, with other values possible."""

    values: frozenset[str]


PythonStringValue: TypeAlias = str | PythonStringAlternatives


PythonStaticValue: TypeAlias = (
    PythonStringValue
    | PythonStringBound
    | PythonStringWitnesses
    | int
    | tuple[str, ...]
    | PythonParameterRef
    | None
)


def finite_python_strings(value: PythonStaticValue) -> tuple[str, ...] | None:
    """Spellings proved by the value transfer, in canonical order."""
    if type(value) is str:
        return (value,)
    if isinstance(value, PythonStringAlternatives):
        return tuple(sorted(value.values))
    return None


def join_python_static_values(
    left: PythonStaticValue,
    right: PythonStaticValue,
    *,
    retain_string_witnesses: bool = False,
) -> PythonStaticValue:
    if retain_string_witnesses and (
        isinstance(left, PythonStringWitnesses)
        or isinstance(right, PythonStringWitnesses)
        or isinstance(left, (str, PythonStringAlternatives))
        != isinstance(right, (str, PythonStringAlternatives))
    ):
        values = set()
        for operand in (left, right):
            if type(operand) is str:
                values.add(operand)
            elif isinstance(operand, (PythonStringAlternatives, PythonStringWitnesses)):
                values.update(operand.values)
        return (
            PythonStringWitnesses(frozenset(values)) if 0 < len(values) <= 8 else None
        )
    """Retain small finite string sets at control-flow joins."""
    if left is None or right is None:
        return None
    if same_python_static_value(left, right):
        return left
    if not isinstance(left, (str, PythonStringAlternatives)) or not isinstance(
        right, (str, PythonStringAlternatives)
    ):
        return None
    left_values = left.values if isinstance(left, PythonStringAlternatives) else {left}
    right_values = (
        right.values if isinstance(right, PythonStringAlternatives) else {right}
    )
    values = left_values | right_values
    return PythonStringAlternatives(frozenset(values)) if len(values) <= 8 else None


def python_static_value_key(value: PythonStaticValue) -> tuple[object, ...]:
    """Exact identity of a static fact; never Python's bool/int equality.

    Symbolic facts belong to this authority. Literal facts delegate to the
    compiler's shared literal identity, including recursively typed tuples.
    """
    if isinstance(value, PythonParameterRef):
        return ("parameter", value.name)
    if isinstance(value, PythonStringAlternatives):
        return ("string-alternatives", value.values)
    if isinstance(value, PythonStringWitnesses):
        return ("string-witnesses", value.values)
    if isinstance(value, PythonStringBound):
        return ("string-bound", value)
    key = literal_identity_key(value)
    if key is None:
        raise TypeError("static binding values require immutable literal facts")
    return ("literal", key)


def same_python_static_value(left: PythonStaticValue, right: PythonStaticValue) -> bool:
    return left is right or python_static_value_key(left) == python_static_value_key(
        right
    )


class PythonFunctionResult(NamedTuple):
    """Call completion and yielded values have distinct protocol consumers."""

    owner: PythonSourceKey
    returned: frozenset[PythonSourceKey]
    returned_exposed: frozenset[PythonSourceKey]
    yielded: frozenset[PythonSourceKey]
    yielded_exposed: frozenset[PythonSourceKey]
    returns_calls_only: bool = False


class PythonActivationPartition(NamedTuple):
    """Argument classes aligned with one declaration's positional parameters."""

    owner: PythonSourceKey
    classes: tuple[frozenset[str] | None, ...]


PythonSourceArgument: TypeAlias = tuple[
    int | str | None, frozenset[PythonSourceKey], frozenset[PythonSourceKey]
]


class PythonSourceCallDispatch(StrEnum):
    """Bounded call proofs from one binding-analysis context."""

    OPEN = "open"
    SOURCE_FUNCTION = "source_function"
    ITEMGETTER_INTEGER_KEYS = "itemgetter_integer_keys"
    TUPLE_LITERAL_RECEIVER = "tuple_literal_receiver"


class ResolvedInitializer(NamedTuple):
    """A class statement whose initializer only resolved constructions enter
    (``PythonSourceDemands.resolved_initializers``)."""

    initializer: PythonSourceKey
    owner: PythonSourceKey
    # Every call whose candidates contain the class, all in its module.
    sites: tuple[PythonSourceKey, ...]


class PythonSourceCall(NamedTuple):
    """Source call value transfer, with argument facts already bound by analysis."""

    owner: PythonSourceKey
    callees: frozenset[PythonSourceKey]
    intrinsic_result: IdentityMask
    arguments: tuple[PythonSourceArgument, ...]
    argument_strings: tuple[str | None, ...] = ()
    bound_update_keys: tuple[str, ...] | None = None
    unbound_update_keys: tuple[str, ...] | None = None
    dispatch: PythonSourceCallDispatch = PythonSourceCallDispatch.OPEN
    frame: PythonSourceKey | None = None

    def has_valid_source_form(self) -> bool:
        if self.owner[-1] == "Call":
            if self.frame is not None and self.frame[-1] not in {
                "FunctionDef",
                "AsyncFunctionDef",
                "Lambda",
            }:
                return False
            if self.dispatch is PythonSourceCallDispatch.SOURCE_FUNCTION:
                return bool(self.callees) and not self.arguments
            if self.dispatch is PythonSourceCallDispatch.ITEMGETTER_INTEGER_KEYS:
                return bool(self.arguments) and all(
                    name == index for index, (name, _, _) in enumerate(self.arguments)
                )
            if self.dispatch is PythonSourceCallDispatch.TUPLE_LITERAL_RECEIVER:
                return len(self.arguments) == 1 and self.arguments[0][0] == 0
            return True
        return (
            self.owner[-1] == PythonSourceProjection.DECORATOR_APPLY
            and bool(self.callees)
            and self.intrinsic_result == 0
            and len(self.arguments) == 1
            and self.arguments[0][0] == 0
            and self.argument_strings == (None,)
            and self.bound_update_keys is None
            and self.unbound_update_keys is None
            and self.dispatch is PythonSourceCallDispatch.OPEN
            and self.frame is None
        )

    def join(self, prior: PythonSourceCall) -> PythonSourceCall:
        if self.frame != prior.frame:
            raise ValueError("source call changed lexical frame")
        return self._replace(
            callees=self.callees | prior.callees,
            intrinsic_result=self.intrinsic_result | prior.intrinsic_result,
            dispatch=(
                self.dispatch
                if self.dispatch is prior.dispatch
                else PythonSourceCallDispatch.OPEN
            ),
            arguments=tuple(
                (name, origins | earlier[1], exposed | earlier[2])
                for (name, origins, exposed), earlier in zip(
                    self.arguments, prior.arguments, strict=True
                )
            ),
            argument_strings=tuple(
                name if name == earlier else None
                for name, earlier in zip(
                    self.argument_strings, prior.argument_strings, strict=True
                )
            ),
            bound_update_keys=(
                self.bound_update_keys
                if self.bound_update_keys == prior.bound_update_keys
                else None
            ),
            unbound_update_keys=(
                self.unbound_update_keys
                if self.unbound_update_keys == prior.unbound_update_keys
                else None
            ),
        )


class PythonNativeInitializerSource(NamedTuple):
    """A native plan's receiver, captured values and retained function metadata."""

    owner: PythonSourceKey
    receiver: frozenset[PythonSourceKey]
    captures: frozenset[PythonSourceKey]
    attributes: tuple[tuple[str, frozenset[PythonSourceKey]], ...]
    parameters: tuple[str, ...] | None = None
    capture_values: (
        tuple[tuple[frozenset[PythonSourceKey], frozenset[PythonSourceKey]], ...] | None
    ) = None
    stores: (
        tuple[tuple[str | None, int | None, int | None, int | None, bool | None], ...]
        | None
    ) = None
    post_inputs: tuple[tuple[str | None, int | None], ...] | None = None


class PythonSourceClass(NamedTuple):
    owner: PythonSourceKey
    plain_metaclass: bool
    plain_attributes: tuple[str, ...]
    metaclass_origins: frozenset[PythonSourceKey] = frozenset()


class PythonSourceCallableDeclaration(NamedTuple):
    """Callable shape available when its definition executes."""

    owner: PythonSourceKey
    kind: FunctionKind
    positional: tuple[PythonSourceKey, ...] = ()
    vararg: PythonSourceKey | None = None
    keywords: tuple[tuple[str, PythonSourceKey], ...] = ()
    kwarg: PythonSourceKey | None = None
    required: frozenset[PythonSourceKey] = frozenset()


class PythonClassPreparation(StrEnum):
    PYTHON = "python"
    MOLT_NATIVE = "molt_native"


class PythonSourceElement(NamedTuple):
    owner: PythonSourceKey
    protocol: PythonElementProtocol
    origins: frozenset[PythonSourceKey]
    key: str | None = None


@dataclass(frozen=True, slots=True)
class PythonIterationFact:
    """Executed iterator boundary and conservative yielded-value provenance."""

    effects: EffectMask
    element_strings: PythonStringAlternatives | None = None
    element_result: StaticExpressionResult = UNKNOWN_EXPRESSION_RESULT
    empty: bool = False
    mutable: bool = True
    release_effects: EffectMask = 0
    deferred_execution: frozenset[DeferredExecution] = frozenset()
    module_metadata_effects: EffectMask = 0

    @classmethod
    def from_result(
        cls,
        result: StaticExpressionResult,
        effects: EffectMask,
        release_effects: EffectMask = 0,
        *,
        asynchronous: bool = False,
    ) -> PythonIterationFact:
        # Effects are supplied by the existing iterable protocol authority.
        # Contents of an aliased mutable container are not stable value facts.
        eligible = result.kind in {"tuple", "frozenset"} or result.fresh_container
        pending = list(result.items or ())
        expanded_seen: set[int] = set()
        strings: set[str] = set()
        contents_known = eligible and result.items is not None
        strings_known = contents_known
        while pending and contents_known:
            item = pending.pop()
            if item.expanded:
                identity = id(item.result)
                if identity in expanded_seen:
                    continue
                expanded_seen.add(identity)
                if item.result.items is None:
                    contents_known = False
                else:
                    pending.extend(item.result.items)
            else:
                if item.result.kind == "str" and item.result.value_known:
                    strings.add(str(item.result.value))
                else:
                    strings_known = False
        element_result = iterable_element_result(result)
        if element_result is None:
            # An owner is not its yielded item. Only possible namespace access
            # crosses the fallback; a wholly unknown projection is canonical.
            element_result = (
                StaticExpressionResult(exposes_module_globals=True)
                if result.exposes_module_globals
                else UNKNOWN_EXPRESSION_RESULT
            )
        elif element_result == UNKNOWN_EXPRESSION_RESULT:
            element_result = UNKNOWN_EXPRESSION_RESULT
        return cls(
            effects=effects,
            element_strings=PythonStringAlternatives(frozenset(strings))
            if contents_known and strings_known
            else None,
            element_result=element_result,
            empty=effects == 0 and result.truth is False,
            mutable=result.kind
            not in {
                "str",
                "bytes",
                "bytearray",
                "tuple",
                "frozenset",
                "range",
                "file_text",
                "file_bytes",
            },
            release_effects=release_effects,
            deferred_execution=frozenset(
                DeferredExecution(
                    source, "async_iterate" if asynchronous else "iterate"
                )
                for source in result.source_origins
            )
            | frozenset(
                DeferredExecution(
                    ref.source,
                    "escape"
                    if ref.source[-1] == "Module"
                    else "async_iterate"
                    if asynchronous
                    else "iterate",
                )
                for ref in result.deferred
                if ref.phase in {"resume", "escape"}
            ),
        )

    def merge(self, other: PythonIterationFact) -> PythonIterationFact:
        left, right = self.element_strings, other.element_strings
        return PythonIterationFact(
            effects=self.effects | other.effects,
            element_strings=(
                PythonStringAlternatives(left.values | right.values)
                if left is not None and right is not None
                else None
            ),
            element_result=join_static_expression_results(
                (self.element_result, other.element_result)
            ),
            empty=self.empty and other.empty,
            mutable=self.mutable or other.mutable,
            release_effects=self.release_effects | other.release_effects,
            deferred_execution=self.deferred_execution | other.deferred_execution,
            module_metadata_effects=(
                self.module_metadata_effects | other.module_metadata_effects
            ),
        )


def current_globals_dict_is_exact(
    identities: IdentityMask, result: StaticExpressionResult
) -> bool:
    """Shared namespace mutation and strict metadata admission predicate."""
    return identities == int(PythonIdentity.CURRENT_GLOBALS) and result.kind == "dict"


def globals_mutation_call_identity(
    node: ast.Call, identities: IdentityMask
) -> PythonIdentity | None:
    """Admit fixed arguments to a possible canonical namespace dict method.

    The returned alternative is not an exact receiver or callable proof.
    Execution transfer separately requires exact identity; discovery retains
    this alternative beside the unknown callable/receiver obligation.
    """
    if node.keywords or any(isinstance(arg, ast.Starred) for arg in node.args):
        return None
    for identity, arity in (
        (PythonIdentity.GLOBALS_SETITEM, 2),
        (PythonIdentity.GLOBALS_DELITEM, 1),
    ):
        if identities & int(identity) and len(node.args) == arity:
            return identity
    return None


PythonNameLookup: TypeAlias = Literal[
    "none", "lexical", "global", "class_lexical", "class_global"
]


MODULE_IMPORT_METADATA_NAMES: Final = frozenset(
    {"__package__", "__spec__", "__name__", "__path__"}
)


@dataclass(frozen=True, slots=True)
class PythonModuleMetadataProof:
    """Binding storage custody shared by reads, import calls and statements."""

    activation_namespace_stable: bool = False
    clean_names: frozenset[str] = frozenset()
    pristine_names: frozenset[str] = frozenset()

    @property
    def callback_clean(self) -> bool:
        return self.clean_names == MODULE_IMPORT_METADATA_NAMES

    @property
    def admits_current_namespace(self) -> bool:
        return self.activation_namespace_stable and self.callback_clean

    def admits_loader_borrow(self, name: str) -> bool:
        return (
            self.activation_namespace_stable
            and name in self.clean_names
            and name in self.pristine_names
        )

    def intersect(self, other: PythonModuleMetadataProof) -> PythonModuleMetadataProof:
        if self is other:
            return self
        return PythonModuleMetadataProof(
            self.activation_namespace_stable and other.activation_namespace_stable,
            self.clean_names & other.clean_names,
            self.pristine_names & other.pristine_names,
        )


NO_MODULE_METADATA_PROOF = PythonModuleMetadataProof()


@dataclass(frozen=True, slots=True)
class PythonExpressionFact:
    """Expression identity plus source-point name storage/specialization facts.

    Invalidation removes value/specialization facts, not storage ownership;
    class_namespace_lookup retains the source scope's mapping precedence. Bound
    lexical names shadow builtins even when their current value is unbound.
    Neither property may be inferred from OTHER, which also describes pristine
    builtin names not enumerated in the capability identity vocabulary.
    """

    node: PythonSourceKey
    scope_id: int
    effects: EffectMask
    static_value: PythonStaticValue = field(default=None, compare=False)
    _static_identity: tuple[object, ...] = field(init=False, repr=False)
    binding_invalidated: bool = False
    binding_is_bound: bool = False
    # Executing this expression may observe the namespace even if its result
    # does not expose the globals mapping (for example, a captured callable).
    module_namespace_observable: bool = False
    result: StaticExpressionResult = UNKNOWN_EXPRESSION_RESULT
    truth_effects: EffectMask = 0
    name_lookup: PythonNameLookup = "none"
    binding_capture_required: bool = False
    # Binding-flow proof at this read, independent of lexical import state.
    module_metadata: PythonModuleMetadataProof = NO_MODULE_METADATA_PROOF
    deferred_execution: frozenset[DeferredExecution] = frozenset()
    module_metadata_effects: EffectMask = 0
    # Nonzero for a builtin-name read in an activation scope whose module never
    # binds the name: the read's bit in the builtin binding guard mask (HF-79).
    # It authorizes a guarded specialization, never an unguarded one.
    builtin_guard_bit: int = 0
    # The read may select a name that a star import binds. The flow also
    # publishes that as the read's own source origin, the key a canonical
    # import callable's read carries as provenance (HF-776).
    star_export_lookup: bool = False

    def __post_init__(self) -> None:
        object.__setattr__(
            self, "_static_identity", python_static_value_key(self.static_value)
        )

    @property
    def identities(self) -> IdentityMask:
        return self.result.identities

    @property
    def exposes_module_globals(self) -> bool:
        """This value can publish the globals mapping, directly or in contents."""
        return self.result.exposes_module_globals

    @property
    def class_namespace_lookup(self) -> bool:
        return self.name_lookup in {"class_lexical", "class_global"}

    @property
    def binding_global_lookup(self) -> bool:
        return self.name_lookup == "global"

    def exact_builtin_name(self) -> str | None:
        """The builtin this global read selects on every execution, if proved.

        Exactness is the flow's closed-world value identity: no writer in the
        graph can bind the name in this namespace or replace the builtins
        member before this read. An invalidated read proves nothing, and
        neither does a read that a source value can reach: a star import
        publishes its exports as source origins of later global reads, not
        as identity bits (``tests/differential/basic/builtin_binding_guards_star.py``).
        A class body's read that misses the class mapping is a global read
        too: the flow gives it a builtin identity only when the mapping cannot
        run code (no ``__prepare__`` result or reflection can bind the name)
        and the class-local binding is unbound (HF-776).

        A read of a canonical import callable (``__import__``) is its own
        source origin: positive provenance for import discovery, not another
        value. That one origin keeps the proof; a star lookup does not.

        A lexical read (a local or a closure cell) proves the same builtin
        when the flow's identity for it is exactly one builtin: the binding
        was stored from a proven builtin read and nothing invalidated it, as
        in ``call_dir = dir`` (closed world, call_anatomy.md 4.5a). Star
        exports never reach a local as identity bits, so a lexical read with
        source origins proves nothing unless they are an import callable's
        own provenance.
        """
        if (
            self.binding_invalidated
            or self.star_export_lookup
            or self.name_lookup not in {"global", "class_global", "lexical"}
        ):
            return None
        origins = self.result.source_origins
        if self.name_lookup == "lexical":
            if origins and not self.identities & SOURCE_CALLABLE_IDENTITIES:
                return None
        elif origins and not (
            self.identities & SOURCE_CALLABLE_IDENTITIES and origins == {self.node}
        ):
            return None
        return BUILTIN_NAMES_BY_IDENTITY.get(self.identities)


_LOOP_FIXPOINT_STEPS: Final = 8


class PythonCompletion(IntFlag):
    """Mutually routed statement successors; NONE is analyzed divergence."""

    NONE = 0
    NORMAL = 1 << 0
    RETURN = 1 << 1
    RAISE = 1 << 2
    BREAK = 1 << 3
    CONTINUE = 1 << 4


class EscapingException(Enum):
    # This exit bypasses every state-consuming continuation in the region.
    PRESENT = auto()


@dataclass(frozen=True, slots=True)
class PythonCompletionFlow[T]:
    """One abstract state per completion, shared by binding and import flow.

    An exceptional exit may retain only its presence after leaving the
    region where handlers or cleanup can consume its state. Other successors
    carry a state whenever reachable.
    """

    normal: T | None = None
    returned: T | None = None
    raised: T | EscapingException | None = None
    broken: T | None = None
    continued: T | None = None
    effects: EffectMask = 0

    def exception_state(self) -> T | None:
        raised = self.raised
        if raised is EscapingException.PRESENT:
            raise ValueError("exception continuation requires its incoming state")
        return raised

    def discard_exception_state(self) -> PythonCompletionFlow[T]:
        raised = self.raised
        if raised is None or raised is EscapingException.PRESENT:
            return self
        return replace(self, raised=EscapingException.PRESENT)

    def successors(self) -> tuple[tuple[PythonCompletion, T], ...]:
        return tuple(
            (kind, state)
            for kind, state in (
                (PythonCompletion.NORMAL, self.normal),
                (PythonCompletion.RETURN, self.returned),
                (PythonCompletion.RAISE, self.exception_state()),
                (PythonCompletion.BREAK, self.broken),
                (PythonCompletion.CONTINUE, self.continued),
            )
            if state is not None
        )

    @property
    def completions(self) -> PythonCompletion:
        result = PythonCompletion.NONE
        if self.normal is not None:
            result |= PythonCompletion.NORMAL
        if self.returned is not None:
            result |= PythonCompletion.RETURN
        if self.raised is not None:
            result |= PythonCompletion.RAISE
        if self.broken is not None:
            result |= PythonCompletion.BREAK
        if self.continued is not None:
            result |= PythonCompletion.CONTINUE
        return result

    @classmethod
    def single(
        cls, kind: PythonCompletion, state: T, *, effects: EffectMask = 0
    ) -> PythonCompletionFlow[T]:
        if kind not in (
            PythonCompletion.NORMAL,
            PythonCompletion.RETURN,
            PythonCompletion.RAISE,
            PythonCompletion.BREAK,
            PythonCompletion.CONTINUE,
        ):
            raise ValueError("a flow successor requires one completion kind")
        return cls(
            normal=state if kind == PythonCompletion.NORMAL else None,
            returned=state if kind == PythonCompletion.RETURN else None,
            raised=state if kind == PythonCompletion.RAISE else None,
            broken=state if kind == PythonCompletion.BREAK else None,
            continued=state if kind == PythonCompletion.CONTINUE else None,
            effects=effects,
        )

    def merge(
        self, other: PythonCompletionFlow[T], *, join_states: Callable[[T, T], T]
    ) -> PythonCompletionFlow[T]:
        def join(left: T | None, right: T | None) -> T | None:
            if left is None:
                return right
            if right is None:
                return left
            return join_states(left, right)

        return PythonCompletionFlow(
            normal=join(self.normal, other.normal),
            returned=join(self.returned, other.returned),
            raised=(
                EscapingException.PRESENT
                if self.raised is EscapingException.PRESENT
                or other.raised is EscapingException.PRESENT
                else join(self.raised, other.raised)
            ),
            broken=join(self.broken, other.broken),
            continued=join(self.continued, other.continued),
            effects=self.effects | other.effects,
        )

    def without_normal(self) -> PythonCompletionFlow[T]:
        return PythonCompletionFlow(
            returned=self.returned,
            raised=self.raised,
            broken=self.broken,
            continued=self.continued,
            effects=self.effects,
        )

    def sequence(
        self,
        execute: Callable[[T], PythonCompletionFlow[T]],
        *,
        join_states: Callable[[T, T], T],
    ) -> PythonCompletionFlow[T]:
        if self.normal is None:
            return self
        return self.without_normal().merge(
            execute(self.normal), join_states=join_states
        )

    def map_states[U](self, transform: Callable[[T], U]) -> PythonCompletionFlow[U]:
        raised = self.raised
        return PythonCompletionFlow(
            normal=None if self.normal is None else transform(self.normal),
            returned=None if self.returned is None else transform(self.returned),
            raised=(
                raised
                if raised is None or raised is EscapingException.PRESENT
                else transform(raised)
            ),
            broken=None if self.broken is None else transform(self.broken),
            continued=None if self.continued is None else transform(self.continued),
            effects=self.effects,
        )

    def _unwind(
        self,
        execute: Callable[[T], PythonCompletionFlow[T]],
        *,
        join_states: Callable[[T, T], T],
        suppress_exceptions: bool,
    ) -> PythonCompletionFlow[T]:
        result: PythonCompletionFlow[T] = PythonCompletionFlow(effects=self.effects)
        for incoming, state in self.successors():
            final = execute(state)
            result = result.merge(final.without_normal(), join_states=join_states)
            if final.normal is not None:
                result = result.merge(
                    PythonCompletionFlow.single(incoming, final.normal),
                    join_states=join_states,
                )
                if suppress_exceptions and incoming == PythonCompletion.RAISE:
                    result = result.merge(
                        PythonCompletionFlow(normal=final.normal),
                        join_states=join_states,
                    )
        return result

    def apply_finally(
        self,
        execute: Callable[[T], PythonCompletionFlow[T]],
        *,
        join_states: Callable[[T, T], T],
    ) -> PythonCompletionFlow[T]:
        return self._unwind(execute, join_states=join_states, suppress_exceptions=False)

    def unwind_context(
        self,
        execute_exit: Callable[[T], PythonCompletionFlow[T]],
        *,
        join_states: Callable[[T, T], T],
    ) -> PythonCompletionFlow[T]:
        """Only a pending exception can become normal through __exit__."""
        return self._unwind(
            execute_exit, join_states=join_states, suppress_exceptions=True
        )

    @classmethod
    def loop(
        cls,
        entry: T,
        advance: Callable[[T], tuple[T | None, PythonCompletionFlow[T]]],
        execute_else: Callable[[T], PythonCompletionFlow[T]],
        *,
        join_states: Callable[[T, T], T],
        equivalent_states: Callable[[T, T], bool],
        widen_state: Callable[[T], T],
        finalize: Callable[[T], PythonCompletionFlow[T]] | None = None,
    ) -> PythonCompletionFlow[T]:
        """Own backedges and finalize iteration before else or terminal exits."""
        header = entry
        exhausted: T | None = None
        exits: PythonCompletionFlow[T] = cls()
        # The final visit must evaluate the widened state, not merely publish it.
        for step in range(_LOOP_FIXPOINT_STEPS + 1):
            if step == _LOOP_FIXPOINT_STEPS:
                header = widen_state(header)
            iteration_exhausted, body = advance(header)
            if iteration_exhausted is not None:
                exhausted = (
                    iteration_exhausted
                    if exhausted is None
                    else join_states(exhausted, iteration_exhausted)
                )
            exits = exits.merge(
                cls(
                    normal=body.broken,
                    returned=body.returned,
                    raised=body.raised,
                    effects=body.effects,
                ),
                join_states=join_states,
            )
            backedge = body.normal
            if body.continued is not None:
                backedge = (
                    body.continued
                    if backedge is None
                    else join_states(backedge, body.continued)
                )
            if backedge is None or step == _LOOP_FIXPOINT_STEPS:
                break
            next_header = join_states(entry, backedge)
            if equivalent_states(next_header, header):
                break
            header = next_header
        if finalize is not None:
            exits = exits.apply_finally(finalize, join_states=join_states)
        if exhausted is not None:
            exhaustion = cls(normal=exhausted)
            if finalize is not None:
                exhaustion = exhaustion.sequence(finalize, join_states=join_states)
            exits = exits.merge(
                exhaustion.sequence(execute_else, join_states=join_states),
                join_states=join_states,
            )
        return exits

    @classmethod
    def exception_group_handlers[H](
        cls,
        state: T,
        handlers: Sequence[H],
        *,
        evaluate_type: Callable[[H, T], PythonCompletionFlow[T]],
        split_group: Callable[[T], PythonCompletionFlow[T]],
        execute_handler: Callable[[H, T], PythonCompletionFlow[T]],
        merge_group: Callable[[T], PythonCompletionFlow[T]],
        join_states: Callable[[T, T], T],
    ) -> PythonCompletionFlow[T]:
        """Route subgroups while deferring handler-raised exceptions.

        A handler can match some, all, or none of the remaining subgroup.
        Exceptions raised by a handler do not prevent later handlers from
        observing the remaining original subgroups.
        Subgroup splitting and final exception reconstruction can call Python
        through ExceptionGroup subclasses; their consumers supply the state
        transfer, while this scheduler owns the protocol's execution order.
        """
        pending: dict[tuple[bool, bool], T] = {(False, False): state}
        result: PythonCompletionFlow[T] = cls()

        def append(
            states: dict[tuple[bool, bool], T], key: tuple[bool, bool], incoming: T
        ) -> None:
            previous = states.get(key)
            states[key] = (
                incoming if previous is None else join_states(previous, incoming)
            )

        for handler in handlers:
            following: dict[tuple[bool, bool], T] = {}
            for (matched, deferred_raise), incoming in pending.items():
                evaluated = evaluate_type(handler, incoming).sequence(
                    split_group, join_states=join_states
                )
                result = result.merge(
                    evaluated.without_normal(), join_states=join_states
                )
                if evaluated.normal is None:
                    continue
                branch = evaluated.normal
                append(following, (matched, deferred_raise), branch)
                handled = execute_handler(handler, branch)
                result = result.merge(
                    cls(
                        returned=handled.returned,
                        broken=handled.broken,
                        continued=handled.continued,
                        effects=handled.effects,
                    ),
                    join_states=join_states,
                )
                if handled.normal is not None:
                    append(following, (True, deferred_raise), handled.normal)
                raised = handled.exception_state()
                if raised is not None:
                    append(following, (True, True), raised)
            pending = following
        for (matched, deferred_raise), successor in pending.items():
            reconstructed = merge_group(successor).sequence(
                lambda assembled: cls(raised=assembled), join_states=join_states
            )
            result = result.merge(reconstructed, join_states=join_states)
            if matched and not deferred_raise:
                result = result.merge(cls(normal=successor), join_states=join_states)
        return result


@dataclass(frozen=True, slots=True)
class PythonStatementFact:
    """Executed effects and successors, excluding deferred definition bodies."""

    node: PythonSourceKey
    scope_id: int
    effects: EffectMask
    module_namespace_observable: bool
    completions: PythonCompletion
    iteration: PythonIterationFact | None = None
    module_metadata_at_entry: PythonModuleMetadataProof = NO_MODULE_METADATA_PROOF
    deferred_execution: frozenset[DeferredExecution] = frozenset()
    module_metadata_effects: EffectMask = 0


@dataclass(frozen=True, slots=True)
class PythonCallSiteFact:
    node: PythonSourceKey
    scope_id: int
    callee_identities: IdentityMask
    result_identities: IdentityMask
    effects: EffectMask
    evaluation_effects: EffectMask
    invocation_effects: EffectMask
    cleanup_effects: EffectMask
    callee_elision_safe: bool
    callee_retention_safe: bool
    # Snapshot after all arguments/expansions, before invocation and cleanup.
    module_metadata_at_invocation: PythonModuleMetadataProof = NO_MODULE_METADATA_PROOF
    # Shape builtins whose specialized lowering is valid for this call's
    # arguments. A binding proof selects the callee; it does not prove the
    # invocation shape (``len()`` must reach the builtin's own TypeError).
    builtin_specializations: IdentityMask = 0
    # The positional operand whose module value this call borrows, if any.
    # A returned value has its own provenance and lifetime.
    borrowed_module_operand: int | None = None

    def callee_is(self, identity: PythonIdentity) -> bool:
        return identity_fact_is_exact(self.callee_identities, identity)

    def callee_may_be(self, identity: PythonIdentity) -> bool:
        return identity_fact_may_be(self.callee_identities, identity)

    def exact_builtin_name(self) -> str | None:
        return BUILTIN_SHAPE_NAMES_BY_IDENTITY.get(self.callee_identities)

    def builtin_shape_valid(self, identity: PythonIdentity) -> bool:
        return bool(self.builtin_specializations & int(identity))

    def possible_import_call_kinds(self) -> tuple[PythonImportCallKind, ...]:
        kinds: list[PythonImportCallKind] = []
        if self.callee_may_be(PythonIdentity.IMPORTLIB_IMPORT_MODULE):
            kinds.append("import_module")
        if self.callee_may_be(PythonIdentity.BUILTINS_IMPORT):
            kinds.append("dunder_import")
        return tuple(kinds)

    def exact_import_call_kind(self) -> PythonImportCallKind | None:
        if self.callee_is(PythonIdentity.IMPORTLIB_IMPORT_MODULE):
            return "import_module"
        if self.callee_is(PythonIdentity.BUILTINS_IMPORT):
            return "dunder_import"
        return None


@dataclass(frozen=True, slots=True)
class PythonScopeFact:
    scope_id: int
    parent_scope_id: int | None
    kind: str
    name: str
    local_names: tuple[str, ...]
    global_names: tuple[str, ...]
    nonlocal_names: tuple[str, ...]
    binding_slots: tuple[tuple[str, int], ...]
    activation_namespace_stable: bool


@dataclass(frozen=True, slots=True, eq=False)
class EnclosingBindingDeclarations:
    """The global and nonlocal declarations a source projection can publish."""

    scopes: tuple[PythonScopeFact, ...]

    def publishes(self, scope_id: int, name: str) -> bool:
        scope = self.scopes[scope_id]
        return name in scope.global_names or name in scope.nonlocal_names

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, EnclosingBindingDeclarations):
            return NotImplemented
        return self.scopes is other.scopes or (
            len(self.scopes) == len(other.scopes)
            and all(
                left.global_names == right.global_names
                and left.nonlocal_names == right.nonlocal_names
                for left, right in zip(self.scopes, other.scopes, strict=True)
            )
        )


@dataclass(frozen=True, slots=True)
class PythonBindingTelemetry:
    binding_lookups: int
    join_calls: int
    join_node_visits: int
    join_shared_subtrees_skipped: int
    join_chunk_merges: int
    structural_diff_cache_entries: int
    structural_diff_node_visits: int
    structural_diff_shared_subtrees_skipped: int
    join_parent_inputs: int = 0
    # Internal-node contributor counts before/after exact storage+epoch pruning.
    # All-shared subtree shortcuts keep equal input/output counts: no expansion.
    join_node_contributor_inputs: int = 0
    join_node_contributor_outputs: int = 0
    join_node_duplicate_contributors: int = 0
    join_max_parents: int = 0
    join_two_way_slots: int = 0
    join_wide_slots: int = 0
    join_wide_alternatives: int = 0
    join_payload_identity_skips: int = 0
    join_payload_absence_skips: int = 0
    join_payload_algebra_calls: int = 0
    join_payload_absorptions: int = 0
    join_custody_identity_skips: int = 0
    observation_fold_calls: int = 0
    observation_fold_new_parents: int = 0
    observation_fold_rebuilds: int = 0


_source_publication_owner = attrgetter("owner")


def _source_publication_at[
    T: (PythonSourceCall, PythonSourceCallableDeclaration, PythonFunctionResult)
](rows: tuple[T, ...], owner: PythonSourceKey) -> T | None:
    # Binding analysis publishes each table once in source-key order.
    index = bisect_left(rows, owner, key=_source_publication_owner)
    if index < len(rows) and rows[index].owner == owner:
        return rows[index]
    return None


@dataclass(frozen=True, slots=True)
class PythonOpaqueActivationReads:
    """Observed intersections with the closed graph's opaque activation set."""

    present: tuple[frozenset[PythonSourceKey], ...]
    absent: frozenset[PythonSourceKey]

    def unchanged_under(self, opaque: frozenset[PythonSourceKey]) -> bool:
        return self.absent.isdisjoint(opaque) and all(
            not group.isdisjoint(opaque) for group in self.present
        )


@dataclass(slots=True, init=False)
class _IndexedBindingRows[T]:
    """One immutable lookup with lazily shared diagnostic projections."""

    by_source: Mapping[PythonSourceKey, T]
    _lock: Lock = field(compare=False, repr=False)
    _values: tuple[T, ...] | None = field(compare=False, repr=False)
    _items: tuple[tuple[PythonSourceKey, T], ...] | None = field(
        compare=False, repr=False
    )

    def __init__(self, rows: dict[PythonSourceKey, T]) -> None:
        self.by_source = MappingProxyType(rows)
        self._lock = Lock()
        self._values = None
        self._items = None

    def values_in_source_order(self) -> tuple[T, ...]:
        with self._lock:
            if self._values is None:
                self._values = tuple(
                    self.by_source[key] for key in sorted(self.by_source)
                )
            return self._values

    def items_in_source_order(self) -> tuple[tuple[PythonSourceKey, T], ...]:
        with self._lock:
            if self._items is None:
                self._items = tuple(sorted(self.by_source.items()))
            return self._items


@dataclass(frozen=True, slots=True, weakref_slot=True)
class PythonBindingFacts:
    """Context-independent immutable facts and their shared query mappings."""

    source_digest: str
    target_python: tuple[int, int]
    target_sys_platform: str | None
    scopes: tuple[PythonScopeFact, ...]
    class_annotation_namespaces: frozenset[PythonSourceKey]
    state_count: int
    telemetry: PythonBindingTelemetry
    opaque_activation_reads: PythonOpaqueActivationReads | None = field(
        compare=False, repr=False
    )
    slot_names: tuple[str, ...]
    # Module rows publish source origins. Class rows also retain names of
    # opaque attributes because a store can invoke their descriptors.
    source_namespaces: tuple[
        tuple[
            PythonSourceKey,
            tuple[tuple[str, frozenset[PythonSourceKey]], ...],
            frozenset[PythonSourceKey],
        ],
        ...,
    ]
    # Export lookup can invoke this hook even when its origin is opaque.
    module_getattr_may_be_bound: bool
    source_attributes: tuple[
        tuple[PythonSourceKey, str, frozenset[PythonSourceKey]], ...
    ]
    source_bases: tuple[tuple[PythonSourceKey, frozenset[PythonSourceKey]], ...]
    # The import metadata slots a callback can rebind (HF-226).
    callback_metadata_writes: frozenset[str]
    # LOAD_BUILD_CLASS reads only the executing frame's builtins, not any
    # lexical/global/class binding. Values join at this implicit source read.
    class_builder_reads: Mapping[PythonSourceKey, IdentityMask]
    # A decorated class's top-level annotation heads, valued as its decorators
    # read them (``PythonBindingFacts.annotation_head_at_decoration``).
    decoration_annotation_heads: Mapping[PythonSourceKey, IdentityMask]
    source_elements: tuple[PythonSourceElement, ...]
    source_calls: tuple[PythonSourceCall, ...]
    source_native_initializers: tuple[PythonNativeInitializerSource, ...]
    source_classes: tuple[PythonSourceClass, ...]
    source_completions: tuple[tuple[PythonSourceKey, frozenset[PythonSourceKey]], ...]
    source_callable_declarations: tuple[PythonSourceCallableDeclaration, ...]
    source_callables: tuple[tuple[PythonSourceKey, IdentityMask], ...]
    source_function_results: tuple[PythonFunctionResult, ...]
    source_activation_partitions: tuple[PythonActivationPartition, ...]
    _expressions: _IndexedBindingRows[PythonExpressionFact]
    _statements: _IndexedBindingRows[PythonStatementFact]
    _iterations: _IndexedBindingRows[PythonIterationFact]
    _calls: _IndexedBindingRows[PythonCallSiteFact]

    @property
    def expressions(self) -> tuple[PythonExpressionFact, ...]:
        return self._expressions.values_in_source_order()

    @property
    def statements(self) -> tuple[PythonStatementFact, ...]:
        return self._statements.values_in_source_order()

    @property
    def iterations(self) -> tuple[tuple[PythonSourceKey, PythonIterationFact], ...]:
        return self._iterations.items_in_source_order()

    @property
    def calls(self) -> tuple[PythonCallSiteFact, ...]:
        return self._calls.values_in_source_order()

    @property
    def _expression_lookup(self) -> Mapping[PythonSourceKey, PythonExpressionFact]:
        return self._expressions.by_source

    @property
    def _statement_lookup(self) -> Mapping[PythonSourceKey, PythonStatementFact]:
        return self._statements.by_source

    @property
    def _iteration_lookup(self) -> Mapping[PythonSourceKey, PythonIterationFact]:
        return self._iterations.by_source

    @property
    def _call_lookup(self) -> Mapping[PythonSourceKey, PythonCallSiteFact]:
        return self._calls.by_source

    @classmethod
    def create(
        cls,
        *,
        source_digest: str,
        target_python: tuple[int, int],
        target_sys_platform: str | None,
        expressions: dict[PythonSourceKey, PythonExpressionFact],
        statements: dict[PythonSourceKey, PythonStatementFact],
        iterations: dict[PythonSourceKey, PythonIterationFact],
        calls: dict[PythonSourceKey, PythonCallSiteFact],
        scopes: tuple[PythonScopeFact, ...],
        class_annotation_namespaces: frozenset[PythonSourceKey],
        state_count: int,
        telemetry: PythonBindingTelemetry,
        slot_names: tuple[str, ...],
        opaque_activation_reads: PythonOpaqueActivationReads | None = None,
        source_namespaces: tuple[
            tuple[
                PythonSourceKey,
                tuple[tuple[str, frozenset[PythonSourceKey]], ...],
                frozenset[PythonSourceKey],
            ],
            ...,
        ] = (),
        source_attributes: tuple[
            tuple[PythonSourceKey, str, frozenset[PythonSourceKey]], ...
        ] = (),
        source_bases: tuple[
            tuple[PythonSourceKey, frozenset[PythonSourceKey]], ...
        ] = (),
        module_getattr_may_be_bound: bool = False,
        callback_metadata_writes: frozenset[str] = MODULE_IMPORT_METADATA_NAMES,
        class_builder_reads: Mapping[PythonSourceKey, IdentityMask] | None = None,
        decoration_annotation_heads: Mapping[PythonSourceKey, IdentityMask]
        | None = None,
        source_elements: tuple[PythonSourceElement, ...] = (),
        source_calls: tuple[PythonSourceCall, ...] = (),
        source_native_initializers: tuple[PythonNativeInitializerSource, ...] = (),
        source_classes: tuple[PythonSourceClass, ...] = (),
        source_callables: tuple[tuple[PythonSourceKey, IdentityMask], ...] = (),
        source_completions: tuple[
            tuple[PythonSourceKey, frozenset[PythonSourceKey]], ...
        ] = (),
        source_callable_declarations: tuple[PythonSourceCallableDeclaration, ...] = (),
        source_function_results: tuple[PythonFunctionResult, ...] = (),
        source_activation_partitions: tuple[PythonActivationPartition, ...] = (),
    ) -> PythonBindingFacts:
        """Publish fresh fact dictionaries. This takes their ownership."""
        return cls(
            source_digest=source_digest,
            target_python=target_python,
            target_sys_platform=target_sys_platform,
            scopes=scopes,
            class_annotation_namespaces=class_annotation_namespaces,
            state_count=state_count,
            telemetry=telemetry,
            opaque_activation_reads=opaque_activation_reads,
            slot_names=slot_names,
            source_namespaces=source_namespaces,
            module_getattr_may_be_bound=module_getattr_may_be_bound,
            source_attributes=source_attributes,
            source_bases=source_bases,
            callback_metadata_writes=callback_metadata_writes,
            class_builder_reads=MappingProxyType(dict(class_builder_reads or {})),
            decoration_annotation_heads=MappingProxyType(
                dict(decoration_annotation_heads or {})
            ),
            source_elements=source_elements,
            source_calls=source_calls,
            source_native_initializers=source_native_initializers,
            source_classes=source_classes,
            source_callables=source_callables,
            source_completions=source_completions,
            source_callable_declarations=source_callable_declarations,
            source_function_results=source_function_results,
            source_activation_partitions=source_activation_partitions,
            _expressions=_IndexedBindingRows(expressions),
            _statements=_IndexedBindingRows(statements),
            _iterations=_IndexedBindingRows(iterations),
            _calls=_IndexedBindingRows(calls),
        )

    def expression_fact(self, node: ast.AST) -> PythonExpressionFact | None:
        return self._expression_lookup.get(python_node_source_key(node))

    def expression_fact_at(self, key: PythonSourceKey) -> PythonExpressionFact | None:
        return self._expression_lookup.get(key)

    def annotation_head_at_decoration(self, node: ast.expr) -> IdentityMask | None:
        """A class annotation head's value when the class's decorators run;
        None when its own evaluation fact is that value (an eager annotation)
        or the analysis recorded none."""
        return self.decoration_annotation_heads.get(python_node_source_key(node))

    def class_builder_identity(self, node: ast.ClassDef) -> PythonIdentity | None:
        identity = PythonIdentity.BUILTIN_BUILD_CLASS
        return (
            identity
            if self.class_builder_reads.get(python_node_source_key(node))
            == int(identity)
            else None
        )

    def expression_is(self, node: ast.AST, identity: PythonIdentity) -> bool:
        """An expression's resolved value, independently of its spelling."""
        fact = self.expression_fact(node)
        return fact is not None and identity_fact_is_exact(fact.identities, identity)

    def class_annotation_namespace_required(self, node: ast.ClassDef) -> bool:
        """A deferred evaluator needs this class's live namespace owner.

        This is a whole-body storage fact, not an allocation request at the
        first source use: that use may be conditional or execute repeatedly.
        """
        return python_node_source_key(node) in self.class_annotation_namespaces

    def statement_fact(self, node: ast.stmt) -> PythonStatementFact | None:
        return self._statement_lookup.get(python_node_source_key(node))

    @property
    def enclosing_binding_declarations(self) -> EnclosingBindingDeclarations:
        return EnclosingBindingDeclarations(self.scopes)

    def iteration_fact(self, node: ast.AST) -> PythonIterationFact | None:
        """Return the canonical executed iterator/item fact for a loop clause."""

        return self._iteration_lookup.get(python_node_source_key(node))

    def statement_completions(self, node: ast.stmt) -> PythonCompletion | None:
        """None is absent analysis; NONE is proven absence of a successor."""
        fact = self.statement_fact(node)
        return None if fact is None else fact.completions

    def module_namespace_may_be_observed(self, node: ast.AST) -> bool:
        """Project executed namespace exposure; missing source facts fail closed.

        Target pruning may wrap an original condition in a synthetic Expr.
        Query its original expression fact without rescanning names or entering
        bodies that are not executed at this source point.
        """
        if isinstance(node, ast.Module):
            return any(
                self.module_namespace_may_be_observed(stmt) for stmt in node.body
            )
        fact: PythonStatementFact | PythonExpressionFact | None
        if isinstance(node, ast.stmt):
            fact = self.statement_fact(node)
            if fact is None and isinstance(node, ast.Expr):
                fact = self.expression_fact(node.value)
        else:
            fact = self.expression_fact(node)
        return fact is None or fact.module_namespace_observable

    def has_source_call(self, node: ast.Call) -> bool:
        return (
            _source_publication_at(self.source_calls, python_node_source_key(node))
            is not None
        )

    def source_callable_declaration_at(
        self, owner: PythonSourceKey
    ) -> PythonSourceCallableDeclaration | None:
        return _source_publication_at(self.source_callable_declarations, owner)

    def source_function_result_at(
        self, owner: PythonSourceKey
    ) -> PythonFunctionResult | None:
        return _source_publication_at(self.source_function_results, owner)

    def call_fact(self, node: ast.Call) -> PythonCallSiteFact | None:
        return self.call_fact_at(python_node_source_key(node))

    def call_fact_at(self, source: PythonSourceKey) -> PythonCallSiteFact | None:
        return self._call_lookup.get(source)

    def module_operand_is_borrowed(self, call: PythonSourceKey, position: int) -> bool:
        fact = self.call_fact_at(call)
        return fact is not None and position == fact.borrowed_module_operand

    def expression_result(self, node: ast.expr) -> StaticExpressionResult:
        """Unknown source-point facts never authorize spelling-based constants."""
        fact = self.expression_fact(node)
        return UNKNOWN_EXPRESSION_RESULT if fact is None else fact.result

    def static_truth(self, node: ast.expr) -> bool | None:
        return self.expression_result(node).truth

    def static_value(self, node: ast.expr) -> PythonStaticValue:
        fact = self._expression_lookup.get(python_node_source_key(node))
        return None if fact is None else fact.static_value


@dataclass(frozen=True, slots=True)
class PythonBindingIndex(PythonBindingFacts):
    """One module-context projection sharing the completed lexical facts."""

    module_name: str | None
    module_spec_name: str | None
    module_is_package: bool
    module_execution_kind: str
    module_import_flow: ModuleImportFlow

    @classmethod
    def from_facts(
        cls,
        facts: PythonBindingFacts,
        *,
        module_name: str | None,
        module_spec_name: str | None,
        module_is_package: bool,
        module_execution_kind: str,
        module_import_flow: ModuleImportFlow,
    ) -> PythonBindingIndex:
        # Do not asdict/deepcopy or reconstruct lookups here. Every context
        # shares the immutable payloads and the owners of their ordered views.
        return cls(
            **{
                item.name: getattr(facts, item.name)
                for item in fields(PythonBindingFacts)
            },
            module_name=module_name,
            module_spec_name=module_spec_name,
            module_is_package=module_is_package,
            module_execution_kind=module_execution_kind,
            module_import_flow=module_import_flow,
        )


def reachable_statement_prefix(
    statements: Sequence[ast.stmt], facts: PythonBindingFacts | None
) -> Iterator[ast.stmt]:
    """Emit through the first statement proved to have no normal successor."""
    for statement in statements:
        yield statement
        completions = None if facts is None else facts.statement_completions(statement)
        if completions is not None and not completions & PythonCompletion.NORMAL:
            return


__all__ = [
    "PythonBindingFacts",
    "PythonBindingIndex",
    "PythonBindingTelemetry",
    "PythonCallSiteFact",
    "PythonCompletion",
    "PythonCompletionFlow",
    "PythonExpressionFact",
    "PythonImportCallKind",
    "PythonParameterRef",
    "PythonStaticValue",
    "PythonStatementFact",
    "PythonIterationFact",
    "PythonFunctionResult",
    "PythonClassPreparation",
    "PythonElementProtocol",
    "PythonSourceElement",
    "PythonStringAlternatives",
    "PythonStringValue",
    "PythonScopeFact",
    "current_globals_dict_is_exact",
    "globals_mutation_call_identity",
    "python_static_value_key",
    "reachable_statement_prefix",
    "same_python_static_value",
    "ResolvedInitializer",
]
