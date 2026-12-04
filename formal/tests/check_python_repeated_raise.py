"""Run repeated explicit raises on CPython, comparing physical link observations."""
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def project(fixture):
    io_buffer = io.StringIO()
    with redirect_stdout(io_buffer):
        runpy.run_path(str(fixture))
    lines = io_buffer.getvalue().splitlines()
    assert len(lines) == 14, lines
    rows, expected = [], []
    for i, case in enumerate((
        "across frame", "same frame", "cycle", "unrelated cycle", "suppress", "self", "no active"
    )):
        line, restored = lines[i * 2:i * 2 + 2]
        assert line.startswith(case + " "), (case, line)
        flags = line[len(case) + 1:].split()
        assert len(flags) == (2 if i >= 5 else 5)
        assert all(flag in ("True", "False") for flag in flags) and flags[0] == "True"
        assert restored == "restore True", restored
        graph = [("terminal", "stale")]
        if case in ("cycle", "unrelated cycle"):
            graph.extend([("current", "bridge"),
                          ("bridge", "terminal" if case == "cycle" else "current")])
        active = "terminal" if case == "self" else None if case == "no active" else "current"
        rows.append(dict(minor=sys.version_info.minor, identity="terminal", active=active,
                         placement="local" if case == "same frame" else "callee",
                         graph=graph, mode="suppress" if case == "suppress" else "implicit"))
        asserts_chain = active == "current"
        context = active if asserts_chain else "stale"
        assert flags[1] == "True", (case, flags)
        if asserts_chain:
            assert flags[2] == "True" and flags[4] == "True", (case, flags)
        expected.append(dict(
            exception=dict(identity="terminal", context=context, cause=None,
                           suppressed=asserts_chain and flags[3] == "True"),
            cut="bridge" if case == "cycle" else None, restored=active,
        ))
    return rows, expected


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_repeated_raise.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/raise_context_custody.py"
    rows, expected = project(fixture)
    op = "control.repeated_raise"
    with tempfile.TemporaryDirectory(prefix="molt-repeated-raise-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, expected, reply)
        bad = [dict(rows[0], minor=16), dict(rows[0], mode="bare"),
               dict(rows[0], graph=[("terminal", "a"), ("terminal", "b")]),
               dict(rows[0], placement="unknown"), dict(rows[0], identity=""),
               dict(rows[0], graph=[("terminal", "")])]
        for invalid in bad:
            require_equal(checker, op, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, fixture, script.with_name("conformance_evidence.py"),
        spec_sources / "Main.lean", spec_sources / "ControlProtocol.lean",
        spec_sources / "StatementExit.lean",
    ])
    print(f"{len(rows)} repeated raise cases matched CPython {sys.version.split()[0]}; "
          f"{len(bad)} invalid requests rejected")


if __name__ == "__main__":
    main()
