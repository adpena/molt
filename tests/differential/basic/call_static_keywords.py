"""Purpose: keyword calls of module functions the compiler binds statically (HF-670).

Each callee is a plain module-level def, so the closed world proves the call's
target and binds its keywords at compile time; every shape CPython rejects, or
that needs a default, takes the runtime binder and must behave identically.
"""

trace = []


def note(label, value):
    trace.append(label)
    return value


def two_args(x, memo):
    return (x, memo)


def posonly(a, b, /, c, d):
    return (a, b, c, d)


def kwonly(a, *, flag, scale):
    return (a, flag, scale)


def kwonly_default(a, *, flag=False):
    return (a, flag)


def defaulted(a, b=10):
    return (a, b)


def run_bound(n):
    total = 0
    for i in range(n):
        total += two_args(i, memo=None)[0]
        total += two_args(memo=i, x=1)[1]
        total += posonly(1, 2, d=i, c=3)[2]
        total += kwonly(i, scale=2, flag=True)[2]
    return total


print("bound", run_bound(100))
print("module scope", two_args(memo="m", x="x"), kwonly(1, flag=0, scale=-1))

# Argument evaluation order is source order, whatever the binding order.
trace.clear()
print("order", two_args(memo=note("memo", 1), x=note("x", 2)), trace)
trace.clear()
print("order mixed", posonly(note("a", 1), note("b", 2), d=note("d", 4), c=note("c", 3)), trace)


def attempt(label, thunk):
    try:
        result = thunk()
    except TypeError as exc:
        print(label, "TypeError", exc)
    else:
        print(label, result)


# Shapes the binder refuses: the runtime raises CPython's TypeError.
attempt("duplicate", lambda: two_args(1, x=2))
attempt("unknown", lambda: two_args(1, memo=2, other=3))
attempt("missing", lambda: two_args(memo=2))
attempt("posonly by keyword", lambda: posonly(1, b=2, c=3, d=4))
attempt("kwonly missing", lambda: kwonly(1, flag=True))
# A keyword-only default comes from __kwdefaults__ at run time.
attempt("kwonly default", lambda: kwonly_default(1))
kwonly_default.__kwdefaults__["flag"] = "changed"
attempt("kwonly default mutated", lambda: kwonly_default(a=2))
attempt("kwonly supplied", lambda: kwonly_default(a=3, flag="given"))
# A positional default the call leaves out.
attempt("default", lambda: defaulted(a=1))
attempt("default supplied", lambda: defaulted(b=2, a=1))


def rebound(x, memo):
    return ("first", x, memo)


def call_rebound():
    return rebound(memo=1, x=2)


print("before rebind", call_rebound())


def rebound(memo, x):  # noqa: F811 - the rebinding is the case under test
    return ("second", memo, x)


print("after rebind", call_rebound())


class Holder:
    def method(self, value, *, scale):
        return value * scale


holder = Holder()
bound_method = holder.method
print("bound method", bound_method(3, scale=4), holder.method(value=5, scale=6))
