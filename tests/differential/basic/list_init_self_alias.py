"""The base list initializer clears before consuming its source."""

import sys


class ListSource(list):
    def __iter__(self):
        print("iterator length", list.__len__(self))
        return iter((47,))


class FailingListSource(list):
    def __iter__(self):
        print("failing iterator length", list.__len__(self))
        yield 53
        raise ValueError("after first item")


legacy = sys.version_info < (3, 13)

exact = [9]
assert list.__init__(exact, exact) is None
assert exact == []
print("exact alias", exact)

same = ListSource()
list.append(same, 9)
assert list.__init__(same, same) is None
assert list.__getitem__(same, slice(None)) == ([47] if legacy else [])
print("subclass alias", same)

source = ListSource()
list.append(source, 11)
distinct = ListSource()
list.append(distinct, 9)
assert list.__init__(distinct, source) is None
assert list.__getitem__(distinct, slice(None)) == [47]
assert list.__getitem__(source, slice(None)) == [11]
print("distinct subclass source", distinct, source)

failing = FailingListSource()
list.append(failing, 9)
raised = False
try:
    list.__init__(failing, failing)
except ValueError as exc:
    assert str(exc) == "after first item"
    raised = True
assert raised == legacy
assert list.__getitem__(failing, slice(None)) == []
print("failing subclass alias", raised, failing)


for operation in (list.extend, list.__iadd__):
    same_extension = ListSource()
    list.append(same_extension, 9)
    returned = operation(same_extension, same_extension)
    assert returned is (None if operation is list.extend else same_extension)
    assert list.__getitem__(same_extension, slice(None)) == (
        [9, 47] if legacy else [9, 9]
    )
    print(operation.__name__, same_extension)


finalized = []
finalizer_target = []


class RetiredItem:
    def __init__(self, item):
        self.item = item

    def __del__(self):
        finalized.append(tuple(finalizer_target))
        finalizer_target.append(self.item)


finalizer_target.extend((RetiredItem(1), RetiredItem(2)))
assert list.__init__(finalizer_target, finalizer_target) is None
assert finalized == [(), (2,)]
assert finalizer_target == [2, 1, 2, 1]
print("finalizer repopulates", finalized, finalizer_target)


class EarlyTypeError(list):
    def __iter__(self):
        raise TypeError("first admission")


early = EarlyTypeError()
list.append(early, 9)
try:
    list.__init__(early, early)
except TypeError as exc:
    assert legacy and str(exc) == "argument must be iterable"
else:
    assert not legacy
assert list.__getitem__(early, slice(None)) == []


events = []


class Item:
    def __del__(self):
        events.append("item")
        list.append(active_receiver, "item finalized")


class SecondIterator:
    def __next__(self):
        if "next" in events:
            events.append("raise")
            raise TypeError("second next")
        events.append("next")
        return Item()

    def __del__(self):
        events.append("second del")


class FirstIterator:
    def __iter__(self):
        events.append("second iter")
        return SecondIterator()

    def __next__(self):
        raise AssertionError("advanced the first iterator")

    def __length_hint__(self):
        events.append("first hint")
        return 1

    def __del__(self):
        events.append("first del")


class IndirectSource(list):
    def __iter__(self):
        events.append("first iter")
        return FirstIterator()

    def __len__(self):
        raise AssertionError("consulted the source's length hint")


for operation in (list.extend, list.__iadd__, list.__init__):
    active_receiver = IndirectSource()
    list.append(active_receiver, 9)
    events.clear()
    try:
        operation(active_receiver, active_receiver)
    except TypeError as exc:
        assert legacy and str(exc) == "second next"
    else:
        assert not legacy
    if legacy:
        assert events == [
            "first iter", "second iter", "first hint", "next", "raise",
            "item", "first del", "second del",
        ]
        assert list.__getitem__(active_receiver, slice(None)) == (
            ["item finalized"] if operation is list.__init__ else [9, "item finalized"]
        )
    else:
        assert events == []
        assert list.__getitem__(active_receiver, slice(None)) == (
            [] if operation is list.__init__ else [9, 9]
        )
    print(operation.__name__, "iterator retirement", events, active_receiver)
