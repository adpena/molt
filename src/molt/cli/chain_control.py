"""Control facts of a module's run-once body functions (the init chain).

The init chain (``closed_world_bindings.InitChain``) and static module cells
order a module's initialization through one control-flow graph per body
function: the module init and each body chunk. Those facts are a pure function
of the function's ops. The lowering record computes them once, when it writes
the function, and carries them beside the body (``function_records``); a build
that reuses the record reads them instead of rebuilding the graph and its
dominator tree. A body that integration rewrites is a new function object
(copy-on-write assembly), so it carries no facts; its facts come from its ops
on first use, through the same :func:`chain_control`.
"""

from __future__ import annotations

from bisect import bisect_right
from collections.abc import Mapping, Sequence
from typing import Any

import msgspec

from molt import compiled_symbols
from molt.frontend._types import _MOLT_MODULE_CHUNK_PARAM
from molt.frontend.cfg_analysis import DominatorTree
from molt.frontend.lowering.op_kinds_generated import FrontendOpKind

# The control kinds the init chain's CFG models, spelled as the frontend CFG
# reads them; every other kind is straight-line code to it. A body function
# with an unmodeled control kind (``br_if``, generator states) orders nothing.
_CHAIN_CONTROL: Mapping[str, FrontendOpKind] = {
    "if": "IF",
    "else": "ELSE",
    "end_if": "END_IF",
    "loop_start": "LOOP_START",
    "loop_end": "LOOP_END",
    "loop_break": "LOOP_BREAK",
    "loop_break_if_true": "LOOP_BREAK_IF_TRUE",
    "loop_break_if_false": "LOOP_BREAK_IF_FALSE",
    "loop_continue": "LOOP_CONTINUE",
    "try_start": "TRY_START",
    "try_end": "TRY_END",
    "jump": "JUMP",
    "label": "LABEL",
    "check_exception": "CHECK_EXCEPTION",
    "ret": "ret",
    "ret_void": "ret_void",
    "raise": "RAISE",
}
UNMODELED_CONTROL = frozenset(
    {"br_if", "state_switch", "state_label", "state_yield", "state_transition"}
)
_LABELLED = frozenset({"label", "jump", "check_exception", "try_start"})


class ChainOp:
    """A SimpleIR op as the frontend CFG reads it: its control kind, and the
    label a control transfer names."""

    __slots__ = ("kind", "args")

    def __init__(self, op: Mapping[str, Any]) -> None:
        kind = str(op.get("kind"))
        self.kind: FrontendOpKind = _CHAIN_CONTROL.get(kind, "NOP")
        value = op.get("value")
        self.args: list[Any] = (
            [value] if kind in _LABELLED and value is not None else []
        )


def is_module_body_function(module: str, func: Mapping[str, Any]) -> bool:
    """Whether ``func`` is ``module``'s init or one of its body chunks."""
    return func.get("name") == compiled_symbols.module_init_symbol(
        module
    ) or _MOLT_MODULE_CHUNK_PARAM in (func.get("params") or ())


def module_body_functions(
    module: str, funcs: Sequence[Mapping[str, Any]]
) -> list[Mapping[str, Any]]:
    """``module``'s init and body chunks, in their order in ``funcs``."""
    return [func for func in funcs if is_module_body_function(module, func)]


def _cyclic_blocks(successors: Mapping[int, Sequence[int]]) -> frozenset[int]:
    """The blocks of every strongly connected component with a cycle."""
    index_of: dict[int, int] = {}
    low: dict[int, int] = {}
    stack: list[int] = []
    on_stack: set[int] = set()
    cyclic: set[int] = set()
    counter = 0
    for root in successors:
        if root in index_of:
            continue
        work: list[tuple[int, int]] = [(root, 0)]
        while work:
            node, child = work.pop()
            if child == 0:
                index_of[node] = low[node] = counter
                counter += 1
                stack.append(node)
                on_stack.add(node)
            targets = successors.get(node, ())
            if child < len(targets):
                work.append((node, child + 1))
                target = targets[child]
                if target not in index_of:
                    work.append((target, 0))
                elif target in on_stack:
                    low[node] = min(low[node], index_of[target])
                continue
            for target in targets:
                if target in on_stack:
                    low[node] = min(low[node], low[target])
            if low[node] == index_of[node]:
                component: list[int] = []
                while True:
                    member = stack.pop()
                    on_stack.discard(member)
                    component.append(member)
                    if member == node:
                        break
                if len(component) > 1 or node in targets:
                    cyclic.update(component)
    return frozenset(cyclic)


