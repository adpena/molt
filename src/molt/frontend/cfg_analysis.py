from __future__ import annotations

from molt.typed_cache import typed_cache

from molt.frontend.lowering.op_kinds_generated import (
    FrontendKinds,
    FrontendOpKind,
)

from collections.abc import Mapping
from dataclasses import dataclass
from enum import IntFlag
from functools import cached_property
from types import MappingProxyType
from typing import Any, Protocol, Sequence

from molt.frontend.lowering.try_regions import try_region_id


_COMPUTE_SUCCESSORS_KINDS_1: frozenset[FrontendOpKind] = frozenset(
    {"LOOP_BREAK_IF_FALSE", "LOOP_BREAK_IF_TRUE"}
)
_COMPUTE_SUCCESSORS_KINDS_2: frozenset[FrontendOpKind] = frozenset({"ret_void", "ret"})


class OpLike(Protocol):
    @property
    def kind(self) -> FrontendOpKind: ...

    args: list[Any]


@dataclass(frozen=True, slots=True)
class BasicBlock:
    id: int
    start: int
    end: int


@dataclass(frozen=True)
class ControlMaps:
    if_to_else: Mapping[int, int]
    if_to_end: Mapping[int, int]
    else_to_end: Mapping[int, int]
    loop_start_to_end: Mapping[int, int]
    loop_end_to_start: Mapping[int, int]
    loop_owner: Mapping[int, int]


class CFGEdgeKind(IntFlag):
    """Coalesced edges retain every execution mode they represent."""

    NORMAL = 1
    EXCEPTION = 2
    RESUME = 4


# Successor construction ORs plain bits per edge and converts each edge once:
# IntFlag arithmetic goes through the enum machinery on every operation.
_NORMAL_EDGE = int(CFGEdgeKind.NORMAL)
_EXCEPTION_EDGE = int(CFGEdgeKind.EXCEPTION)
_RESUME_EDGE = int(CFGEdgeKind.RESUME)
_EDGE_KIND_BY_BITS = tuple(CFGEdgeKind(bits) for bits in range(1 << len(CFGEdgeKind)))


