"""Purpose: C functions reject an argument list with their own parser's text.

Each call fails while the arguments are parsed, so no operating-system function
runs, except in the last section.
"""

import _functools
import _weakref
import math
import os


def show(label, function, /, *arguments, **keywords):
    try:
        result = function(*arguments, **keywords)
    except (TypeError, OSError) as error:
        print(label, type(error).__name__, error)
    else:
        print(label, "returned", result)


def item():
    pass


CALLS = (
    # METH_NOARGS
    ("getcwdb", os.getcwdb, ((1,), (1, 2))),
    # METH_O
    ("getweakrefcount", _weakref.getweakrefcount, ((), (1, 2))),
    ("getweakrefs", _weakref.getweakrefs, ((), (1, 2))),
    ("strerror", os.strerror, ((), (1, 2))),
    # A positional parser
    ("proxy", _weakref.proxy, ((), (1, 2, 3))),
    ("read", os.read, ((), (1,), (1, 2, 3))),
    ("lseek", os.lseek, ((), (1,), (1, 2, 3, 4))),
    ("kill", os.kill, ((), (1,), (1, 2, 3))),
    ("waitpid", os.waitpid, ((), (1,), (1, 2, 3))),
    # A keyword parser
    ("prod", math.prod, ((), ([1], 2), ([1], 2, 3))),
    ("isclose", math.isclose, ((), (1.0,), (1.0, 2.0, 3.0))),
    ("reduce", _functools.reduce, ((), (1,), (1, 2, 3, 4))),
    ("fspath", os.fspath, ((), ("a", "b"))),
    ("dup2", os.dup2, ((), (1,), (1, 2, True, 4))),
    ("open", os.open, ((), ("a",), ("a", 0, 0, 0), ("a", 0, 0, 0, 0))),
    ("readlink", os.readlink, ((), ("a", "b"), ("a", "b", "c"))),
    ("WIFEXITED", os.WIFEXITED, ((), (1, 2))),
    ("truncate", os.truncate, ((), ("a",), ("a", 0, 0))),
)
for name, function, argument_lists in CALLS:
    for arguments in argument_lists:
        show(f"{name}{len(arguments)}", function, *arguments)
    show(f"{name} keyword", function, unknown=1)

# No parser: any count, no keyword.
show("gcd", math.gcd)
show("gcd keyword", math.gcd, unknown=1)
show("hypot keyword", math.hypot, 3.0, unknown=1)

show("prod name", math.prod, iterable=[2, 3])
show("isclose twice", math.isclose, 1.0, 2.0, a=1.0)
show("isclose near", math.isclose, 1.0, 2.0, rel_tool=1.0)
show("reduce name", _functools.reduce, function=max, iterable=[1])
show("fspath twice", os.fspath, "a", path="a")

# Correct calls through the same binders.
show("prod start", math.prod, [2, 3], start=4)
show("isclose names", math.isclose, b=1.5, a=1.0, abs_tol=1.0)
show("fspath name", os.fspath, path="a")
show("WIFEXITED name", os.WIFEXITED, status=0)
show("WEXITSTATUS name", os.WEXITSTATUS, status=256)
show("WIFSIGNALED name", os.WIFSIGNALED, status=9)
show("WTERMSIG name", os.WTERMSIG, status=9)
show("WIFSTOPPED name", os.WIFSTOPPED, status=0)
show("WSTOPSIG name", os.WSTOPSIG, status=0)
show("truncate name", os.truncate, path="missing_directory/file", length=0)
print(_weakref.getweakrefcount(item), os.getcwdb() == os.fsencode(os.getcwd()))
