import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import CapturedWitness, compare_rows, read_reply, record_reference_pass, require_equal
from power_dispatch_reference import observe, rows


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_power_dispatch.py /path/to/python_spec")
    operation = "object.power_dispatch"
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = list(rows())
    expected = [observe(row) for row in inputs]
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/power_dispatch_versioned.py"
    snapshot = CapturedWitness.read(fixture)
    observed_lines = []
    snapshot.namespace({"print": lambda result, events: observed_lines.append([result, list(events)])})
    minor = sys.version_info.minor
    fixture_inputs = [
        dict(minor=minor, form=form, relation=relation, forward="decline", reflected=reflected)
        for form, relation, reflected in (
            ("explicit-none", "overrides", "return"),
            ("ternary", "overrides", "return"),
            ("ternary", "unrelated", "raise"),
            ("ternary-slot", "same", "return"),
        )
    ]
    with tempfile.TemporaryDirectory(prefix="molt-power-dispatch-") as folder:
        request = Path(folder) / "request.json"

        def run(records):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": records}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, operation, run(inputs), len(inputs))
        compare_rows(checker, operation, inputs, expected, reply)
        fixture_rows = read_reply(checker, operation, run(fixture_inputs), len(fixture_inputs))
        fixture_results = []
        for i, (events, outcome) in enumerate(fixture_rows):
            views = [(("left" if slot == "pow" else "raises" if i == 2 else "right"),
                      argc, modulus_same and i != 3)
                     for slot, _, _, argc, modulus_same in events]
            result = {
                "returned": "same return", "callback-error": "same exception", "unsupported": "unsupported",
            }[outcome[0]]
            fixture_results.append([result, views])
        compare_rows(checker, operation, fixture_inputs, observed_lines, fixture_results)
        invalids = (
            dict(inputs[0], minor=16), dict(inputs[0], form="operators"),
            dict(inputs[0], relation="base"), dict(inputs[0], reflected="ignore"),
        )
        for invalid in invalids:
            require_equal(checker, operation, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, operation, inputs, expected, reply, [
        script, script.with_name("power_dispatch_reference.py"),
        script.with_name("conformance_evidence.py"), spec / "Main.lean", spec / "NumericDispatch.lean",
    ])
    record_reference_pass(checker, operation, fixture_inputs, observed_lines, fixture_results, [
        script, fixture, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "NumericDispatch.lean",
    ], executed_fixture=fixture, executed_fixture_sha256=snapshot.digest)
    print(f"{len(inputs)} grid and {len(fixture_inputs)} exact witness power-dispatch observations matched CPython {sys.version.split()[0]}; "
          f"{len(invalids)} invalid requests rejected")


if __name__ == "__main__":
    main()