@dataclass(frozen=True, slots=True)
class DominatorTree:
    """Reachable-node dominance with linear retained storage and O(1) queries.

    Successors must be valid dense node IDs in [0, len(successors)). Node IDs
    index immutable immediate-parent and tree-interval tables.
    Entry and unreachable nodes have no immediate parent. Unreachable nodes do
    not dominate anything, including themselves, matching TIR IndexedDominance.
    """

    _parents: tuple[int | None, ...]
    _entered: tuple[int, ...]
    _exited: tuple[int, ...]

    @classmethod
    def compute(
        cls, successors: Sequence[Sequence[int]], entry: int = 0
    ) -> DominatorTree:
        count = len(successors)
        entered = [-1] * count
        exited = [-1] * count
        parents: list[int | None] = [None] * count
        if not 0 <= entry < count:
            return cls(tuple(parents), tuple(entered), tuple(exited))

        # Mark on entry, not when scheduling siblings: a cross-edge may visit
        # a pending sibling first. Both traversals stay off Python's call stack.
        seen = [False] * count
        postorder: list[int] = []
        stack = [(entry, False)]
        while stack:
            node, exiting = stack.pop()
            if exiting:
                postorder.append(node)
            elif not seen[node]:
                seen[node] = True
                stack.append((node, True))
                stack.extend(
                    (child, False)
                    for child in reversed(successors[node])
                    if not seen[child]
                )
        order = list(reversed(postorder))
        positions = [-1] * count
        for index, node in enumerate(order):
            positions[node] = index
        predecessors: list[list[int]] = [[] for _ in order]
        for index, node in enumerate(order):
            for child in successors[node]:
                predecessors[positions[child]].append(index)

        # Cooper-Harvey-Kennedy, as in runtime/molt-ir/src/tir/dominators.rs:
        # intersect immediate-parent paths in reachable reverse-postorder space
        # instead of allocating the complete ancestor set for every CFG block.
        idoms = [-1] * len(order)
        idoms[0] = 0
        changed = True
        while changed:
            changed = False
            for node in range(1, len(order)):
                parent = -1
                for pred in predecessors[node]:
                    if idoms[pred] == -1:
                        continue
                    if parent == -1:
                        parent = pred
                        continue
                    left, right = parent, pred
                    while left != right:
                        while left > right:
                            left = idoms[left]
                        while right > left:
                            right = idoms[right]
                    parent = left
                if parent != idoms[node]:
                    idoms[node] = parent
                    changed = True

        children: list[list[int]] = [[] for _ in order]
        for index in range(1, len(order)):
            parent = idoms[index]
            children[parent].append(index)
            parents[order[index]] = order[parent]
        clock = 0
        stack = [(0, False)]
        while stack:
            index, exiting = stack.pop()
            node = order[index]
            if exiting:
                exited[node] = clock
            else:
                entered[node] = clock
                stack.append((index, True))
                stack.extend((child, False) for child in reversed(children[index]))
            clock += 1
        return cls(tuple(parents), tuple(entered), tuple(exited))

    def is_reachable(self, node: int) -> bool:
        return 0 <= node < len(self._entered) and self._entered[node] >= 0

    def dominates(self, definition: int, usage: int) -> bool:
        return (
            self.is_reachable(definition)
            and self.is_reachable(usage)
            and self._entered[definition] <= self._entered[usage]
            and self._exited[usage] <= self._exited[definition]
        )

    def immediate_dominator(self, node: int) -> int | None:
        return self._parents[node] if 0 <= node < len(self._parents) else None

    def to_wire(self) -> tuple[tuple[int, ...], tuple[int, ...], tuple[int, ...]]:
        """The tree as three dense int tables; an absent parent is -1."""
        return (
            tuple(-1 if parent is None else parent for parent in self._parents),
            self._entered,
            self._exited,
        )

    @classmethod
    def from_wire(
        cls, wire: tuple[Sequence[int], Sequence[int], Sequence[int]]
    ) -> DominatorTree:
        """Rebuild a tree from :meth:`to_wire`, refusing inconsistent tables."""
        parents, entered, exited = wire
        if not len(parents) == len(entered) == len(exited):
            raise ValueError("dominator tables differ in length")
        return cls(
            tuple(None if parent < 0 else parent for parent in parents),
            tuple(entered),
            tuple(exited),
        )


