"""OwnershipLoweringMixin: canonical RC operation construction."""

from __future__ import annotations


from molt.frontend._types import MoltOp, MoltValue
from molt.frontend._mixin_base import GeneratorMixinBase


class OwnershipLoweringMixin(GeneratorMixinBase):
    def _emit_custody_end(self, value: MoltValue | None) -> None:
        """State that Python's reference to ``value`` ends here.

        This is a custody end, not a release: drop insertion reads it as the
        value's lexical boundary and places the release (HF-492).
        """
        if value is None or value.name == "none":
            return
        self.emit(MoltOp(kind="DEL_BOUNDARY", args=[value], result=MoltValue("none")))
