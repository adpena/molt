"""Module callable declarations and frame layout for stateful Python functions."""

from __future__ import annotations

import ast
from molt.compiler_analysis.python_lexical_scope import (
    function_contains_yield,
)
from collections.abc import Iterable, Sequence
from dataclasses import dataclass
from molt.compiler_analysis.python_function_kind import (
    FunctionKind,
    STATEFUL_FUNCTION_KINDS,
)
from molt.compiler_analysis.python_signature import PythonSignature


_CALLABLE_TASK_KINDS = {
    FunctionKind.GENERATOR: "generator",
    FunctionKind.ASYNC: "coroutine",
    FunctionKind.ASYNC_GENERATOR: "async_generator",
}
CALLABLE_TASK_KINDS = frozenset(_CALLABLE_TASK_KINDS.values())


def _require_stateful_function_kind(kind: FunctionKind) -> FunctionKind:
    if kind not in STATEFUL_FUNCTION_KINDS:
        raise ValueError(f"{kind!r} is not a stateful function kind")
    return kind


def stateful_function_task_kind(kind: FunctionKind) -> str:
    kind = _require_stateful_function_kind(kind)
    if kind == FunctionKind.ASYNC:
        return "coroutine"
    return "generator"


def stateful_function_result_type_hint(kind: FunctionKind) -> str:
    kind = _require_stateful_function_kind(kind)
    if kind == FunctionKind.ASYNC:
        return "Future"
    if kind == FunctionKind.ASYNC_GENERATOR:
        return "async_generator"
    return "generator"


def stateful_function_tag(kind: FunctionKind, *, has_closure: bool) -> str:
    kind = _require_stateful_function_kind(kind)
    if kind == FunctionKind.ASYNC:
        return "AsyncClosureFunc" if has_closure else "AsyncFunc"
    if kind == FunctionKind.ASYNC_GENERATOR:
        return "AsyncGenClosureFunc" if has_closure else "AsyncGenFunc"
    return "GenClosureFunc" if has_closure else "GenFunc"


STATEFUL_FUNCTION_TAGS: dict[str, tuple[FunctionKind, bool]] = {
    stateful_function_tag(kind, has_closure=has_closure): (kind, has_closure)
    for kind in (
        FunctionKind.ASYNC,
        FunctionKind.GENERATOR,
        FunctionKind.ASYNC_GENERATOR,
    )
    for has_closure in (False, True)
}


@dataclass(frozen=True)
class StatefulFunctionTypeHint:
    kind: FunctionKind
    has_closure: bool
    poll_symbol: str
    closure_size: int

    def __post_init__(self) -> None:
        _require_stateful_function_kind(self.kind)
        if self.closure_size < 0:
            raise ValueError("stateful function closure_size must be non-negative")

    @property
    def result_type_hint(self) -> str:
        return stateful_function_result_type_hint(self.kind)

    @property
    def task_kind(self) -> str:
        return stateful_function_task_kind(self.kind)

    @property
    def function_tag(self) -> str:
        return stateful_function_tag(self.kind, has_closure=self.has_closure)

    def frame_plan(
        self,
        *,
        param_count: int,
        gen_control_size: int,
    ) -> StatefulFunctionFramePlan:
        return stateful_function_frame_plan(
            kind=self.kind,
            poll_symbol=self.poll_symbol,
            param_count=param_count,
            has_closure=self.has_closure,
            gen_control_size=gen_control_size,
        )


def parse_stateful_function_type_hint(
    type_hint: object,
) -> StatefulFunctionTypeHint | None:
    if not isinstance(type_hint, str):
        return None
    parts = type_hint.split(":")
    if len(parts) != 3:
        return None
    tag, poll_symbol, raw_closure_size = parts
    tag_entry = STATEFUL_FUNCTION_TAGS.get(tag)
    if tag_entry is None or not poll_symbol:
        return None
    try:
        closure_size = int(raw_closure_size)
    except ValueError:
        return None
    kind, has_closure = tag_entry
    return StatefulFunctionTypeHint(
        kind=kind,
        has_closure=has_closure,
        poll_symbol=poll_symbol,
        closure_size=closure_size,
    )