@dataclass(frozen=True)
class CFGGraph:
    """Control flow of one op list. Immutable: ``build_cfg`` gives every op list
    with the same control projection the same graph."""

    blocks: Sequence[BasicBlock]
    op_blocks: tuple[int, ...]
    label_to_block: Mapping[str, int]
    block_entry_label: Mapping[int, str]
    control: ControlMaps
    successors: Mapping[int, Sequence[int]]
    edge_kinds: Mapping[tuple[int, int], CFGEdgeKind]
    predecessors: Mapping[int, Sequence[int]]
    reachable: frozenset[int] | set[int]

    def block_for_op(self, index: int) -> int | None:
        """The block containing an operation, or None outside the op stream.

        Operation identities are dense nonnegative indices. Negative indices
        never use Python's sequence-from-the-end convention.
        """
        return self.op_blocks[index] if 0 <= index < len(self.op_blocks) else None

    def phi_edge_table(self) -> tuple[tuple[tuple[int, int], ...], ...]:
        """Nearest incoming merge edges for every block, in linear storage.

        Structured PHIs may follow END_IF through labels and exception checks.
        A one-predecessor normal continuation preserves the same incoming arm;
        resume/exception entries and joins establish their own edge boundary.
        Resolve chains iteratively once, rather than walk them for each PHI.
        """
        structured: dict[int, tuple[tuple[int, int], ...]] = {}
        for condition, end in self.control.if_to_end.items():
            target = self.op_blocks[end]
            predecessors = self.predecessors.get(target, ())
            otherwise = self.control.if_to_else.get(condition)
            if otherwise is not None:
                then_arm = self.op_blocks[otherwise]
                ordered = [then_arm, *(p for p in predecessors if p != then_arm)]
            else:
                else_arm = self.op_blocks[condition]
                ordered = [*(p for p in predecessors if p != else_arm), else_arm]
            if len(ordered) == len(predecessors) and set(ordered) == set(predecessors):
                structured[target] = tuple(
                    (predecessor, target) for predecessor in ordered
                )
        resolved: list[tuple[tuple[int, int], ...] | None] = [None] * len(self.blocks)
        for start in range(len(self.blocks)):
            node = start
            path: list[int] = []
            seen: set[int] = set()
            while resolved[node] is None:
                predecessors = self.predecessors.get(node, ())
                if node == 0 or node in seen:
                    edges: tuple[tuple[int, int], ...] = ()
                    break
                if len(predecessors) != 1 or not (
                    self.edge_kinds.get((predecessors[0], node), CFGEdgeKind(0))
                    & CFGEdgeKind.NORMAL
                ):
                    edges = structured.get(
                        node, tuple((predecessor, node) for predecessor in predecessors)
                    )
                    break
                seen.add(node)
                path.append(node)
                node = predecessors[0]
            else:
                found = resolved[node]
                assert found is not None
                edges = found
            resolved[node] = edges
            for member in path:
                resolved[member] = edges
        result: list[tuple[tuple[int, int], ...]] = []
        for resolved_edges in resolved:
            assert resolved_edges is not None
            result.append(resolved_edges)
        return tuple(result)

    # Dominance is derived on first use: most graphs a pass round builds are
    # never asked a dominance query. Shared CFGs retain one immutable tree.
    @cached_property
    def dominance(self) -> DominatorTree:
        return DominatorTree.compute(
            tuple(self.successors[index] for index in range(len(self.successors)))
        )


def _collect_control_maps(kinds: Sequence[FrontendOpKind]) -> ControlMaps:
    if_stack: list[int] = []
    if_to_else: dict[int, int] = {}
    if_to_end: dict[int, int] = {}
    else_to_end: dict[int, int] = {}

    loop_stack: list[int] = []
    loop_start_to_end: dict[int, int] = {}
    loop_end_to_start: dict[int, int] = {}
    loop_owner: dict[int, int] = {}

    for idx, kind in enumerate(kinds):
        if loop_stack:
            loop_owner[idx] = loop_stack[-1]
        if kind == FrontendKinds.IF:
            if_stack.append(idx)
        elif kind == FrontendKinds.ELSE:
            if if_stack:
                if_to_else[if_stack[-1]] = idx
        elif kind == FrontendKinds.END_IF:
            if if_stack:
                if_idx = if_stack.pop()
                if_to_end[if_idx] = idx
                else_idx = if_to_else.get(if_idx)
                if else_idx is not None:
                    else_to_end[else_idx] = idx
        elif kind == FrontendKinds.LOOP_START:
            loop_stack.append(idx)
            loop_owner[idx] = idx
        elif kind == FrontendKinds.LOOP_END:
            if loop_stack:
                start_idx = loop_stack.pop()
                loop_start_to_end[start_idx] = idx
                loop_end_to_start[idx] = start_idx

    return ControlMaps(
        if_to_else=MappingProxyType(if_to_else),
        if_to_end=MappingProxyType(if_to_end),
        else_to_end=MappingProxyType(else_to_end),
        loop_start_to_end=MappingProxyType(loop_start_to_end),
        loop_end_to_start=MappingProxyType(loop_end_to_start),
        loop_owner=MappingProxyType(loop_owner),
    )


