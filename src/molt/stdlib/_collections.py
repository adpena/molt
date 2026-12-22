"""Native container types behind ``collections``."""

from _intrinsics import require_intrinsic as _require_intrinsic

_count_elements = _require_intrinsic("molt_dict_count_elements")
_tuplegetter = _require_intrinsic("molt_collections_tuplegetter_type")()
defaultdict = _require_intrinsic("molt_collections_defaultdict_type")()
deque = _require_intrinsic("molt_collections_deque_type")()
_deque_iterator = _require_intrinsic("molt_collections_deque_iterator_type")()
_deque_reverse_iterator = _require_intrinsic(
    "molt_collections_deque_reverse_iterator_type"
)()
OrderedDict = _require_intrinsic("molt_collections_ordered_dict_type")()

del _require_intrinsic