@dataclass(frozen=True)
class StatefulFunctionFramePlan:
    kind: FunctionKind
    poll_symbol: str
    param_count: int
    has_closure: bool
    gen_control_size: int

    def __post_init__(self) -> None:
        _require_stateful_function_kind(self.kind)
        if self.param_count < 0:
            raise ValueError("stateful function param_count must be non-negative")

    @property
    def include_gen_control(self) -> bool:
        return self.kind != FunctionKind.ASYNC

    @property
    def payload_slots(self) -> int:
        return self.param_count + (1 if self.has_closure else 0)

    @property
    def task_kind(self) -> str:
        return stateful_function_task_kind(self.kind)

    def callable_task_metadata(
        self, closure_size: int, parameters: ast.arguments | None = None
    ) -> dict[str, str | int | bool]:
        """Publish the finalized task layout and the source positional ABI."""
        metadata: dict[str, str | int | bool] = {
            "task_kind": _CALLABLE_TASK_KINDS[self.kind],
            "task_closure_size": closure_size,
        }
        signature = (
            PythonSignature.from_arguments(parameters)
            if parameters is not None
            else None
        )
        if (
            signature is not None
            and not self.has_closure
            and not signature.keyword_only
            and not signature.var_keyword
        ):
            if signature.direct_shape():
                metadata["direct_shape"] = True
            else:
                # The final positional slot takes the surplus as one tuple.
                metadata["task_vararg_slot"] = len(signature.positional)
        return metadata

    @property
    def result_type_hint(self) -> str:
        return stateful_function_result_type_hint(self.kind)

    @property
    def function_tag(self) -> str:
        return stateful_function_tag(self.kind, has_closure=self.has_closure)

    @property
    def async_closure_offset(self) -> int | None:
        if not self.has_closure:
            return None
        if self.include_gen_control:
            return self.gen_control_size
        return 0

    @property
    def async_locals_base(self) -> int:
        if self.has_closure:
            return (self.gen_control_size if self.include_gen_control else 0) + 8
        if self.include_gen_control:
            return self.gen_control_size
        return 0

    def function_type_hint(self, closure_size: int) -> str:
        return f"{self.function_tag}:{self.poll_symbol}:{closure_size}"

    def public_locals_layout(
        self,
        *,
        public_slots: Iterable[tuple[str, int]],
        parameter_names: Sequence[str],
        cell_names: Sequence[str],
        free_vars: Sequence[str],
        prepared_iterator_offset: int | None = None,
    ) -> StatefulLocalsLayout:
        """Project the finished typed frame onto its Python-visible bindings.

        Parameters are the constructor-bound payload prefix that callable
        trampolines store before the first poll; every other public slot is a
        body local. ``cell_names`` are public slots whose compiled prologue
        publishes a closure cell, and ``free_vars`` is co_freevars order, which
        is also the closure-tuple order.
        """
        if len(parameter_names) != self.param_count:
            raise ValueError("stateful locals parameters must match the frame plan")
        cell_ordinals = {name: index for index, name in enumerate(cell_names)}
        ordered = sorted(public_slots, key=lambda entry: entry[1])
        if len(ordered) < self.param_count:
            raise ValueError("stateful parameters must own public frame slots")
        slots: list[StatefulLocalSlot] = []
        for index, (name, offset) in enumerate(ordered):
            parameter = index < self.param_count
            if parameter and (
                name != parameter_names[index]
                or offset != self.async_locals_base + index * 8
            ):
                raise ValueError(
                    "stateful parameter slots must match the constructor payload"
                )
            slots.append(
                StatefulLocalSlot(
                    name=name,
                    offset=offset,
                    parameter=parameter,
                    cell=cell_ordinals.get(name, -1),
                )
            )
        if free_vars and not self.has_closure:
            raise ValueError("stateful free variables require a closure slot")
        return StatefulLocalsLayout(
            slots=tuple(slots),
            free_vars=tuple(free_vars),
            closure_offset=self.async_closure_offset if free_vars else None,
            prepared_iterator_offset=prepared_iterator_offset,
        )


def stateful_function_frame_plan(
    *,
    kind: FunctionKind,
    poll_symbol: str,
    param_count: int,
    has_closure: bool,
    gen_control_size: int,
) -> StatefulFunctionFramePlan:
    return StatefulFunctionFramePlan(
        kind=kind,
        poll_symbol=poll_symbol,
        param_count=param_count,
        has_closure=has_closure,
        gen_control_size=gen_control_size,
    )


@dataclass(frozen=True)
class StatefulLocalSlot:
    """One Python-visible binding stored in a typed stateful frame slot."""

    name: str
    offset: int
    parameter: bool
    cell: int

    def __post_init__(self) -> None:
        if not self.name:
            raise ValueError("stateful local slots require a name")
        if self.offset < 0 or self.offset % 8 != 0:
            raise ValueError(
                "stateful local slot offset must be nonnegative and aligned"
            )


