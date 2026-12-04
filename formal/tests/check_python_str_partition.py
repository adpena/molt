"""Check codepoint partition, separator admission, and exact operand reuse."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import CapturedWitness, compare_rows, read_reply, record_reference_pass

OP = "str.partition_custody"


def prepare(row):
    sep = row["separator"]
    kind = {str: "str", int: "int", type(None): "none"}[type(sep)]
    return dict(source=list(map(ord, row["source"])), separator_kind=kind,
                separator=list(map(ord, sep)) if kind == "str" else [],
                op=row["op"], receiver_subclass=row["receiver_subclass"],
                separator_subclass=row["separator_subclass"])


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_str_partition.py /path/to/python_spec")
    exe = Path(sys.argv[1]).resolve(strict=True)
    here = Path(__file__).resolve()
    fixture = CapturedWitness.read(here.parent / "fixtures/string_partition_reference.py")
    rows = fixture.namespace()["track"]()
    keys = [(r["label"], r["op"], r["receiver_subclass"], r["separator_subclass"]) for r in rows]
    if len(rows) != 112 or len(set(keys)) != 112:
        raise RuntimeError("incomplete or duplicate partition matrix")
    inputs = list(map(prepare, rows))
    expected = []
    for row in rows:
        result = dict(row["result"])
        if "values" in result:
            result["values"] = [list(map(ord, part)) for part in result["values"]]
            result["exact"] = list(result["exact"])
        expected.append(result)
    with tempfile.TemporaryDirectory(prefix="molt-string-partition-") as tmp:
        request = Path(tmp) / "request.json"

        def invoke(data):
            request.write_text(json.dumps(dict(version=1, operation=OP, inputs=data)))
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=30)

        observed = read_reply(exe, OP, invoke(inputs), len(inputs))
        compare_rows(exe, OP, inputs, expected, observed)
        bad = [dict(inputs[0], op="replace"), dict(inputs[0], source=[0x110000]),
               dict(inputs[0], separator=[0x110000]), dict(inputs[0], separator_kind="bool"),
               dict(inputs[0], separator_kind="int", separator_subclass=True)]
        for row in bad:
            reply = invoke([row])
            if reply.returncode != 2 or reply.stdout:
                raise RuntimeError(f"accepted malformed partition request: {row}")
    spec = here.parents[1] / "lean/MoltPython/Spec"
    if CapturedWitness.read(fixture.path).digest != fixture.digest:
        raise RuntimeError("partition witness changed during replay")
    record_reference_pass(exe, OP, inputs, expected, observed,
                          [here, fixture.path, here.with_name("conformance_evidence.py"),
                           spec / "StringPartition.lean", spec / "Main.lean"])
    print(f"112 string partition observations matched CPython {sys.version.split()[0]}; "
          "5 malformed controls passed")


if __name__ == "__main__":
    main()
