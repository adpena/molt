"""The text that a native callable refuses a wrong argument list with (HF-1474).

The parser of the C API counts first, then matches the names, then suggests a
name (3.13). It names the class that declares the keywords, not a subclass.
`enumerate` has texts of its own.
"""

import sys


class Missing(ImportError):
    pass


def refuse(label, function, *args, **kwargs):
    try:
        print(label, "accepted", function(*args, **kwargs))
    except TypeError as error:
        print(label, error)


refuse("suggest", ImportError, nme=1)
refuse("subclass", Missing, "m", pathh=1)
refuse("no suggestion", NameError, zzzzzz=1)
refuse("count", NameError, name=1, obj=2)
refuse("no keywords", ValueError, name=1)

refuse("enumerate none", enumerate)
refuse("enumerate start", enumerate, start=1)
refuse("enumerate second", enumerate, "a", strt=1)
refuse("enumerate two", enumerate, start=1, iterble="a")
refuse("enumerate count", enumerate, "a", 1, 2)
refuse("enumerate mixed", enumerate, "a", 1, start=2)
refuse("enumerate keywords", enumerate, iterable="a", start=1, step=2)
print(list(enumerate(**{"start": 3, "iterable": "ab"})))
print(list(enumerate(**{"iterable": "ab"})))

refuse("zip", zip, "a", stric=True)
refuse("zip count", zip, strict=True, other=1)
refuse("print", print, "a", seperator="")
refuse("print many", print, sep="", end="", file=None, flush=False, extra=1)

refuse("sort", [2, 1].sort, revers=True)
refuse("sort positional", [2, 1].sort, None)
refuse("sort count", [2, 1].sort, None, key=None, reverse=False)
refuse("reconfigure", sys.stdout.reconfigure, encodin="utf-8")
refuse("reconfigure positional", sys.stdout.reconfigure, "utf-8")
refuse("to_bytes", (1).to_bytes, 1, "big", 3)
refuse("to_bytes count", (1).to_bytes, 1, "big", True, signed=False)
refuse("to_bytes twice", (1).to_bytes, 1, length=2)
refuse("from_bytes", int.from_bytes)
