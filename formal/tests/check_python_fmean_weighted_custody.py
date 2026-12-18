"""Compare weighted fmean stage custody with pinned CPython."""
import itertools
import json
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "statistics.fmean_weighted_custody"

class ValueSubclass(ValueError):
    pass

def fail(stage):
    if stage == "value":
        raise ValueSubclass("provider value error")
    if stage == "type":
        raise TypeError("provider type error")

def actual(row):
    trace = []
    class RetainedList(list):
        pass

    class RetainedTuple(tuple):
        pass

    retained_kind = row["materialize"]
    retained = {"list": list, "list-subclass": RetainedList,
                "tuple": tuple, "tuple-subclass": RetainedTuple}.get(retained_kind)
    retained = None if retained is None else retained((2,))
    denominator = float.fromhex("0x1.0000000000000p+1")
    sentinel = object()
    data = object()
    selected = None

    class Materialized:
        def __iter__(self):
            trace.append("materialize")
            fail(row["materialize"])
            return iter((2,))

    class Numerator:
        def __truediv__(self, den):
            assert den is denominator
            trace.append("divide")
            fail(row["division"])
            return sentinel

    def sumprod(left, right):
        nonlocal selected
        assert left is data
        if retained is None:
            assert type(right) is list and right == [2]
        else:
            assert right is retained
        selected = right
        trace.append("sumprod")
        fail(row["numerator"])
        return Numerator()

    def fsum(weights):
        assert weights is selected
        trace.append("fsum")
        fail(row["denominator"])
        return 0.0 if row["denominator"] == "zero" else denominator

    original = statistics.sumprod, statistics.fsum
    statistics.sumprod, statistics.fsum = sumprod, fsum
    try:
        try:
            weights = Materialized() if retained is None else retained
            result = statistics.fmean(data, weights=weights)
        except statistics.StatisticsError as error:
            outcome = {"data and weights must be the same length": "length",
                       "sum of weights must be non-zero": "zero"}[str(error)]
        except ValueSubclass:
            outcome = "ValueError"
        except TypeError:
            outcome = "TypeError"
        else:
            assert result is sentinel
            outcome = "ok"
    finally:
        statistics.sumprod, statistics.fsum = original
    return dict(trace=trace, outcome=outcome)

def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_fmean_weighted_custody.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    common = ("ok", "value", "type")
    domains = (("list", "list-subclass", "tuple", "tuple-subclass", *common),
               common, (*common, "zero"), common)
    fields = ("materialize", "numerator", "denominator", "division")
    rows = [dict(zip(fields, row, strict=True), minor=sys.version_info.minor)
            for row in itertools.product(*domains)]
    expected = [actual(row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-fmean-custody-") as directory:
        request = Path(directory) / "request.json"

        def replay(cases):
            request.write_text(
                json.dumps({"version": 1, "operation": OP, "inputs": cases}),
                encoding="utf-8",
            )
            return subprocess.run([checker, request], timeout=15, capture_output=True, text=True)

        observed = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, observed)
        controls = (("minor", 16), ("numerator", "unknown"), ("materialize", True),
                    ("denominator", "length"), ("division", "zero"))
        for key, fault in controls:
            case = {**rows[0], key: fault}
            negative = replay([case])
            require_equal(checker, OP, case, 2, negative.returncode, kind="protocol_error")
            require_equal(checker, OP, case, "", negative.stdout, kind="protocol_output")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(
        checker, OP, rows, expected, observed,
        [script, script.with_name("conformance_evidence.py"),
         spec / "Main.lean", spec / "FMeanCustody.lean"],
    )
    print(f"{len(rows)} fmean composition cases matched CPython {sys.version.split()[0]}; "
          f"{len(controls)} controls rejected")


if __name__ == "__main__":
    main()
