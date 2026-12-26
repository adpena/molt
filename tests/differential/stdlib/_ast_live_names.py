"""Purpose: `AST` reads `_fields`, `_attributes` and its own type from live objects, in CPython's order."""

import _ast
import _warnings
import gc
import sys

# `warnings` needs `re`. A filter makes each warning an exception.
_warnings.filters.insert(0, ("error", None, DeprecationWarning, None, 0))
VERSION = sys.version_info[:2]


def attempt(label, call):
    try:
        result = call()
    except SystemError:
        # CPython adds the file and the line of its own source.
        print(label, "SystemError")
    except Exception as error:
        print(label, type(error).__name__, ascii(str(error)))
    else:
        print(label, ascii(result))


# Each kind of object that can stand for a list of names.


class Sized:
    def __len__(self):
        return 1


class Item:
    def __getitem__(self, index):
        if index:
            raise IndexError
        return "a"


class Iterable:
    def __iter__(self):
        return iter(["a"])


class Both(Sized, Item):
    pass


class SizedIterable(Sized, Iterable):
    pass


class Negative(Item):
    def __len__(self):
        return -1


class Container(Both):
    def __contains__(self, name):
        return name == "zz"


class OddTuple(tuple):
    def __len__(self):
        return 1

    def __getitem__(self, index):
        return "q"

    def __contains__(self, name):
        return name == "zz"


class OddList(list):
    def __len__(self):
        return 1

    def __getitem__(self, index):
        return "q"


class OddDict(dict):
    pass


def generator():
    yield "a"


KINDS = {
    "str": lambda: "name",
    "short str": lambda: "a",
    "bytes": lambda: b"a",
    "bytearray": lambda: bytearray(b"a"),
    "memoryview": lambda: memoryview(b"a"),
    "dict": lambda: {"a": 1},
    "dict subclass": lambda: OddDict(a=1),
    "mapping proxy": lambda: vars(type("Empty", (), {})),
    "keys": lambda: {"a": 1}.keys(),
    "set": lambda: {"a"},
    "frozenset": lambda: frozenset({"a"}),
    "generator": generator,
    "iterator": lambda: iter(["a"]),
    "list": lambda: ["a"],
    "range": lambda: range(1),
    "int": lambda: 5,
    "None": lambda: None,
    "type": lambda: int,
    "sized": Sized,
    "item": Item,
    "iterable": Iterable,
    "both": Both,
    "sized iterable": SizedIterable,
    "negative": Negative,
    "container": Container,
    "odd tuple": lambda: OddTuple(("a", "b")),
    "odd list": lambda: OddList(["a", "b"]),
}
TYPES = dict.fromkeys(("a", "q", "name", "n", "m", "e"), int | None)


def shape(fields, attributes=()):
    return type(
        "Shape",
        (_ast.AST,),
        {"_fields": fields, "_attributes": attributes, "_field_types": TYPES},
    )


for kind, make in KINDS.items():
    attempt(f"{kind}: no value", lambda: vars(shape(make())()))
    attempt(f"{kind}: one value", lambda: vars(shape(make())(1)))
    attempt(f"{kind}: three values", lambda: vars(shape(make())(1, 2, 3)))
    for name in ("a", "name", "zz"):
        attempt(f"{kind}: {name}=", lambda: vars(shape(make())(**{name: 1})))
        attempt(f"{kind}: value and {name}=", lambda: vars(shape(make())(1, **{name: 1})))
        attempt(f"{kind}: attribute {name}=", lambda: vars(shape((), make())(**{name: 1})))
    node = shape(())(a=1) if VERSION < (3, 13) else shape((), ("a",))(a=1)
    cls = type(node)

    def with_names(fields, attributes, call):
        cls._fields, cls._attributes = fields, attributes
        return call()

    attempt(
        f"{kind}: reduce",
        lambda: with_names(make(), (), lambda: node.__reduce__()[1:]),
    )
    if VERSION >= (3, 14):
        attempt(f"{kind}: repr", lambda: with_names(make(), (), lambda: repr(node)))
        for changes in ({}, {"a": 3}):
            replaced = lambda: vars(node.__replace__(**changes))
            attempt(f"{kind}: replace {changes}", lambda: with_names(make(), (), replaced))
            attempt(
                f"{kind}: replace attribute {changes}",
                lambda: with_names((), make(), replaced),
            )


