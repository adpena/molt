"""A loaded method callable dies when its call returns (HF-1054).

When a method attribute is not a plain function, the load returns the
callable itself, and the call consumes it. CPython releases that callable as
soon as the call returns, and a receiver as soon as its last reference goes.
A conditional receiver reaches the load through a merge; the merge must not
extend either lifetime.
"""

events = []


class Callable:
    def __init__(self, tag):
        self.tag = tag

    def __call__(self, *args, **keywords):
        events.append(f"{self.tag}-called")
        return args, keywords

    def __del__(self):
        events.append(f"{self.tag}-callable-released")


class Receiver:
    def __init__(self, tag):
        self.tag = tag

    @property
    def m(self):
        events.append(f"{self.tag}-lookup")
        return Callable(self.tag)

    def __del__(self):
        events.append(f"{self.tag}-receiver-released")


def argument(tag, value):
    events.append(f"{tag}-argument")
    return value


def mark(tag):
    events.append(f"{tag}-after")


Receiver("positional").m(argument("positional", 1))
mark("positional")
Receiver("keyword").m(key=argument("keyword", 1))
mark("keyword")
print("module", events)
events.clear()


def function_scope():
    Receiver("positional").m(argument("positional", 1))
    mark("positional")
    named = Receiver("named")
    named.m(argument("named", 1))
    mark("named")
    del named
    mark("deleted")


function_scope()
print("function", events)
events.clear()


for choose_left in (True, False):
    (Receiver("left") if choose_left else Receiver("right")).m(
        argument("conditional", choose_left)
    )
    mark("conditional")
print("conditional-receiver", events)
events.clear()


def conditional_in_function(choose_left):
    (Receiver("left") if choose_left else Receiver("right")).m(
        argument("conditional", choose_left)
    )
    mark("conditional")


conditional_in_function(True)
conditional_in_function(False)
print("conditional-in-function", events)
