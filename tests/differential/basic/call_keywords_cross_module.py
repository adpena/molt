# MOLT_ENV: PYTHONPATH=src:tests/differential/basic
"""Purpose: keyword calls of another module's functions bind statically when
the closed world proves the callee (HF-670), and keep CPython's binding and
errors otherwise."""

from call_keywords_cross_module_pkg import callees
from call_keywords_cross_module_pkg.callees import kwonly, positional_only


def run(n):
    total = 0
    for i in range(n):
        total += callees.two_args(i, memo=1)[1]
        total += callees.two_args(memo=i, x=2)[0]
        total += kwonly(i, scale=3, flag=True)[2]
        total += positional_only(1, 2, d=i, c=3)[3]
    return total


print("bound", run(50))
print("module attribute", callees.two_args(memo="m", x="x"))


def attempt(label, thunk):
    try:
        print(label, thunk())
    except TypeError as exc:
        print(label, "TypeError", exc)


attempt("duplicate", lambda: callees.two_args(1, x=2))
attempt("unknown", lambda: callees.two_args(1, memo=2, other=3))
attempt("positional only", lambda: positional_only(1, b=2, c=3, d=4))
attempt("kwonly default", lambda: callees.kwonly_default(a=1))
attempt("variadic", lambda: callees.variadic(1, flag=2, extra=3))
