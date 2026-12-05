"""Observe index callbacks even when the arithmetic answer is already known."""

import math
import sys

class ObserverError(Exception):
    pass

class NoIndex:
    def __int__(self):
        raise AssertionError("must not call __int__")

class BadIndex:
    def __init__(self, position, trace):
        self.position, self.trace = position, trace

    def __index__(self):
        self.trace.append(self.position)
        return "not int"

class Index:
    def __init__(self, position, value, trace, raised):
        self.position, self.value, self.trace, self.raised = position, value, trace, raised

    def __index__(self):
        self.trace.append(self.position)
        if self.raised is not None:
            raise self.raised
        return self.value

def run_case(operation, arguments):
    trace = []
    sentinel = ObserverError("index callback")
    args = []
    for i, (mode, value) in enumerate(arguments):
        if mode == "int":
            args.append(value)
        elif mode == "bool":
            args.append(bool(value))
        elif mode == "none":
            args.append(NoIndex())
        elif mode == "bad-return":
            args.append(BadIndex(i, trace))
        elif mode in ("index", "raise"):
            args.append(Index(i, value, trace, sentinel if mode == "raise" else None))
        else:
            raise AssertionError(mode)
    try:
        result = math.gcd(*args) if operation == "gcd" else math.lcm(*args)
        assert type(result) is int
        outcome = ["return", result]
    except (TypeError, ObserverError) as error:
        outcome = ["raise", type(error).__name__, str(error), error is sentinel]
    return [trace, outcome]

def default_capture(request, observed):
    print(request, observed)

capture_gcd_lcm_index = globals().get("capture_gcd_lcm_index", default_capture)

def main():
    minor = sys.version_info.minor
    args = [("int", 0), ("int", 1), ("int", -21), ("bool", 1), ("index", 2**257+1),
            ("index", -42), ("none", 0), ("bad-return", 0), ("raise", 0)]
    for operation, sink in (("gcd", 1), ("lcm", 0)):
        cases = [(), *((a,) for a in args), *((a,b) for a in args for b in args),
                 *((("int", sink), a, b) for a in args for b in args),
                 *((("index", sink), a, b, ("index", 42)) for a in args for b in args),
                 tuple(("index", i) for i in range(16))]
        for case in cases:
            request = {"operation": operation, "minor": minor,
                       "arguments": [{"mode": mode, "value": value} for mode, value in case]}
            capture_gcd_lcm_index(request, run_case(operation, case))

main()