# The order of the reads.

log = []


class Names:
    def __init__(self, tag, names):
        self.tag = tag
        self.names = names

    def __len__(self):
        log.append(f"{self.tag}.len")
        return len(self.names)

    def __getitem__(self, index):
        log.append(f"{self.tag}[{index}]")
        return self.names[index]

    def __contains__(self, name):
        log.append(f"{name} in {self.tag}")
        return name in self.names


class Meta(type):
    types = {"a": int | None, "b": int | None}

    @property
    def _fields(cls):
        log.append("_fields")
        return Names("fields", ("a", "b"))

    @property
    def _attributes(cls):
        log.append("_attributes")
        return Names("attributes", ("z",))

    @property
    def _field_types(cls):
        log.append("_field_types")
        return Meta.types


class Logged(_ast.AST, metaclass=Meta):
    def __setattr__(self, name, value):
        log.append(f"set {name}")
        object.__setattr__(self, name, value)

    @property
    def __dict__(self):
        log.append("__dict__")
        return {"a": 1, "z": 2}


def ordered(label, call):
    log.clear()
    attempt(label, call)
    print(log)


ordered("order: no value", lambda: Logged() and None)
ordered("order: values", lambda: Logged(1, 2) and None)
ordered("order: keywords", lambda: Logged(1, b=2, z=3) and None)
ordered("order: twice", lambda: Logged(1, a=2))
ordered("order: too many", lambda: Logged(1, 2, 3))
logged = Logged()
ordered("order: reduce", lambda: logged.__reduce__()[1:])
if VERSION >= (3, 14):
    ordered("order: replace", lambda: logged.__replace__() and None)
    ordered("order: replace names", lambda: logged.__replace__(b=2, z=4) and None)
    ordered("order: replace unknown", lambda: logged.__replace__(q=2))
    ordered("order: repr", lambda: repr(logged))
if VERSION >= (3, 15):
    Meta.types = {"a": int, "b": int}
    ordered("order: missing two", lambda: Logged())
    ordered("order: missing one", lambda: Logged(1))


# A class without `_fields`.


class Absent(type):
    @property
    def _fields(cls):
        raise AttributeError("no names")


class Nameless(_ast.AST, metaclass=Absent):
    pass


nameless = Nameless.__new__(Nameless)
attempt("no names: init", lambda: nameless.__init__())
attempt("no names: reduce", lambda: nameless.__reduce__()[1:])
if VERSION >= (3, 14):
    attempt("no names: repr", lambda: repr(nameless))
    attempt("no names: replace", lambda: nameless.__replace__())


# A callback that gives the node another type and frees the old one.


class Other(_ast.AST):
    _fields = ("a", "b")
    _attributes = ("z",)
    _field_types = {"a": int | None, "b": int | None}

    def __setattr__(self, name, value):
        gc.collect()
        super().__setattr__(name, value)


class CollectingName(str):
    def __hash__(self):
        gc.collect()
        return str.__hash__(self)


def change(node, value=None):
    node.__class__ = Other
    gc.collect()
    return {"a": 1, "b": 2}


def old(**namespace):
    cls = type("Old", (_ast.AST,), {"_attributes": (), "_field_types": TYPES, **namespace})
    return cls.__new__(cls)


def reduced():
    cls, *rest = old(
        _fields=(CollectingName("a"),), __dict__=property(change)
    ).__reduce__()
    return cls.__name__, rest


def initialized(*values, **keywords):
    node = old(_fields=("a", "b"), a=property(None, change))
    node.__init__(*values, **keywords)
    return type(node).__name__, vars(node)


attempt("new type: reduce", reduced)
attempt("new type: init", lambda: initialized(1, 2, z=3))
attempt("new type: init twice", lambda: initialized(1, 2, b=3))


class ChangingFilter:
    """Changes the type of the node at the first warning, and matches the second."""

    def __init__(self, node):
        self.node = node
        self.seen = []

    def match(self, text):
        self.seen.append(text)
        if len(self.seen) == 1:
            change(self.node)
        return len(self.seen) == 2