class ChainControl(
    msgspec.Struct, frozen=True, array_like=True, forbid_unknown_fields=True
):
    """One body function's control facts, as its lowering record stores them.

    Blocks are the frontend CFG's: contiguous op ranges in op order, block
    ``b`` spanning ``block_starts[b]`` up to the next start (or ``op_count``).
    """

    op_count: int
    block_starts: tuple[int, ...]
    # ``DominatorTree.to_wire``: parents (-1 for none), entry and exit clocks.
    dominance: tuple[tuple[int, ...], tuple[int, ...], tuple[int, ...]]
    # Blocks on a cycle: an op there may run more than once.
    cyclic: tuple[int, ...]
    # Blocks that end a normal return: an exit block (a ``ret``, or the end of
    # the ops) that no exception landing (``label`` with ``exception_source:
    # unwind``) dominates.
    normal_returns: tuple[int, ...]
    # The structured ``if`` maps of the frontend CFG, as sorted pairs.
    if_to_end: tuple[tuple[int, int], ...]
    if_to_else: tuple[tuple[int, int], ...]


def chain_control(ops: Sequence[Mapping[str, Any]]) -> ChainControl | None:
    """The control facts of a body function, or None when it holds an
    unmodeled control kind (the chain then orders nothing in it)."""
    if any(op.get("kind") in UNMODELED_CONTROL for op in ops):
        return None
    from molt.frontend.cfg_analysis import build_cfg

    cfg = build_cfg([ChainOp(op) for op in ops])
    landings = [
        block.id
        for block in cfg.blocks
        if ops[block.start].get("kind") == "label"
        and ops[block.start].get("exception_source") == "unwind"
    ]
    dominance = cfg.dominance
    normal = tuple(
        block.id
        for block in cfg.blocks
        if block.id in cfg.reachable
        and not cfg.successors.get(block.id)
        and not any(dominance.dominates(landing, block.id) for landing in landings)
    )
    return ChainControl(
        op_count=len(ops),
        block_starts=tuple(block.start for block in cfg.blocks),
        dominance=dominance.to_wire(),
        cyclic=tuple(sorted(_cyclic_blocks(cfg.successors))),
        normal_returns=normal,
        if_to_end=tuple(sorted(cfg.control.if_to_end.items())),
        if_to_else=tuple(sorted(cfg.control.if_to_else.items())),
    )


def body_function_controls(
    module: str, functions: Sequence[Mapping[str, Any]]
) -> list[ChainControl | None]:
    """Each function's carried facts: computed for ``module``'s body
    functions, None for every other function."""
    return [
        chain_control(func.get("ops", ()))
        if is_module_body_function(module, func)
        else None
        for func in functions
    ]


class ChainGraph:
    """The queries the init chain asks of one body function's control facts."""

    __slots__ = (
        "_starts",
        "_op_count",
        "dominance",
        "cyclic",
        "normal_returns",
        "if_to_end",
        "if_to_else",
    )

    def __init__(self, control: ChainControl) -> None:
        self._starts = control.block_starts
        self._op_count = control.op_count
        self.dominance = DominatorTree.from_wire(control.dominance)
        if len(control.dominance[0]) != len(control.block_starts):
            raise ValueError("chain control dominance does not cover its blocks")
        self.cyclic = frozenset(control.cyclic)
        self.normal_returns = control.normal_returns
        self.if_to_end: Mapping[int, int] = dict(control.if_to_end)
        self.if_to_else: Mapping[int, int] = dict(control.if_to_else)

    def block_for_op(self, index: int) -> int | None:
        """The block containing an op, or None outside the op stream."""
        if not 0 <= index < self._op_count:
            return None
        return bisect_right(self._starts, index) - 1

    def block_end(self, block: int) -> int:
        """One past the last op of ``block``."""
        following = block + 1
        return (
            self._starts[following] if following < len(self._starts) else self._op_count
        )

    def reachable(self, block: int) -> bool:
        return self.dominance.is_reachable(block)
