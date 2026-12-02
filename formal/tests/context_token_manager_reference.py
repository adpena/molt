"""Token context-manager admission and reset precedence on pinned CPython."""
import contextvars
import itertools
import sys


class BodyFailure(Exception):
    pass


def test_cases():
    for version in (12, 13, 14, 15):
        for old, used, foreign, fails in itertools.product((False, True), repeat=4):
            yield {"minor": version, "old": old, "used": used,
                   "foreign": foreign, "body_failure": fails}


def probe(row):
    ctx, other = contextvars.Context(), contextvars.Context()
    var = contextvars.ContextVar("v", default="default")
    if row["old"]:
        ctx.run(var.set, "old")
    token = ctx.run(var.set, "new")
    if row["used"]:
        ctx.run(var.reset, token)
    where = other if row["foreign"] else ctx
    body_error = BodyFailure("body")
    body = []

    def reason(exc):
        if exc is body_error:
            return "body"
        return type(exc).__name__

    def use():
        try:
            with token as entered:
                body.extend((entered is token, var.get(), sys.exception() is None))
                if row["body_failure"]:
                    raise body_error
        except (BodyFailure, RuntimeError, ValueError, TypeError) as exc:
            return [reason(exc), exc.__context__ is body_error]
        return ["ok", False]

    outcome = where.run(use)
    after = [ctx.get(var), other.get(var)]
    try:
        ctx.run(var.reset, token)
    except RuntimeError:
        replay = "used"
    else:
        replay = "reset"
    return [hasattr(token, "__enter__"), hasattr(token, "__exit__"), body, outcome,
            after, replay, ctx.get(var)]


if __name__ == "__main__":
    import json
    print(json.dumps([
        probe(c) for c in test_cases() if c["minor"] == sys.version_info.minor
    ], separators=(",", ":")))