def _build_basic_blocks(
    kinds: Sequence[FrontendOpKind], operands: Mapping[int, str | None]
) -> tuple[list[BasicBlock], tuple[int, ...], dict[str, int], dict[int, str]]:
    if not kinds:
        return [], (), {}, {}

    leader_kinds: set[FrontendOpKind] = {
        "IF",
        "ELSE",
        "END_IF",
        "LOOP_START",
        "LOOP_END",
        "LOOP_BREAK",
        "LOOP_BREAK_IF_TRUE",
        "LOOP_BREAK_IF_FALSE",
        "LOOP_CONTINUE",
        "TRY_START",
        "TRY_END",
        "JUMP",
        "ret",
        "ret_void",
        "RAISE",
        "LABEL",
        "STATE_LABEL",
        "STATE_SWITCH",
        "STATE_YIELD",
        "STATE_TRANSITION",
        "CHECK_EXCEPTION",
    }
    split_after_kinds = leader_kinds

    leaders: set[int] = {0}
    for idx, kind in enumerate(kinds):
        if kind in leader_kinds:
            leaders.add(idx)
        if kind in split_after_kinds and idx + 1 < len(kinds):
            leaders.add(idx + 1)

    leader_list = sorted(leaders)
    blocks: list[BasicBlock] = []
    for block_idx, start in enumerate(leader_list):
        end = (
            leader_list[block_idx + 1]
            if block_idx + 1 < len(leader_list)
            else len(kinds)
        )
        blocks.append(BasicBlock(id=block_idx, start=start, end=end))

    op_blocks: list[int] = []
    for block in blocks:
        op_blocks.extend([block.id] * (block.end - block.start))

    label_to_block: dict[str, int] = {}
    block_entry_label: dict[int, str] = {}
    for block in blocks:
        if kinds[block.start] in _LABEL_KINDS:
            label = operands[block.start]
            if label is not None:
                label_to_block[label] = block.id
                block_entry_label[block.id] = label

    return blocks, tuple(op_blocks), label_to_block, block_entry_label


