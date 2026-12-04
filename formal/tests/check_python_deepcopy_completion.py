"""Execute the reference fixtures on the selected CPython; compare Lean."""
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def project(scopes, chained):
    """Project identity labels only from actual identity observations."""
    values = []
    for i, line in enumerate(scopes):
        phase, kind, rest = line.split(" ", 2)
        assert phase == ("tuple", "keepalive")[i % 2]
        assert kind == ("KeyError", "SubKeyError", "RuntimeError")[i // 2]
        trace = "['child', 'tuple memo lookup']" if phase == "tuple" else "['append']"
        assert rest.startswith(trace + " "), (phase, kind, rest)
        choice = rest.removeprefix(trace + " ")
        if choice == "raised True" + ("" if phase == "tuple" else " True"):
            values.append({"outcome": "thrown", "error": 11, "handled": None})
        elif phase == "tuple" and choice == "returned True":
            values.append({"outcome": "retained"})
        elif phase == "keepalive" and choice == "returned True True True":
            values.append({"outcome": "replaced"})
        else:
            raise AssertionError((phase, kind, rest))
    for i, line in enumerate(chained):
        kind, rest = line.split(" ", 1)
        assert kind == ("KeyError", "ChildKeyError")[i]
        assert rest == "[('append', True), ('write', True)] True True", rest
        values.append({"outcome": "thrown", "error": 22, "handled": 11})
    assert len(scopes) == 6 and len(chained) == 2
    return values


def run_reference(path):
    out = io.StringIO()
    with redirect_stdout(out):
        runpy.run_path(str(path))
    return out.getvalue().splitlines()


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_deepcopy_completion.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    fixture_dir = script.parents[2] / "tests/differential/stdlib"
    scopes = fixture_dir / "copy_memo_error_scopes.py"
    chained = fixture_dir / "copy_keepalive_write_context.py"
    expected = project(run_reference(scopes), run_reference(chained))
    rows = [
        dict(minor=sys.version_info.minor, phase=phase, error=error, fail_write=write)
        for error in ("key-error", "key-error-subclass", "other")
        for phase, write in (("tuple-post-child", False), ("keepalive", False))
    ] + [
        dict(minor=sys.version_info.minor, phase="keepalive", error=error, fail_write=True)
        for error in ("key-error", "key-error-subclass")
    ]
    op = "stdlib.deepcopy_completion"
    with tempfile.TemporaryDirectory(prefix="molt-copy-completion-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, expected, reply)
        invalid = [
            dict(rows[0], phase="entry"),
            dict(rows[0], minor=16),
            dict(rows[0], error="unknown"),
            dict(rows[0], fail_write=True),
            dict(rows[-1], error="other"),
            dict(rows[-1], fail_write="yes"),
        ]
        for row in invalid:
            require_equal(checker, op, row, 2, run([row]).returncode, kind="protocol_error")
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, scopes, chained, script.with_name("conformance_evidence.py"),
        spec_sources / "Main.lean", spec_sources / "DeepcopyCompletion.lean",
    ])
    print(f"{len(rows)} deepcopy completion traces matched CPython {sys.version.split()[0]}; "
          f"{len(invalid)} invalid requests rejected")


if __name__ == "__main__":
    main()
