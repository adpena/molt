"""Compare the named BaseException dictionary-state projection with CPython."""
import ast
from hashlib import sha256
import itertools
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "exception.state_restoration"
ID = "exception.setstate-live-dictionary-values"
KINDS = ("dict", "State")
ACTIONS = ("keep", "replace", "fail", "bad-key", "none", "non-dict")
LINE = re.compile(r"(dict|State) ([a-z-]+) (None|same-error|TypeError) (True|False) (old|new|absent) True (\[.*\])")


def project(stdout):
    output = []
    rows = stdout.splitlines()
    labels = list(itertools.product(KINDS, ACTIONS))
    if len(rows) != len(labels):
        raise ValueError("fixture output has missing or extra rows")
    for line, label in zip(rows, labels, strict=True):
        match = LINE.fullmatch(line)
        if match is None or match.group(1, 2) != label:
            raise ValueError(f"unexpected fixture row: {line!r}")
        _, _, outcome, first, tail, trace_text = match.groups()
        trace = ast.literal_eval(trace_text)
        if not isinstance(trace, list) or any(type(event) is not str for event in trace):
            raise ValueError("malformed fixture event trace")
        output.append(dict(first=first == "True", tail=tail, outcome=outcome, trace=trace))
    return output


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_exception_state.py /path/to/python_spec")
    exe = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    root = script.parents[2]
    fixture = root / "tests/differential/basic/exception_setstate_live_values.py"
    data = fixture.read_bytes()
    source_hash = sha256(data).hexdigest()
    inputs = [dict(minor=sys.version_info.minor, kind=kind, action=action)
              for kind, action in itertools.product(KINDS, ACTIONS)]
    with tempfile.TemporaryDirectory() as folder:
        staged = Path(folder) / fixture.name
        staged.write_bytes(data)
        observed = subprocess.run([sys.executable, "-I", staged], capture_output=True,
                                  text=True, check=True, timeout=20)
        if observed.stderr:
            raise ValueError(f"unexpected fixture stderr: {observed.stderr}")
        expected = project(observed.stdout)
        request = Path(folder) / "request.json"

        def run(rows):
            request.write_text(json.dumps(dict(version=1, operation=OP, inputs=rows)), encoding="utf-8")
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(exe, OP, run(inputs), len(inputs))
        compare_rows(exe, OP, inputs, expected, actual)
        for invalid in (dict(minor=16), dict(kind="mapping"), dict(action="delete")):
            row = dict(inputs[0], **invalid)
            require_equal(exe, OP, row, 2, run([row]).returncode, kind="protocol_error")
    spec = root / "formal/lean/MoltPython/Spec"
    record_reference_pass(exe, OP, inputs, expected, actual,
                          [script, script.with_name("conformance_evidence.py"), spec / "Main.lean",
                           spec / "ExceptionState.lean", fixture],
                          executed_fixture=fixture, executed_fixture_sha256=source_hash,
                          fixture_observation_id=ID)
    print(f"{len(inputs)} state-restoration observations matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