def _compute_successors(
    *,
    kinds: Sequence[FrontendOpKind],
    operands: Mapping[int, str | None],
    blocks: list[BasicBlock],
    op_blocks: tuple[int, ...],
    label_to_block: dict[str, int],
    control: ControlMaps,
) -> tuple[dict[int, list[int]], dict[tuple[int, int], CFGEdgeKind]]:
    successors: dict[int, list[int]] = {block.id: [] for block in blocks}
    edge_bits: dict[tuple[int, int], int] = {}
    if not blocks:
        return successors, {}

    # Collect resume-target blocks: blocks immediately following a STATE_YIELD.
    # These are only reachable via STATE_SWITCH dispatch, not via normal
    # fall-through from the STATE_YIELD block.
    state_yield_resume_blocks: list[int] = []
    for block in blocks:
        for idx in range(block.start, block.end):
            if kinds[idx] == FrontendKinds.STATE_YIELD and idx + 1 < len(kinds):
                resume_block = op_blocks[idx + 1]
                state_yield_resume_blocks.append(resume_block)
    # Also collect STATE_LABEL blocks as resume targets (for async state machines).
    for block in blocks:
        if kinds[block.start] == FrontendKinds.STATE_LABEL:
            state_yield_resume_blocks.append(block.id)

    def add_succ(block_id: int, succ: int | None, kind: int = _NORMAL_EDGE) -> None:
        if succ is None:
            return
        if succ < 0 or succ >= len(blocks):
            return
        if succ not in successors[block_id]:
            successors[block_id].append(succ)
        edge = (block_id, succ)
        edge_bits[edge] = edge_bits.get(edge, 0) | kind

    def block_for_index(idx: int | None) -> int | None:
        if idx is None or not 0 <= idx < len(op_blocks):
            return None
        return op_blocks[idx]

    for block in blocks:
        block_id = block.id
        if block.start >= block.end:
            continue
        op_idx = block.end - 1
        kind = kinds[op_idx]
        next_block = block_id + 1 if block_id + 1 < len(blocks) else None

        if kind == FrontendKinds.JUMP:
            add_succ(block_id, label_to_block.get(operands[op_idx]))
            continue
        if kind == FrontendKinds.IF:
            add_succ(block_id, next_block)
            false_idx = control.if_to_else.get(op_idx)
            if false_idx is not None:
                # The IF's false branch should target the first op AFTER the
                # ELSE marker (the actual else-content), not the ELSE marker
                # block itself.  The ELSE marker terminates the then-path and
                # jumps to END_IF; it must not be the entry point for the
                # else-path, otherwise the else-content block has no predecessor
                # and becomes unreachable.
                add_succ(block_id, block_for_index(false_idx + 1))
            else:
                false_idx = control.if_to_end.get(op_idx)
                add_succ(block_id, block_for_index(false_idx))
            continue
        if kind == FrontendKinds.ELSE:
            end_if_idx = control.else_to_end.get(op_idx)
            # Target the END_IF block itself (not end_if_idx + 1) — END_IF
            # is a block leader so it starts its own block which falls through
            # to the merge point.  Using end_if_idx + 1 produces an out-of-
            # bounds index when END_IF is the last op, silently giving the
            # ELSE block zero successors and making the else-content block
            # unreachable.  That breaks liveness and allows the CSE/DCE to
            # incorrectly eliminate ops inside else branches.
            add_succ(block_id, block_for_index(end_if_idx))
            continue
        if kind == FrontendKinds.LOOP_BREAK:
            owner = control.loop_owner.get(op_idx)
            end_idx = (
                control.loop_start_to_end.get(owner) if owner is not None else None
            )
            exit_idx = None if end_idx is None else end_idx + 1
            add_succ(block_id, block_for_index(exit_idx))
            continue
        if kind in _COMPUTE_SUCCESSORS_KINDS_1:
            add_succ(block_id, next_block)
            owner = control.loop_owner.get(op_idx)
            end_idx = (
                control.loop_start_to_end.get(owner) if owner is not None else None
            )
            exit_idx = None if end_idx is None else end_idx + 1
            add_succ(block_id, block_for_index(exit_idx))
            continue
        if kind == FrontendKinds.LOOP_CONTINUE:
            owner = control.loop_owner.get(op_idx)
            add_succ(block_id, block_for_index(owner))
            continue
        if kind == FrontendKinds.LOOP_END:
            add_succ(block_id, next_block)
            add_succ(block_id, block_for_index(control.loop_end_to_start.get(op_idx)))
            continue
        if kind == FrontendKinds.TRY_START:
            add_succ(block_id, next_block)
            # Region markers describe path-local custody, not textual brackets.
            # Keep handler reachability conservative until shared TIR exception
            # analysis can prove the actual exceptional edges.
            add_succ(block_id, label_to_block.get(operands[op_idx]), _EXCEPTION_EDGE)
            continue
        if kind == FrontendKinds.CHECK_EXCEPTION:
            add_succ(block_id, next_block)
            add_succ(block_id, label_to_block.get(operands[op_idx]), _EXCEPTION_EDGE)
            continue
        if kind in _COMPUTE_SUCCESSORS_KINDS_2:
            continue
        if kind == FrontendKinds.RAISE:
            # molt's exception model lowers `raise` to "set the pending
            # exception flag and CONTINUE" (the native/WASM/LLVM `raise` op calls
            # `molt_raise` and falls through — it does NOT branch). The frontend
            # always emits the routing immediately after a raise
            # (`CHECK_EXCEPTION <handler>; JUMP <handler>` via `_emit_raise_exit`)
            # and the backends transfer control to the handler THROUGH those ops,
            # not through any implicit edge. Modelling `raise` as a hard CFG
            # terminator (no successors) makes that routing unreachable, so SCCP/
            # DCE prune it — orphaning a handler that the body can only reach
            # after raising (e.g. a try body whose sole statement is `raise`) and
            # silently dropping the `except` clause. The fall-through edge mirrors
            # the real lowering and keeps the explicit routing live.
            add_succ(block_id, next_block)
            continue
        if kind == FrontendKinds.STATE_YIELD:
            # STATE_YIELD suspends the generator (returns to caller).
            # The block after it is only reachable via STATE_SWITCH on
            # the next call to next()/send()/throw(), NOT via fall-through.
            # Treat it like a return (no successors).
            continue
        if kind == FrontendKinds.STATE_SWITCH:
            # STATE_SWITCH dispatches to any resume block in the function:
            # blocks after STATE_YIELD ops and STATE_LABEL blocks.
            add_succ(block_id, next_block, _RESUME_EDGE)
            for resume_block in state_yield_resume_blocks:
                add_succ(block_id, resume_block, _RESUME_EDGE)
            continue

        add_succ(block_id, next_block)

    return successors, {
        edge: _EDGE_KIND_BY_BITS[bits] for edge, bits in edge_bits.items()
    }