@dataclass(frozen=True)
class StatefulLocalsLayout:
    """The single public-locals authority of one stateful activation.

    The runtime ABI (``stateful_locals_register``) carries two tuples:
    ``wire_names()`` lists slot bindings in slot order followed by co_freevars
    in closure-tuple order, and ``wire_layout()`` is
    ``(parameter_count, slot_offsets, slot_cells, closure_offset,
    prepared_iterator_offset)``. The last field names the 3.15 genexpr's
    operand-stack reference for frame teardown.
    """

    slots: tuple[StatefulLocalSlot, ...]
    free_vars: tuple[str, ...]
    closure_offset: int | None
    prepared_iterator_offset: int | None

    def __post_init__(self) -> None:
        names = [slot.name for slot in self.slots] + list(self.free_vars)
        if len(set(names)) != len(names):
            raise ValueError("stateful locals names must be unique")
        offsets = [slot.offset for slot in self.slots]
        if offsets != sorted(set(offsets)):
            raise ValueError("stateful local slots must have increasing offsets")
        cells = sorted(slot.cell for slot in self.slots if slot.cell >= 0)
        if cells != list(range(len(cells))):
            raise ValueError("stateful cell ordinals must be unique and contiguous")
        body_seen = False
        for slot in self.slots:
            if slot.parameter and body_seen:
                raise ValueError("stateful parameters must be the slot prefix")
            body_seen = body_seen or not slot.parameter
        if (self.closure_offset is None) != (not self.free_vars):
            raise ValueError("stateful free variables and closure slot must agree")
        if self.closure_offset is not None and (
            self.closure_offset < 0
            or self.closure_offset % 8 != 0
            or self.closure_offset in offsets
        ):
            raise ValueError("stateful closure slot must be aligned and distinct")
        if self.prepared_iterator_offset is not None and (
            self.parameter_count != 1
            or self.prepared_iterator_offset != self.slots[0].offset + 8
            or self.prepared_iterator_offset in offsets
            or self.prepared_iterator_offset == self.closure_offset
        ):
            raise ValueError("prepared iterator must own the slot after the parameter")

    @property
    def parameter_count(self) -> int:
        return sum(1 for slot in self.slots if slot.parameter)

    def wire_names(self) -> tuple[str, ...]:
        return tuple(slot.name for slot in self.slots) + self.free_vars

    def wire_layout(
        self,
    ) -> tuple[int, tuple[int, ...], tuple[int, ...], int | None, int | None]:
        return (
            self.parameter_count,
            tuple(slot.offset for slot in self.slots),
            tuple(slot.cell for slot in self.slots),
            self.closure_offset,
            self.prepared_iterator_offset,
        )


def async_generator_contains_yield_from(node: ast.AsyncFunctionDef) -> bool:
    stack: list[ast.AST] = list(node.body)
    while stack:
        current = stack.pop()
        if isinstance(current, ast.YieldFrom):
            return True
        if isinstance(
            current,
            (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda),
        ):
            continue
        stack.extend(ast.iter_child_nodes(current))
    return False


def async_generator_contains_return_value(node: ast.AsyncFunctionDef) -> bool:
    stack: list[ast.AST] = list(node.body)
    while stack:
        current = stack.pop()
        if isinstance(current, ast.Return) and current.value is not None:
            return True
        if isinstance(
            current,
            (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda),
        ):
            continue
        stack.extend(ast.iter_child_nodes(current))
    return False


def collect_module_class_names(node: ast.Module) -> set[str]:
    return {stmt.name for stmt in node.body if isinstance(stmt, ast.ClassDef)}


@dataclass(frozen=True, slots=True)
class LocalFunctionDeclaration:
    """Local call facts for an AST lowered without an admitted Rust source."""

    kind: FunctionKind
    parameter_count: int
    positional_only: int
    keyword_only: int
    variadic: bool
    decorated: bool
    unambiguous_symbol: bool


def local_function_declarations(
    node: ast.Module,
) -> dict[str, LocalFunctionDeclaration]:
    from molt.compiler_analysis.source_function_symbols import unambiguous_symbol_bases

    bases = unambiguous_symbol_bases(node)
    declarations = {}
    for stmt in node.body:
        if not isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)):
            continue
        yields = function_contains_yield(stmt)
        if isinstance(stmt, ast.AsyncFunctionDef):
            kind = FunctionKind.ASYNC_GENERATOR if yields else FunctionKind.ASYNC
        else:
            kind = FunctionKind.GENERATOR if yields else FunctionKind.SYNC
        signature = PythonSignature.from_arguments(stmt.args)
        declarations[stmt.name] = LocalFunctionDeclaration(
            kind=kind,
            parameter_count=signature.parameter_count(),
            positional_only=signature.positional_only,
            keyword_only=len(signature.keyword_only),
            variadic=stmt.args.vararg is not None or stmt.args.kwarg is not None,
            decorated=bool(stmt.decorator_list),
            unambiguous_symbol=stmt.name in bases,
        )
    return declarations
