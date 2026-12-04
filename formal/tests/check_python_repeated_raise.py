"""Run repeated explicit raises on CPython, comparing physical link observations."""
from contextlib import redirect_stdout
from hashlib import sha256
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def project(fixture, source):
    io_buffer = io.StringIO()
    with redirect_stdout(io_buffer):
        exec(compile(source, str(fixture), "exec", dont_inherit=True),
             {"__name__": "<run_path>", "__file__": str(fixture)})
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


def project_tasks(source):
    result = subprocess.run([sys.executable, "-I", "-B", "-"], input=source,
                            capture_output=True, timeout=10, check=True)
    lines = result.stdout.decode("utf-8").splitlines()
    assert not result.stderr and len(lines) == 9, (lines, result.stderr)
    assert lines[:2] == ["caller True", "caller True"] and lines[-1] == "outside True", lines
    rows, expected = [], []
    for label, i in (("B", 2), ("A", 5)):
        observed_label, active, identity, context = lines[i].split()
        restored, cleared = lines[i + 1:i + 3]
        assert observed_label == label and (active, identity, context) == ("True",) * 3, lines
        assert restored == f"{label} restored True" and cleared == f"{label} cleared True", lines
        terminal, owned, stale = f"{label}-chosen", f"{label}-active", f"{label}-stale"
        # An awaiting sibling/caller is not the task's interpreter caller.
        # Compare only the owned-handler link, not scheduler equivalence.
        rows.append(dict(minor=sys.version_info.minor, identity=terminal, placement="resumed",
                         activation=dict(owned=[owned], caller=None),
                         graph=[(terminal, stale)], mode="implicit"))
        expected.append(dict(identity=terminal, context=owned, restored=owned))
    return rows, expected


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython" or not __debug__:
        raise SystemExit("usage (unoptimized CPython): check_python_repeated_raise.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/raise_context_custody.py"
    task_fixture = fixture.with_name("raise_context_across_task_suspend.py")
    source, task_source = fixture.read_bytes(), task_fixture.read_bytes()
    rows, expected = project(fixture, source)
    task_rows, task_expected = project_tasks(task_source)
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
        task_reply = [
            dict(identity=out["exception"]["identity"], context=out["exception"]["context"],
                 restored=out["restored"])
            for out in read_reply(checker, op, run(task_rows), len(task_rows))
        ]
        compare_rows(checker, op, task_rows, task_expected, task_reply)
        bad += [dict(task_rows[0], active=None),
                dict(task_rows[0], activation=dict(owned=[""], caller=None)),
                dict(task_rows[0], activation=dict(owned=[], caller="")),
                dict(rows[0], activation=dict(owned=[], caller=None))]
        for invalid in bad:
            require_equal(checker, op, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    common_sources = [script, script.with_name("conformance_evidence.py"),
                      spec_sources / "Main.lean", spec_sources / "ControlProtocol.lean",
                      spec_sources / "StatementExit.lean"]
    record_reference_pass(checker, op, rows, expected, reply, [fixture, *common_sources],
                          executed_fixture=fixture, executed_fixture_sha256=sha256(source).hexdigest())
    record_reference_pass(checker, op, task_rows, task_expected, task_reply,
                          [task_fixture, *common_sources], executed_fixture=task_fixture,
                          executed_fixture_sha256=sha256(task_source).hexdigest())
    print(f"{len(rows)} synchronous cases and {len(task_rows)} resumed task cases matched "
          f"CPython {sys.version.split()[0]}; {len(bad)} invalid requests rejected")


if __name__ == "__main__":
    main()
