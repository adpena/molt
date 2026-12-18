"""Check one-item unweighted fmean stage order and length exception context."""
import itertools
import json
from pathlib import Path
import statistics
import sys
import subprocess
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "statistics.fmean_unweighted_custody"

def observe(length, open_, pull, reduction):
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
            if events.count("next") == 1:
                return 4
            if pull == "broken":
                raise Broken("pull failed")
            raise StopIteration

    def fsum(iterable):
        events.append("fsum")
        if reduction == "broken":
            raise Broken("fsum failed")
        return float(sum(x for x in iterable))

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
        case["length"], case["iterator"], case["pull"], case["reduction"],
    )
    errors = {
        "len failed": "len:error",
        "iter failed": "iter:error",
        "pull failed": "pull:error",
        "fsum failed": "reduction:error",
    }
    assert context in (None, "NoSize"), context
    if description is None:
        outcome = "ok"
    elif result == "StatisticsError" and description == "fmean requires at least one data point":
        outcome = "empty"
    else:
        assert result == "Broken", result
        outcome = errors[description]
    return dict(trace=events, outcome=outcome, retains_len_error_context=context == "NoSize")


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_fmean_unweighted_custody.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    faults = ("ok", "broken")
    cases = [
        dict(minor=sys.version_info.minor, length=length, iterator=iterator,
             pull=pull, reduction=reduction)
        for length, iterator, pull, reduction in itertools.product(
            ("0", "3", "unsized", "broken"), faults, faults, faults,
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
        controls = (("minor", 16), ("length", "42"), ("iterator", "lazy"),
                    ("pull", False), ("reduction", "value"))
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
          f"{len(controls)} controls rejected")


if __name__ == "__main__":
    main()
