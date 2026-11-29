"""Purpose: keyword calls whose callee no proof names take the runtime's
vector entry (HF-670): a plain function or a bound method of one binds
straight into its entry, every other callable through the full binder, with
CPython's binding, defaults, evaluation and release order, and errors."""

trace = []


def note(label, value):
    trace.append(label)
    return value


def two_args(x, memo):
    return (x, memo)


def defaulted(a, b=10, c=20):
    return (a, b, c)


def posonly(a, b, /, c, d):
    return (a, b, c, d)


def kwonly(a, *, flag):
    return (a, flag)


def collect(a, **extra):
    return (a, extra)


class Box:
    def __init__(self, value, scale=1):
        self.value = value * scale

    def get(self, offset, factor=1):
        return (self.value + offset) * factor


# A dict lookup hides each callee from every compile-time proof.
CALLEES = {
    "two_args": two_args,
    "defaulted": defaulted,
    "posonly": posonly,
    "kwonly": kwonly,
    "collect": collect,
    "Box": Box,
}


def callee(name):
    return CALLEES[name]


def run(n):
    total = 0
    f = callee("two_args")
    g = callee("defaulted")
    box = callee("Box")(2, scale=3)
    get = box.get
    for i in range(n):
        total += f(i, memo=None)[0]
        total += f(memo=i, x=1)[1]
        total += g(i, c=1)[2]
        total += get(offset=i)
        total += get(i, factor=2)
    return total


print("loop", run(100))

trace.clear()
print("order", callee("two_args")(memo=note("memo", 1), x=note("x", 2)), trace)
print("defaults", callee("defaulted")(1), callee("defaulted")(1, c=3), callee("defaulted")(b=2, a=1))
print("posonly", callee("posonly")(1, 2, d=4, c=3))
print("kwonly", callee("kwonly")(1, flag=True))
print("collect", callee("collect")(1, z=3, a_=1))
print("constructor", callee("Box")(value=4).value, callee("Box")(4, scale=5).value)

# Defaults are read from the live function object on every call.
callee("defaulted").__defaults__ = ("B", "C")
print("defaults replaced", callee("defaulted")(a=1), callee("defaulted")(1, c=0))
callee("defaulted").__defaults__ = None
try:
    callee("defaulted")(a=1)
except TypeError as exc:
    print("defaults removed TypeError", exc)

# Builtins and bound builtin methods bind their own keywords.
print("builtins", int("ff", base=16), sorted([3, 1, 2], reverse=True), "a-b".split(sep="-"))
print("print", "x", "y", sep="+", end="!\n")


def attempt(label, thunk):
    try:
        result = thunk()
    except TypeError as exc:
        print(label, "TypeError", exc)
    else:
        print(label, result)


attempt("duplicate", lambda: callee("two_args")(1, x=2))
attempt("unknown", lambda: callee("two_args")(1, memo=2, other=3))
attempt("missing", lambda: callee("two_args")(memo=2))
attempt("surplus", lambda: callee("two_args")(1, 2, 3, memo=4))
attempt("posonly by keyword", lambda: callee("posonly")(1, b=2, c=3, d=4))
attempt("kwonly missing", lambda: callee("kwonly")(1, flg=True))
attempt("method duplicate", lambda: Box(1).get(1, offset=2))
attempt("method missing", lambda: Box(1).get(factor=2))


class Noisy:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        print("release", self.name)


def consume(a, b, c=None):
    print("in callee", a.name, b.name, c)


# Every adopted argument is released once, after the callee returns.
callee_consume = {"f": consume}["f"]
callee_consume(Noisy("a"), b=Noisy("b"))
print("after release")
try:
    callee_consume(Noisy("x"), b=Noisy("y"), d=Noisy("z"))
except TypeError as exc:
    print("refused TypeError", exc)
print("after refused")