def _compute_predecessors(successors: dict[int, list[int]]) -> dict[int, list[int]]:
    predecessors: dict[int, list[int]] = {block_id: [] for block_id in successors}
    for block_id, succs in successors.items():
        for succ in succs:
            if succ not in predecessors:
                predecessors[succ] = []
            if block_id not in predecessors[succ]:
                predecessors[succ].append(block_id)
    return predecessors


def _reachable_blocks(successors: dict[int, list[int]]) -> set[int]:
    if not successors:
        return set()
    seen: set[int] = set()
    stack = [0]
    while stack:
        block_id = stack.pop()
        if block_id in seen:
            continue
        seen.add(block_id)
        for succ in successors.get(block_id, []):
            if succ not in seen:
                stack.append(succ)
    return seen


# The CFG reads every op's kind and the first operand of these kinds only. The
# projection carries exactly that, so it is both the builder's sole input and
# the key under which equal op lists share one graph.
_LABEL_KINDS: frozenset[FrontendOpKind] = frozenset({"LABEL", "STATE_LABEL"})
_CONTROL_TRANSFER_OPERAND_KINDS: frozenset[FrontendOpKind] = frozenset(
    {"JUMP", "CHECK_EXCEPTION", "TRY_START"}
)
_OPERAND_KINDS: frozenset[FrontendOpKind] = (
    _LABEL_KINDS | _CONTROL_TRANSFER_OPERAND_KINDS
)

_ControlProjection = tuple[
    tuple[FrontendOpKind, ...], tuple[tuple[int, str | None], ...]
]


def _control_operand(op: OpLike) -> str | None:
    """The label an operand-reading op contributes, spelled as the CFG uses it."""
    if op.kind in _LABEL_KINDS:
        # An operand-less label names no block.
        return str(op.args[0]) if op.args else None
    if op.kind == FrontendKinds.TRY_START:
        handler = try_region_id(op)
        return str(handler) if handler is not None else ""
    return str(op.args[0]) if op.args else ""


def _control_projection(ops: Sequence[OpLike]) -> _ControlProjection:
    kinds = tuple([op.kind for op in ops])
    operands = tuple(
        (index, _control_operand(op))
        for index, op in enumerate(ops)
        if op.kind in _OPERAND_KINDS
    )
    return kinds, operands


def build_cfg(ops: Sequence[OpLike]) -> CFGGraph:
    """The CFG of ``ops``.

    Language-lowering consumers can query the same control flow with different
    value payloads, so graphs are shared by control projection.
    """
    return _cfg_for_projection(_control_projection(ops))


@typed_cache(maxsize=128)
def _cfg_for_projection(projection: _ControlProjection) -> CFGGraph:
    kinds, operand_items = projection
    operands = dict(operand_items)
    control = _collect_control_maps(kinds)
    blocks, op_blocks, label_to_block, block_entry_label = _build_basic_blocks(
        kinds, operands
    )
    successors, edge_kinds = _compute_successors(
        kinds=kinds,
        operands=operands,
        blocks=blocks,
        op_blocks=op_blocks,
        label_to_block=label_to_block,
        control=control,
    )
    predecessors = _compute_predecessors(successors)
    reachable = _reachable_blocks(successors)
    return CFGGraph(
        blocks=tuple(blocks),
        op_blocks=op_blocks,
        label_to_block=MappingProxyType(label_to_block),
        block_entry_label=MappingProxyType(block_entry_label),
        control=control,
        successors=MappingProxyType(
            {block: tuple(targets) for block, targets in successors.items()}
        ),
        edge_kinds=MappingProxyType(edge_kinds),
        predecessors=MappingProxyType(
            {block: tuple(sources) for block, sources in predecessors.items()}
        ),
        reachable=frozenset(reachable),
    )
