"""Check unweighted fmean demand, length custody and exception context."""
import itertools
import json
from pathlib import Path
import statistics
import sys
import subprocess
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "statistics.fmean_unweighted_custody"

def observe(length, open_, pull, reduction, yield_count):
    events = []
    class NoSize(TypeError):
        pass
    class Broken(ValueError):
        pass

    length_error = NoSize("no len")

    class Origin:
        def __len__(self):
            events.append("len")
            if length == "unsized":
                raise length_error
            if length == "broken":
                raise Broken("len failed")
            return int(length)

        def __iter__(self):
            events.append("iter")
            if open_ == "broken":
                raise Broken("iter failed")
            return Cursor()

    class Cursor:
        def __iter__(self):
            return self

        def __next__(self):
            events.append("next")
            if events.count("next") <= yield_count:
                return 2
            if pull == "broken":
                raise Broken("pull failed")
            raise StopIteration

    def fsum(iterable):
        events.append("fsum")
        if reduction == "broken":
            raise Broken("fsum failed")
        for _ in iterable:
            pass
        # A nonzero sentinel makes the selected divisor observable even
        # when the iterable yielded nothing. fsum arithmetic is not modeled.
        return 12.0

    original = statistics.fsum
    statistics.fsum = fsum
    try:
        try:
            result=statistics.fmean(Origin())
        except Exception as e:
            error_context = e.__context__
            assert error_context is None or error_context is length_error, error_context
            return [events,type(e).__name__,str(e),type(error_context).__name__ if error_context else None]
        return [events,result.hex(),None,None]
    finally:
        statistics.fsum = original

def projected(case):
    events, result, description, context = observe(
        case["length"], case["iterator"], case["pull"], case["reduction"], case["yield_count"],
    )
    errors = {
        "len failed": "len:error",
        "iter failed": "iter:error",
        "pull failed": "pull:error",
        "fsum failed": "reduction:error",
    }
    assert context in (None, "NoSize"), context
    divisor = None
    if description is None:
        outcome = "ok"
        divisor = round(12.0 / float.fromhex(result))
        assert (12.0 / divisor).hex() == result
    elif result == "StatisticsError" and description == "fmean requires at least one data point":
        outcome = "empty"
    else:
        assert result == "Broken", result
        outcome = errors[description]
    return dict(trace=events, outcome=outcome, retains_len_error_context=context == "NoSize",
                divisor=divisor)


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_fmean_unweighted_custody.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    faults = ("ok", "broken")
    cases = [
        dict(minor=sys.version_info.minor, length=length, iterator=iterator,
             pull=pull, reduction=reduction, yield_count=count)
        for length, iterator, pull, reduction, count in itertools.product(
            ("0", "1", "3", "unsized", "broken"), faults, faults, faults, (0, 1, 2, 7, 64),
        )
    ]
    expected = [projected(case) for case in cases]
    with tempfile.TemporaryDirectory(prefix="molt-unweighted-fmean-") as directory:
        request = Path(directory) / "request.json"

        def replay(rows):
            request.write_text(
                json.dumps({"version": 1, "operation": OP, "inputs": rows}), encoding="utf-8",
            )
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=15)

        observed = read_reply(checker, OP, replay(cases), len(cases))
        compare_rows(checker, OP, cases, expected, observed)
        legacy_cases = [{k: v for k, v in row.items() if k != "yield_count"}
                        for row in cases if row["yield_count"] == 1 and row["length"] != "1"]
        legacy_expected = [{k: v for k, v in projected({**row, "yield_count": 1}).items()
                            if k != "divisor"} for row in legacy_cases]
        compare_rows(checker, OP, legacy_cases, legacy_expected,
                     read_reply(checker, OP, replay(legacy_cases), len(legacy_cases)))
        legacy_bad = {**legacy_cases[0], "length": "42"}
        legacy_failure = replay([legacy_bad])
        require_equal(checker, OP, legacy_bad, 2, legacy_failure.returncode, kind="protocol_error")
        require_equal(checker, OP, legacy_bad, "", legacy_failure.stdout, kind="protocol_output")
        require_equal(checker, OP, legacy_bad, True, "unmodeled length" in legacy_failure.stderr,
                      kind="legacy_protocol_diagnostic")
        controls = (("minor", 16), ("length", "-1"), ("length", "03"),
                    ("length", str(2**63)), ("iterator", "lazy"), ("pull", False),
                    ("reduction", "value"), ("yield_count", -1), ("yield_count", 65),
                    ("yield_count", None))
        for key, bad in controls:
            one = {**cases[0], key: bad}
            result = replay([one])
            require_equal(checker, OP, one, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, one, "", result.stdout, kind="protocol_output")

    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(
        checker, OP, cases, expected, observed,
        [script, script.with_name("conformance_evidence.py"),
         spec / "Main.lean", spec / "FMeanCustody.lean"],
    )
    print(f"{len(cases)} unweighted fmean cases matched CPython {sys.version.split()[0]}; "
          f"{len(legacy_cases)} legacy rows preserved; {len(controls)+1} controls rejected")


if __name__ == "__main__":
    main()