if VERSION < (3, 15):
    node = old(_fields=("p",), _field_types={"p": int})
    changing = ChangingFilter(node)
    added = [
        ("error", changing, DeprecationWarning, None, 0),
        ("ignore", None, DeprecationWarning, None, 0),
    ]
    _warnings.filters[:0] = added
    attempt("new type: warning", lambda: node.__init__(k=1))
    print(changing.seen, type(node).__name__)
    del _warnings.filters[: len(added)]


# The name of the type in a message, when an argument of the message changes the type.


class ChangingName(str):
    __hash__ = str.__hash__

    def __repr__(self):
        ChangingName.node.__class__ = Other
        return "changed"


def named(fields, types):
    node = old(_fields=fields, _field_types=types)
    # CPython 3.14 and older reads the name of a freed type here.
    kept.append(type(node))
    ChangingName.node = node
    return node


kept = []
name = ChangingName("p")
attempt("message: unknown name", lambda: named((), {}).__init__(**{ChangingName("q"): 1}))
attempt("message: twice", lambda: named(("p",), {}).__init__(1, **{name: 1}))
attempt("message: no type", lambda: named((name,), {}).__init__())
attempt("message: no value", lambda: named((name,), {"p": int}).__init__())
if VERSION >= (3, 14):
    attempt("message: replace unknown", lambda: named((), {}).__replace__(**{name: 1}))
    attempt("message: replace no value", lambda: named((name,), {}).__replace__())


# From 3.15 a message names the module of the type. That lookup compares keys.

if VERSION >= (3, 15):

    class ChangingKey(str):
        node = None
        __hash__ = str.__hash__

        def __eq__(self, other):
            node, ChangingKey.node = ChangingKey.node, None
            if node is not None:
                change(node)
                log.append("changed")
            return str.__eq__(self, other)

    def in_module(fields, types):
        namespace = {ChangingKey("__module__"): "place"}
        node = old(_fields=fields, _field_types=types, **namespace)
        ChangingKey.node = node
        return node

    ordered("module: no type", lambda: in_module(("p",), {}).__init__())
    ordered("module: unknown name", lambda: in_module((), {}).__init__(q=1))
    ordered("module: twice", lambda: in_module(("p",), {}).__init__(1, p=1))
    ordered("module: no value", lambda: in_module(("p",), {"p": int}).__init__())


# How often a name is hashed.


class Counted(str):
    def __hash__(self):
        log.append("hash")
        return str.__hash__(self)


for kind in (int | None, list[int], _ast.expr_context, int):
    counted = old(_fields=(Counted("p"),), _field_types={"p": kind})
    if VERSION < (3, 13) or VERSION >= (3, 15) or kind is not int:
        ordered(f"hash: {kind}", lambda: counted.__init__())
    if VERSION >= (3, 14) and kind != int:
        ordered(f"hash: replace {kind}", lambda: vars(counted.__replace__(**{Counted("p"): 1})))


# The representation of a child list, and of a name that is not an exact `str`.

if VERSION >= (3, 14):

    class Child:
        def __init__(self, index):
            self.index = index

        def __repr__(self):
            log.append(f"repr {self.index}")
            return f"child {self.index}"

    class ChildList(list):
        def __len__(self):
            log.append("len")
            return 3

        def __getitem__(self, index):
            log.append(f"[{index}]")
            return Child(index)

    class ChildTuple(tuple):
        __len__ = ChildList.__len__
        __getitem__ = ChildList.__getitem__

    class EmptyList(ChildList):
        def __len__(self):
            log.append("len")
            return 0

    class Shown(str):
        def __str__(self):
            return "shown"

    for children in (ChildList([1]), ChildTuple((1,)), EmptyList([1, 2])):
        parent = old(_fields=("a",))
        parent.a = children
        ordered(f"children: {type(children).__name__}", lambda: repr(parent))
    parent = old(_fields=(Shown("a"),))
    parent.a = 1
    attempt("shown name", lambda: repr(parent))
    attempt("name that is not a str", lambda: repr(old(_fields=(1,))))
    leaf = _ast.UnaryOp(_ast.Not(), _ast.Name("x"))
    for _ in range(4):
        leaf = _ast.UnaryOp(_ast.Not(), leaf)
    attempt("deep", lambda: repr(leaf))
    cycle = _ast.List([])
    cycle.elts.append(cycle)
    attempt("cycle", lambda: repr(cycle))
