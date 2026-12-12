"""Pinned exact finite and special-value observations for math.fsum."""
from fractions import Fraction
from itertools import permutations, product
import json
from math import copysign, fsum, isinf, isnan, ldexp
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "math.fsum_reduction"

def units(x):
    a, b = x.as_integer_ratio()
    return a << (1074 - (b.bit_length() - 1))

def finite_cases():
    yield ()
    yield (0.0,)
    yield (ldexp(1.0, -1074), -ldexp(1.0, -1074))
    for sign, exp in product((-1, 1), (-20, 0, 50, 200, 600)):
        anchor = sign * ldexp(1.0, exp)
        half = sign * ldexp(1.0, exp - 53)
        tiny = ldexp(half, -40)
        for delta in (0.0, half, tiny, -tiny):
            yield from sorted(set(permutations((anchor, half, delta))))
    for sign in (-1, 1):
        yield from permutations(tuple(sign * v for v in (1e-16, 1.0, 1e16)))
    yield from permutations((1e30, 1e-50, -1e30, 1.0))

EVENTS = ("inf", "-inf", "nan", "+zero", "-zero", "pull-error", "conversion-error", "huge", "-huge")
VALUES = {"inf": float("inf"), "-inf": float("-inf"), "nan": float("nan"),
          "+zero": 0.0, "-zero": -0.0, "huge": 1e308, "-huge": -1e308}

def trace_case(tags):
    trace = []
    class PullError(Exception):
        pass
    class ConversionError(Exception):
        pass
    pull_error, conversion_error = PullError(), ConversionError()

    class Scalar:
        def __init__(self, tag):
            self.tag = tag

        def __float__(self):
            trace.append("float:" + self.tag)
            if self.tag == "conversion-error":
                raise conversion_error
            return VALUES[self.tag]

    def source():
        for tag in tags:
            trace.append("pull:" + tag)
            if tag == "pull-error":
                raise pull_error
            yield Scalar(tag)
        trace.append("exhausted")

    try:
        value = fsum(source())
    except Exception as exc:
        outcome = ("PullError" if exc is pull_error else "ConversionError" if exc is conversion_error
                   else "MixedInfinity" if type(exc) is ValueError and str(exc) == "-inf + inf in fsum"
                   else "IntermediateOverflow" if type(exc) is OverflowError and str(exc) == "intermediate overflow in fsum"
                   else "unexpected:" + type(exc).__name__)
    else:
        outcome = ("nan" if isnan(value) else ("inf" if value > 0 else "-inf") if isinf(value)
                   else "finite" if value != 0 else "-zero" if copysign(1.0, value) < 0 else "+zero")
    return {"trace": trace, "outcome": outcome}

def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_math_fsum.py /path/to/python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    rows, expected = [], []
    for terms in finite_cases():
        got = fsum(terms)
        exact = float(sum(map(Fraction.from_float, terms), Fraction()))
        assert got.hex() == exact.hex(), (terms, got, exact)
        rows.append(dict(kind="finite", terms=list(map(units, terms)), minor=sys.version_info.minor))
        expected.append({"units": units(got)})
    for n in range(4):
        for tags in product(EVENTS, repeat=n):
            rows.append(dict(kind="events", terms=list(tags), minor=sys.version_info.minor))
            expected.append(trace_case(tags))
    for tags in (
        ("huge", "huge", "pull-error"),
        ("-huge", "-huge", "conversion-error"),
        ("inf", "-inf", "huge", "huge", "pull-error"),
        ("huge", "inf", "huge", "pull-error"),
        ("huge", "-huge", "-huge", "huge"),
    ):
        rows.append(dict(kind="events", terms=list(tags), minor=sys.version_info.minor))
        expected.append(trace_case(tags))
    with tempfile.TemporaryDirectory(prefix="molt-fsum-") as root:
        request = Path(root) / "request.json"
        def replay(data):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": data}), encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=15)
        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        negative = [
            dict(rows[0], minor=16), dict(rows[0], kind="other"),
            dict(rows[0], terms=[2**1800]), dict(rows[0], terms=[2**54+1]),
            dict(rows[0], terms=[0]*25), dict(rows[0], kind="events", terms=["finite"]),
        ]
        for case in negative:
            bad = replay([case])
            require_equal(checker, OP, case, 2, bad.returncode, kind="protocol_error")
            require_equal(checker, OP, case, "", bad.stdout, kind="protocol_output")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, actual, [script,
        script.with_name("conformance_evidence.py"), spec / "Main.lean",
        spec / "FsumReduction.lean", spec / "MathRemainder.lean"])
    print(f"{len(rows)} fsum reduction cases matched CPython {sys.version.split()[0]}; six controls rejected")

if __name__ == "__main__":
    main()
