"""Exact-reference custody for selected neutral operations on set storage."""
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import CapturedWitness, compare_rows, read_reply, record_reference_pass

OP = "set.result_custody"
RECEIVERS = ("frozen", "frozen_sub", "set", "set_sub")
OPERATIONS = ("constructor", "copy", "union", "intersection", "difference",
              "union_self", "intersection_self", "union_empty_tuple")


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_set_result_custody.py /path/to/python_spec")
    exe = Path(sys.argv[1]).resolve(strict=True)
    here = Path(__file__).resolve()
    fixture = here.parent / "fixtures/set_result_custody.py"
    captured = CapturedWitness.read(fixture)
    rows = captured.namespace()["run"]()
    keys = [(name, filled, operation)
            for name in RECEIVERS for filled in (False, True) for operation in OPERATIONS]
    if len(rows) != len(keys) or [tuple(r[:3]) for r in rows] != keys:
        raise RuntimeError("incomplete or duplicated set result matrix")
    if any(type(r[1]) is not bool for r in rows):
        raise RuntimeError("unexpected source storage case")
    inputs = [{"receiver": name, "operation": op, "storage": [17, 23] if filled else []}
              for name, filled, op, _ in rows]
    expected = [row[3] for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-set-result-") as tmp:
        request = Path(tmp) / "request.json"

        def invoke(cases):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}))
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=30)

        observed = read_reply(exe, OP, invoke(inputs), len(inputs))
        compare_rows(exe, OP, inputs, expected, observed)
        wrong_neutral_alias = [{**r, "same": True}
                             if c["receiver"] == "frozen" and c["operation"] not in ("copy", "constructor")
                             else r for c, r in zip(inputs, observed, strict=True)]
        wrong_subclass_alias = [{**r, "same": True}
                                if c["receiver"] == "frozen_sub" and c["operation"] in ("copy", "constructor")
                                else r for c, r in zip(inputs, observed, strict=True)]
        if (sum(a != b for a, b in zip(expected, wrong_neutral_alias, strict=True)) != 12
                or sum(a != b for a, b in zip(expected, wrong_subclass_alias, strict=True)) != 4):
            raise RuntimeError("the witness failed to distinguish a broad alias rule")
        bad = (dict(inputs[0], receiver="unknown"), dict(inputs[0], operation="intersection_other"),
               dict(inputs[0], storage=[23, 17]), dict(inputs[0], storage=[17, 17]),
               dict(inputs[0], storage=[-17]))
        for case in bad:
            result = invoke([case])
            if result.returncode != 2 or result.stdout:
                raise RuntimeError(f"accepted malformed set result case: {case}")

    spec = here.parents[1] / "lean/MoltPython/Spec"
    if sha256(fixture.read_bytes()).hexdigest() != captured.digest:
        raise RuntimeError("set result witness changed after capture")
    record_reference_pass(exe, OP, inputs, expected, observed,
                          [here, fixture, here.with_name("conformance_evidence.py"),
                           spec / "SetResultCustody.lean", spec / "Main.lean"])
    print(f"64 custody cases matched CPython {sys.version.split()[0]}; "
          "3 positive callback, 16 forbidden alias, and 5 malformed controls passed")


if __name__ == "__main__":
    main()
