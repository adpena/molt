"""sys struct sequences keep CPython's type identity, fields and repr."""

import sys


class _DescriptorWitness:
    __slots__ = ("field",)


member_descriptor_type = type(_DescriptorWitness.field)
print("member-descriptor", member_descriptor_type.__module__, member_descriptor_type.__name__)

for name in (
    "flags",
    "version_info",
    "float_info",
    "int_info",
    "hash_info",
    "thread_info",
):
    value = getattr(sys, name)
    cls = type(value)
    print(
        name,
        cls.__name__,
        cls.__module__,
        cls.n_fields,
        cls.n_sequence_fields,
        cls.n_unnamed_fields,
    )
    print(
        " ",
        isinstance(value, tuple),
        len(value) == cls.n_fields,
        repr(value).startswith(f"sys.{name}("),
    )

print(
    "version", sys.version_info[:2] == (sys.version_info.major, sys.version_info.minor)
)
major, minor, micro, level, serial = sys.version_info
print(
    "unpack",
    (major, minor) == sys.version_info[:2],
    level == sys.version_info.releaselevel,
)
print("compare", sys.version_info >= (3, 0), sys.version_info < (99,))
print("flags", sys.flags.optimize == sys.flags[3], sys.flags.debug == sys.flags[0])
print(
    "hash", sys.hash_info.width in (32, 64), sys.hash_info.algorithm == sys.hash_info[5]
)

hooks = sys.get_asyncgen_hooks()
cls = type(hooks)
print("hooks", cls.__name__, cls.__module__, cls.n_fields, list(hooks), repr(hooks))
print("hooks-fields", hooks.firstiter is None, hooks.finalizer is None)
sys.set_asyncgen_hooks(*hooks)
print("hooks-restore", list(sys.get_asyncgen_hooks()))
print("no-leak", hasattr(sys, "asyncgen_hooks"))

# The real interpreter supplies field order and descriptor docs independently
# of Molt's native declaration table, including every fixed metadata type.
for record in (
    sys.version_info,
    sys.float_info,
    sys.int_info,
    sys.hash_info,
    sys.thread_info,
    hooks,
):
    cls = type(record)
    print(
        "field-docs",
        cls.__name__,
        [
            (name, descriptor.__doc__)
            for name, descriptor in vars(cls).items()
            if isinstance(descriptor, member_descriptor_type)
        ],
    )

try:
    sys.version_info.nonexistent
except AttributeError:
    print("missing-field AttributeError")

for name in (
    "flags",
    "version_info",
    "float_info",
    "int_info",
    "hash_info",
    "thread_info",
):
    cls = type(getattr(sys, name))
    try:
        made = cls(tuple(range(cls.n_sequence_fields)))
        print("construct", name, "ok", len(made), type(made) is cls)
    except TypeError as exc:
        print("construct", name, "TypeError", exc)
    for base, arguments, keywords in (
        (object, (cls,), {}),
        (object, (cls, 1), {}),
        (object, (cls,), {"a": 1}),
        (tuple, (cls, ()), {}),
        (tuple, (cls, (), 1), {}),
        (tuple, (cls, ()), {"a": 1}),
    ):
        case = (base.__name__, len(arguments), len(keywords))
        try:
            print("inherited new", name, case, type(base.__new__(*arguments, **keywords)))
        except TypeError as exc:
            print("inherited new", name, case, exc)
try:
    type(sys.float_info)((1, 2))
except TypeError as exc:
    print("short", exc)

print(
    "flag-types",
    type(sys.flags.dev_mode).__name__,
    type(sys.flags.safe_path).__name__,
    type(sys.flags.optimize).__name__,
)
flag_extras = tuple(
    name
    for name in ("gil", "thread_inherit_context", "context_aware_warnings", "lazy_imports")
    if hasattr(sys.flags, name)
)
print("flag-extras", flag_extras)
if hasattr(sys.flags, "lazy_imports"):
    print("flag-lazy-default", sys.flags.lazy_imports)
print(
    "flag-n_fields",
    type(sys.flags).n_fields - type(sys.flags).n_sequence_fields
    == len(flag_extras),
)


import os
import gc
import time
import weakref

for cls in (
    type(sys.float_info),
    type(sys.version_info),
    time.struct_time,
    os.stat_result,
    os.terminal_size,
):
    print("direct_tuple_base", cls.__name__, cls.__bases__ == (tuple,))
    try:

        class Derived(cls):
            pass
    except TypeError:
        print("no_subclass", cls.__name__)

record = time.struct_time(
    (2001, 2, 3, 4, 5, 6, 5, 34, 0), {"tm_zone": "PRIVATE", "tm_gmtoff": 20700}
)
print(
    "hidden_not_sequence",
    len(record),
    record.tm_zone,
    record.tm_gmtoff,
    record == tuple(record),
)
terminal = os.terminal_size(("columns", object()))
print("terminal_no_coercion", terminal.columns, type(terminal.lines).__name__)

for cls, field in (
    (type(sys.float_info), "max"),
    (type(sys.version_info), "major"),
    (type(sys.hash_info), "modulus"),
    (time.struct_time, "tm_zone"),
):
    print("descriptor-doc", cls.__name__, field, getattr(cls, field).__doc__)


class Node:
    pass


def cycle(fields, hidden):
    node = Node()
    node.record = time.struct_time(
        [node] + fields if not hidden else [0] + fields,
        {"tm_zone": node} if hidden else {},
    )
    return weakref.ref(node)


# The collector reads the hidden fields of a record as well.
gc.collect()
for hidden in (False, True):
    node = cycle([0] * 8, hidden)
    gc.collect()
    print("cycle through a field", hidden, node() is None)
