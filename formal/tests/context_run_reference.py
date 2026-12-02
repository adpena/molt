"""Actual Context.run callback admission, propagation and restoration."""

import contextvars
import itertools
import sys


class ProbeError(Exception):
    pass


def cases():
    for outer, inner, fault, propagate, ambient in itertools.product(
        range(3), range(3), (False, True), (False, True), (False, True)
    ):
        yield dict(outer=outer, inner=inner, fault=fault, propagate=propagate, ambient=ambient)


def observe(spec):
    ctx = [contextvars.Context() for _ in range(3)]
    value = contextvars.ContextVar("sentinel")
    for i, slot in enumerate(ctx):
        slot.run(value.set, i)
    args, result = object(), object()
    original, fault = ProbeError("ambient"), ProbeError("body")
    active = original if spec["ambient"] else None
    events = []
    seen = None

    def sample(label):
        events.append([label, value.get(), sys.exception() is active])

    def inner_callback(expected, *, kw):
        sample("inner-body")
        events.append(["inner-args", expected is args, kw is result])
        if spec["fault"]:
            raise fault
        return result

    def outer_callback():
        nonlocal seen
        sample("outer-body")
        try:
            got = ctx[spec["inner"]].run(inner_callback, args, kw=result)
        except (RuntimeError, ProbeError) as error:
            seen = error
            events.append(["inner-error", "body" if error is fault else "reentry",
                           error.__context__ is active])
            if spec["propagate"]:
                raise
        else:
            events.append(["inner-return", got is result])
        sample("outer-resumed")
        return result

    def base():
        sample("ambient-before")
        try:
            got = ctx[spec["outer"]].run(outer_callback)
        except (RuntimeError, ProbeError) as error:
            events.append(["outer-error", error is seen, "body" if error is fault else "reentry",
                           error.__context__ is active])
        else:
            events.append(["outer-return", got is result])
        sample("ambient-restored")
        for idx in (1, 2):
            ctx[idx].run(sample, "retry")

    if active is None:
        ctx[0].run(base)
    else:
        try:
            raise original
        except ProbeError:
            ctx[0].run(base)
    return events
