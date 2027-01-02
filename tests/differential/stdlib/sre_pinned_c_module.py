"""Purpose: the _sre module that Molt compiles from the pinned C text."""

import sys

import _sre

print(sorted(vars(_sre)))
print(_sre.MAGIC, _sre.CODESIZE, _sre.getcodesize())
# The C gives both limits from the width of a size on the target, which is 32 bits
# on wasm32.
if sys.maxsize > 2**32:
    limits = (4294967295, 1073741823)
else:
    limits = (2147483647, 268435455)
print((_sre.MAXREPEAT, _sre.MAXGROUPS) == limits)
print(_sre.unicode_tolower(0xC9), _sre.ascii_tolower(65), _sre.unicode_iscased(65))

M = _sre.MAXREPEAT
# The code lists of CPython 3.15.2 for r"a(?P<x>b+)c" and r"\w+".
GROUP = [14, 8, 1, 3, 4294967295, 1, 1, 97, 0, 16, 97, 17, 0]
GROUP += [24, 6, 1, M, 16, 98, 1, 17, 1, 16, 99, 1]
WORD = [14, 4, 0, 1, 4294967295, 24, 9, 1, M, 13, 4, 8, 14, 0, 1, 1]

group = _sre.compile("a(?P<x>b+)c", 32, GROUP, 1, {"x": 1}, (None, "x"))
word = _sre.compile(r"\w+", 32, WORD, 0, {}, (None,))
print(type(group), type(group).__module__, group.pattern, group.flags)
print(group.groups, dict(group.groupindex), group == group, group == word)

found = group.search("__abbbc__")
print(found)
print(found.group(), found.group("x"), found.groups(), found.groupdict())
print(found.span(), found.start(1), found.end("x"), found.lastgroup, found.regs)
print(found.string, found.re is group, found["x"], found.expand is not None)
print(group.match("__abc"), group.match("__abc", 2), group.fullmatch("abcd"))

text = "one deux, tr\u00e9s \u65e5\u672c \U0001f600x"
print(word.findall(text))
print([m.span() for m in word.finditer(text)])
print(word.split("a-b--c", 1), word.sub("-", text), word.subn("", text, 2))
print(word.sub(lambda m: m.group().upper(), text))


class Code(int):
    def __new__(cls, value, name="code"):
        self = super().__new__(cls, value)
        self.name = name
        return self

    def __int__(self):
        raise AssertionError("a C reader called __int__")

    __index__ = __int__


named = _sre.compile(r"\w+", Code(32), [Code(c) for c in WORD], Code(0), {}, (None,))
print(named.flags, named.findall(text), named == word)
print(named.findall("one two three", Code(2), Code(9)), _sre.ascii_tolower(Code(65)))

for call in (
    lambda: group.search(b"abc"),
    lambda: group.search(1),
    lambda: found.group(2),
    lambda: found.group("y"),
    lambda: word.sub(lambda m: 1 // 0, "a"),
    lambda: _sre.compile("x", 0, [77], 0, {}, (None,)),
    lambda: _sre.compile("x", 0, [-1], 0, {}, (None,)),
    lambda: _sre.compile("x"),
):
    try:
        print("no error", call())
    except Exception as error:
        print(type(error).__name__, error)
