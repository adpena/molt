"""Check when a Python numeric wrapper may try its right slot after the forward call."""
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import CapturedWitness, compare_rows, read_reply, record_reference_pass, require_equal

OP = "object.reflected_after_forward"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_reflected_after_forward.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/reflected_arithmetic_after_forward.py"
    snapshot = CapturedWitness.read(fixture)
    observations = []
    snapshot.namespace({"print": lambda text: observations.append(json.loads(text))})
    raw_trace_sha = sha256(json.dumps(observations, separators=(",", ":")).encode()).hexdigest()
    minor = sys.version_info.minor
    cases, expected = [], []
    assert len(observations) == 18
    for form, initially_same, result, trace, after in observations[:6]:
        assert after == ("Peer" if initially_same else "Left")
        assert result == "TypeError" and trace == ["forward"]
        cases.append(dict(minor=minor, form=form, right_admitted=not initially_same,
                          reflected_tried=False, same_after_forward=after == "Left", forward="decline"))
        expected.append(False)
    for form, scenario, result, trace in observations[6:]:
        gate = form != "pow3" or minor >= 14
        tried = scenario == "priority_declines" and gate
        forward = {"accept": "return", "raise": "raise"}.get(scenario, "decline")
        want_trace = (["reflect", "forward"] if tried else ["forward", "reflect"]
                      if gate and scenario == "live_peer" else ["forward"])
        want_result = ("marker" if scenario == "accept" or gate and scenario == "live_peer"
                       else "same error" if scenario == "raise" else "TypeError")
        assert result == want_result and trace == want_trace, (form, scenario, result, trace)
        cases.append(dict(minor=minor, form=form, right_admitted=True, reflected_tried=tried,
                          same_after_forward=False, forward=forward))
        expected.append("reflect" in trace[trace.index("forward") + 1:])

    incorrect_cases = (
        dict(cases[0], minor=16), dict(cases[0], form="unknown"),
        dict(cases[0], right_admitted=False, reflected_tried=True), dict(cases[0], forward="other"),
    )
    with tempfile.TemporaryDirectory(prefix="molt-reflected-forward-") as folder:
        request = Path(folder) / "request.json"
        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)
        reply = read_reply(checker, OP, run(cases), len(cases))
        compare_rows(checker, OP, cases, expected, reply)
        # First case starts as a live peer and converges to the same type.
        # The deliberately stale predicate *would* reflect here.
        assert cases[0]["right_admitted"] and cases[0]["same_after_forward"] and not reply[0]
        for bad in incorrect_cases:
            require_equal(checker, OP, bad, 2, run([bad]).returncode, kind="protocol_error")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, cases, expected, reply,
                          [script, fixture, script.with_name("conformance_evidence.py"),
                           spec / "NumericDispatch.lean", spec / "Main.lean"],
                          executed_fixture=fixture, executed_fixture_sha256=snapshot.digest)
    print(f"{len(cases)} CPython reflected continuations matched {sys.version.split()[0]}; "
          f"{len(incorrect_cases)} malformed requests rejected; raw trace digest {raw_trace_sha}")


if __name__ == "__main__":
    main()
