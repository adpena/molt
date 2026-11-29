"""An unrolled loop over a built tuple keeps each item alive while it reads it.

A tuple holds the only reference to an item built inside its display. After
the loop is unrolled, each copy must take its item from the live tuple, so a
finalizer runs only when the item's last name goes away, as in CPython.
"""


class Value:
    def __init__(self, label):
        self.label = label

    def __del__(self):
        print("del", self.label)


def comprehension_item():
    item = Value("outer item")
    labels = [item.label for item in (Value("inner item"),)]
    print(labels)
    print(item.label)


def loop_items():
    seen = []
    for value in (Value("first"), Value("second")):
        seen.append(value.label)
    print(seen)


def items_outlive_the_tuple():
    kept = []
    for value in (Value("a"), Value("b"), Value("c")):
        kept.append(value)
    print([v.label for v in kept])
    del kept
    print("released")


comprehension_item()
loop_items()
items_outlive_the_tuple()
print("done")
