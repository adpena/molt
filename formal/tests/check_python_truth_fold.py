"""Check terminal ownership and error provenance for builtin all/any."""
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import (
    CapturedWitness,
    compare_rows,
    read_reply,
    record_reference_pass,
    require_equal,
)

def normalized(line):
    fold, scenario, outcome, text = line.split()
    effects = text.split(",")
    if scenario == "iter-error":
        # Verify acquisition failure in Python, but this model starts after acquisition.
        assert outcome == "ValueError:True" and effects == ["iter:error"]
        return None
    assert effects[:2] == ["iter", "next:item"]
    projected = ["pull"]
    tail = effects[2:]
    if scenario in ("stop", "substop", "fail"):
        expected_producer = {"stop": "producer:stop", "substop": "producer:substop", "fail": "producer:error"}[scenario]
        assert tail and tail.pop(0) == expected_producer
    if scenario == "truth-stop":
        # Python observes the item's finalizer after the iterator retires.
        # The earlier owned-reference release is sourced from CPython's C
        # implementation and checked only in the model theorem, not injected
        # into the observed Python row.
        assert tail == ["bool", "drop:iterator", "drop:item"]
        tail = tail[:-1]
    for event in tail:
        if event == "bool":
            projected.append("truth")
        elif event == "next:end":
            projected.append("pull")
        elif event in ("drop:stop-payload", "drop:substop-payload"):
            # This fixture has no independent owner of the terminal payload.
            # Its finalizer is an observable proxy, not an error-slot read.
            projected.append(event.replace("drop:", "stop-payload-retired:"))
        else:
            projected.append(event)
    return (
        {"fold": fold, "scenario": scenario, "minor": sys.version_info.minor},
        [outcome.replace(":True", ":same"), projected],
    )

def falsification_controls():
    failures = (
        "all truth-stop StopIteration:True iter,next:item,bool,drop:iterator",
        "all truth-stop StopIteration:True iter,next:item,bool,drop:iterator,drop:item,drop:item",
        "all truth-stop StopIteration:True iter,next:item,bool,drop:item,drop:iterator",
        "all stop True iter,next:item,producer:substop,drop:iterator,drop:stop-payload",
    )
    for example in failures:
        try:
            normalized(example)
        except AssertionError:
            continue
        raise AssertionError(f"incorrectly accepted artificial trace: {example}")

def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_truth_fold.py /path/to/python_spec")
    falsification_controls()
    exe = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    fixture = script.parents[2] / "tests/differential/basic/truth_fold_custody.py"
    snapshot = CapturedWitness.read(fixture)
    buf = StringIO()
    with redirect_stdout(buf):
        snapshot.namespace()
    lines = buf.getvalue().splitlines()
    assert len(lines) == 14 and len(set(lines)) == 14
    pairs = [pair for line in lines if (pair := normalized(line)) is not None]
    assert len(pairs) == 12
    rows, expected = map(list, zip(*pairs, strict=True))
    operation = "builtin.truth_fold"
    with tempfile.TemporaryDirectory(prefix="molt-truth-fold-") as root:
        request = Path(root) / "request.json"

        def run(inputs):
            request.write_text(
                json.dumps({"version": 1, "operation": operation, "inputs": inputs}),
                encoding="utf-8",
            )
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=25)

        actual = read_reply(exe, operation, run(rows), len(rows))
        compare_rows(exe, operation, rows, expected, actual)
        for invalid in ({"minor": 16}, {"fold": "sum"}, {"scenario": "iter-error"}):
            row = dict(rows[0], **invalid)
            require_equal(exe, operation, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(
        exe,
        operation,
        rows,
        expected,
        actual,
        [script, script.with_name("conformance_evidence.py"), fixture, spec / "Main.lean",
         spec / "NextProtocol.lean", spec / "TruthFold.lean"],
        executed_fixture=fixture,
        executed_fixture_sha256=snapshot.digest,
        fixture_observation_id="builtin.truth_fold.terminal-custody",
        validated_sources=(snapshot,),
    )
    print(f"{len(rows)} all/any traces matched CPython {sys.version.split()[0]}; 3 invalid requests rejected")

if __name__ == "__main__":
    main()
