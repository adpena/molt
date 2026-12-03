"""Replay the existing exact fromkeys observations without rewriting the guest fixture."""
from contextlib import redirect_stdout
from copy import deepcopy
from io import StringIO
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_dict_fromkeys.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "dict.fromkeys_custody"
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/call_argument_expansion_custody.py"
    with redirect_stdout(StringIO()):
        module = runpy.run_path(str(fixture))
    observations = []
    for name in ("fromkeys_protocol", "fromkeys_existing_result"):
        witness = module[name]
        try:
            witness.__globals__["print"] = lambda *args: observations.append(deepcopy(args))
            witness()
        finally:
            del witness.__globals__["print"]
    sources = ("dict", "set", "frozenset")
    rows = [("cached", source, 0) for source in sources]
    rows.extend((("generic", "iterable", 0), ("subtype", "iterable", 0)))
    rows.extend(("existing", source, n) for source in sources for n in (1, 8))
    expected = json.loads(json.dumps(observations))
    assert [x[0] for x in expected] == [f"fromkeys-{case}" for case, _, _ in rows]
    inputs = [dict(minor=sys.version_info.minor, case=case, source=source, initial_size=n)
              for case, source, n in rows]
    with tempfile.TemporaryDirectory(prefix="molt-fromkeys-") as d:
        f = Path(d) / "request.json"

        def run(batch):
            f.write_text(json.dumps({"version": 1, "operation": op, "inputs": batch}),
                         encoding="utf-8")
            return subprocess.run([checker, f], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(inputs), len(inputs))
        compare_rows(checker, op, inputs, expected, reply)
        for key, value in (("minor", 16), ("source", "missing"), ("initial_size", 4)):
            invalid = dict(inputs[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, inputs, expected, reply, [
        script, fixture, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "DictFromKeys.lean",
    ])
    print(f"{len(inputs)} dict.fromkeys custody traces matched CPython "
          f"{sys.version.split()[0]}; 3 invalid requests rejected")


if __name__ == "__main__":
    main()
