"""Compare ordinary iterable bytearray.extend staging with pinned CPython."""
import ast
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import CapturedWitness, compare_rows, read_reply, record_reference_pass, require_equal

OPERATION = "sequence.bytearray_extend"

def inputs():
    keys=["len_value","len_value_borrowed","len_lookup","len_negative","hint_lookup","hint_negative","hint_bad","hint_notimpl","hint_mutate","item_fault","next_fault","iter_fault","self_cursor"]
    item=dict(events=["next0","index"],kind="item",byte=66)
    stop=dict(events=["next1"],kind="stop")
    requests=[]
    for mode in keys:
        errors={"len_lookup":"hint-id","len_negative":"ValueError","hint_lookup":"hint-id","hint_negative":"ValueError","hint_bad":"TypeError"}
        events=["source.len"]+(["source.hint"] if mode not in ("len_value","len_value_borrowed","len_lookup","len_negative") else [])
        acquire=["source.iter"]
        if mode=="self_cursor": events,acquire=["cursor.hint"],["cursor.iter"]
        if mode=="iter_fault": events=[]
        hint=dict(events=events,appended=[88] if mode=="hint_mutate" else [],capacity=None if mode in errors else 1,error=errors.get(mode))
        steps=[dict(item),dict(stop)]
        if mode=="item_fault": steps[0].update(byte=None,conversion_error="ValueError")
        if mode=="next_fault": steps[1].update(kind="failure",error="source-id")
        requests.append(dict(acquire_events=acquire,original=[65],borrowed=mode=="len_value_borrowed",
            acquisition_error="source-id" if mode=="iter_fault" else None,hint=hint,steps=steps))
    return keys, requests

def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_bytearray_extend.py /path/to/python_spec")
    script = Path(__file__).resolve()
    exe = Path(sys.argv[1]).resolve(strict=True)
    spec = script.parents[1] / "lean/MoltPython/Spec"
    fixture = script.parents[2] / "tests/differential/basic/bytearray_extend_hint.py"
    snapshot = CapturedWitness.read(fixture)
    actual_stdout = StringIO()
    with redirect_stdout(actual_stdout):
        snapshot.namespace()
    keys, rows = inputs()
    expected = []
    for expected_key, line in zip(keys, actual_stdout.getvalue().splitlines(), strict=True):
        mode, outcome, destination, trace = line.split(" ", 3)
        assert mode == expected_key
        expected.append([outcome, list(destination.encode("ascii")), ast.literal_eval(trace)])
    with tempfile.TemporaryDirectory(prefix="molt-extend-hints-") as directory:
        path = Path(directory) / "request.json"

        def run(items):
            path.write_text(json.dumps({"version": 1, "operation": OPERATION, "inputs": items}), encoding="utf-8")
            return subprocess.run([exe, path], capture_output=True, text=True, timeout=25)

        actual = read_reply(exe, OPERATION, run(rows), len(rows))
        compare_rows(exe, OPERATION, rows, expected, actual)
        for invalid in ({"original": [256]}, {"steps": [{"events": [], "kind": "bogus"}]},
                        {"steps": rows[0]["steps"][:1]}):
            row = dict(rows[0], **invalid)
            require_equal(exe, OPERATION, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(
        exe, OPERATION, rows, expected, actual,
        [script, script.with_name("conformance_evidence.py"), fixture, spec / "Main.lean",
         spec / "NextProtocol.lean", spec / "BytearrayExtend.lean"],
        executed_fixture=fixture, executed_fixture_sha256=snapshot.digest,
        fixture_observation_id="sequence.bytearray_extend.iterable-hint-and-commit", validated_sources=(snapshot,),
    )
    print(f"{len(rows)} bytearray extension traces matched CPython {sys.version.split()[0]}; 3 invalid requests rejected")

if __name__ == "__main__":
    main()
