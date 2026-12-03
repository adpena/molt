"""Observe CPython weak references mixed with weak proxies."""
import itertools
import operator
import weakref


def cases():
    yield from itertools.product(
        ("ref-direct", "ref-left", "proxy-left"),
        ("eq", "ne", "lt"),
        ("live", "ref-dead", "proxy-dead", "both-dead"),
    )
    yield from (
        (kind, "hash", lifetime)
        for kind, lifetime in itertools.product(
            ("proxy", "callable-proxy"), ("live", "proxy-dead")
        )
    )

    yield from (
        ("attribute", operation, lifetime)
        for operation, lifetime in itertools.product(("read", "invoke"), ("live", "proxy-dead"))
    )


def observe_attribute(operation, lifetime):
    trace = []

    class Target:
        def __init__(self):
            self.v = 1

        def bump(self):
            trace.append(["bump"])
            self.v += 1
            return self.v

    target = Target()
    proxy = weakref.proxy(target)
    if lifetime == "proxy-dead":
        target = None
    try:
        result = proxy.v if operation == "read" else proxy.bump()
    except ReferenceError:
        return [trace, ["error", "ReferenceError"]]
    return [trace, ["return", result]]


def observe(dispatch, operation, lifetime):
    if dispatch == "attribute":
        return observe_attribute(operation, lifetime)
    trace = []
    token = object()

    class Target:
        def __init__(self, name):
            self.name = name

        def __eq__(self, other):
            trace.append(["eq", self.name, type(other).__name__])
            return token

        def __ne__(self, other):
            trace.append(["ne", self.name, type(other).__name__])
            return token

        def __lt__(self, other):
            trace.append(["lt", self.name, type(other).__name__])
            return token

        def __hash__(self):
            trace.append(["target-hash"])
            return 37

    class CallableTarget(Target):
        def __call__(self):
            return "called"

    a = Target("ref")
    b = (CallableTarget if dispatch == "callable-proxy" else Target)("proxy")
    reference, proxy = weakref.ref(a), weakref.proxy(b)
    if lifetime in ("ref-dead", "both-dead"):
        a = None
    if lifetime in ("proxy-dead", "both-dead"):
        b = None
    try:
        if operation == "hash":
            result = hash(proxy)
        elif dispatch == "ref-direct":
            result = getattr(reference, f"__{operation}__")(proxy)
        else:
            left, right = ((reference, proxy) if dispatch == "ref-left" else (proxy, reference))
            result = getattr(operator, operation)(left, right)
    except (ReferenceError, TypeError) as exc:
        return [trace, ["error", type(exc).__name__]]
    if result is token:
        return [trace, ["same-payload"]]
    if result is NotImplemented:
        return [trace, ["NotImplemented"]]
    return [trace, ["return", result]]
