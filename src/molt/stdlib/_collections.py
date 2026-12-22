# Shim churn audit: 0 intrinsic-direct / 1 total exports (class-based, no pure-forwarding shims)
"""Intrinsic-backed ``_collections`` helpers for Molt.

The module mirrors CPython's public `_collections` surface:
`deque`, `defaultdict`, and `OrderedDict`.
"""

from __future__ import annotations

from _intrinsics import require_intrinsic as _require_intrinsic

__all__ = ["OrderedDict"]

_count_elements = _require_intrinsic("molt_dict_count_elements")
_tuplegetter = _require_intrinsic("molt_collections_tuplegetter_type")()
defaultdict = _require_intrinsic("molt_collections_defaultdict_type")()
deque = _require_intrinsic("molt_collections_deque_type")()
_deque_iterator = _require_intrinsic("molt_collections_deque_iterator_type")()
_deque_reverse_iterator = _require_intrinsic(
    "molt_collections_deque_reverse_iterator_type"
)()

OrderedDict = _require_intrinsic("molt_collections_ordered_dict_type")()

globals().pop("_require_intrinsic", None)
