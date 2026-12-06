"""A comprehension variable holds its element until the next binding or the end.

PEP 709 inlines list, set and dict comprehensions in every scope. The loop
variable is a hidden local of the enclosing code: binding the next element
releases the previous one, and the comprehension's exit releases the last.
Module code and class bodies have no frame slots, so they exercise the
compiler's own slot for that hidden local.
"""

events = []


class Element:
    def __init__(self, tag):
        self.tag = tag

    def __del__(self):
        events.append(f"release-{self.tag}")


class Announcing:
    """Records each next(), so the trace shows when the previous element dies."""

    def __init__(self, tags):
        self.tags = list(tags)

    def __iter__(self):
        return self

    def __next__(self):
        if not self.tags:
            events.append("exhausted")
            raise StopIteration
        tag = self.tags.pop(0)
        events.append(f"next-{tag}")
        return Element(tag)


def use(element):
    events.append(f"use-{element.tag}")
    return element.tag


module_tags = [use(item) for item in Announcing("ab")]
events.append("module-after")
assert module_tags == ["a", "b"], module_tags
print("module", events)
events.clear()

module_set = {use(item) for item in Announcing("ab")}
events.append("module-set-after")
assert module_set == {"a", "b"}, module_set
print("module-set", events)
events.clear()

module_dict = {use(item): 0 for item in Announcing("ab")}
events.append("module-dict-after")
assert module_dict == {"a": 0, "b": 0}, module_dict
print("module-dict", events)
events.clear()


class Body:
    tags = [use(item) for item in Announcing("ab")]
    events.append("class-after")


assert Body.tags == ["a", "b"], Body.tags
print("class", events)
events.clear()


def function_scope():
    tags = [use(item) for item in Announcing("ab")]
    events.append("function-after")
    return tags


assert function_scope() == ["a", "b"]
print("function", events)
events.clear()


class Failing(Announcing):
    """Raises from the second next(), with the first element still bound."""

    def __next__(self):
        if len(self.tags) == 1:
            events.append("next-raises")
            raise KeyError(self.tags[0])
        return super().__next__()


try:
    [use(item) for item in Failing("ab")]
except KeyError:
    events.append("handled")
print("module-next-raises", events)
events.clear()


def refuse(tag):
    # Takes the tag, not the element: a traceback keeps the failing frame's
    # locals, which would hold the element past the handler.
    events.append(f"refuse-{tag}")
    if tag == "b":
        raise ValueError(tag)
    return tag


try:
    [refuse(item.tag) for item in Announcing("abc")]
except ValueError:
    events.append("handled")
print("module-element-raises", events)
events.clear()


nested = [[use(inner) for inner in Announcing(outer.tag * 2)] for outer in Announcing("xy")]
events.append("nested-after")
assert nested == [["x", "x"], ["y", "y"]], nested
print("module-nested", events)
events.clear()


# A comprehension inside a loop runs its scope again. Its first binding
# replaces nothing on the first round and the previous round's exit value on
# the next.
for round_tag in ("p", "q"):
    events.append(f"round-{round_tag}")
    round_tags = [use(item) for item in Announcing(round_tag * 2)]
    events.append(f"round-{round_tag}-after")
print("module-outer-loop", events)
events.clear()


# An element expression that raises inside a loop: each round's handler runs
# after that round's element is released, and the next round starts clean.
for round_tag in ("a", "b"):
    events.append(f"round-{round_tag}")
    try:
        [refuse(item.tag) for item in Announcing("a" + round_tag + "b")]
    except ValueError:
        events.append(f"handled-{round_tag}")
print("module-outer-loop-raises", events)
events.clear()


class LoopingBody:
    for round_tag in ("p", "q"):
        events.append(f"round-{round_tag}")
        round_tags = [use(item) for item in Announcing(round_tag)]
        events.append(f"round-{round_tag}-after")


print("class-outer-loop", events)
events.clear()
