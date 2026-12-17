"""OwnershipLoweringMixin: canonical RC operation construction."""

from __future__ import annotations

from collections.abc import Sequence

from molt.frontend._types import MoltOp, MoltValue
from molt.frontend._mixin_base import GeneratorMixinBase
from molt.target_python_policy import TargetPythonFeature, target_python_has


class OwnershipLoweringMixin(GeneratorMixinBase):
    def _emit_custody_end(self, value: MoltValue | None) -> None:
        """State that Python's reference to ``value`` ends here.

        This is a custody end, not a release: drop insertion reads it as the
        value's lexical boundary and places the release (HF-492).
        """
        if value is None or value.name == "none":
            return
        self.emit(MoltOp(kind="CUSTODY_END", args=[value], result=MoltValue("none")))


    def _emit_removed_frame_slot_open(self, slot: str) -> None:
        """Open a removed frame's target slot before its loop: it starts
        unbound, which the replay reads as holding nothing (``None``)."""
        empty = MoltValue(self.next_var(), type_hint="None")
        self.emit(MoltOp(kind="CONST_NONE", args=[], result=empty))
        self.emit(
            MoltOp(
                kind="STORE_VAR",
                args=[empty],
                result=MoltValue("none"),
                metadata={"var": slot},
            )
        )

    def _emit_removed_frame_slot_load(self, slot: str) -> MoltValue:
        value = MoltValue(self.next_var(), type_hint="Any")
        self.emit(
            MoltOp(kind="LOAD_VAR", args=[], result=value, metadata={"var": slot})
        )
        return value

    def _emit_removed_frame_slot_bind(self, slot: str, value: MoltValue) -> None:
        """STORE_FAST into a removed frame's target slot: the slot takes the
        new item, then its previous item's custody ends."""
        previous = self._emit_removed_frame_slot_load(slot)
        self.emit(
            MoltOp(
                kind="STORE_VAR",
                args=[value],
                result=MoltValue("none"),
                metadata={"var": slot},
            )
        )
        self._emit_custody_end(previous)

    def _emit_removed_frame_exit(
        self,
        *,
        outer: MoltValue,
        target_slots: Sequence[str],
        stack: Sequence[MoltValue] = (),
        popped: Sequence[MoltValue] = (),
    ) -> None:
        """Replay the clear of a generator frame that a rewrite removed, at
        one exit of the rewritten code (design 20, 1.7).

        The frame's slots are ``outer`` (its ``.0``) and then ``target_slots``
        (its target bindings, read here); ``stack`` holds the references on
        its evaluation stack at this exit, bottom to top; ``popped`` the
        references the exit pops before the frame clears (an exhausted ``for``
        loop pops its iterator). CPython drops ``popped``, then clears the
        stack and the slots in the target's direction. One object may sit in
        several of these places; each Molt value is one reference, so its
        custody ends at its last place in that sequence.
        """
        targets = [self._emit_removed_frame_slot_load(slot) for slot in target_slots]
        slots = [outer, *targets]
        if target_python_has(
            self.target_python, TargetPythonFeature.FRAME_CLEAR_DESCENDING
        ):
            cleared = [*popped, *reversed(stack), *reversed(slots)]
        else:
            cleared = [*popped, *slots, *stack]
        last: dict[str, int] = {}
        values: dict[str, MoltValue] = {}
        for index, value in enumerate(cleared):
            last[value.name] = index
            values[value.name] = value
        for name in sorted(last, key=last.__getitem__):
            self._emit_custody_end(values[name])
