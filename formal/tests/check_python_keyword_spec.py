#!/usr/bin/env python3
"""Compare an executable mapping-unpack effect model to real Python syntax."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal


def run(surface, shape):
    trace = []
    original = AttributeError("item")
    recheck = RuntimeError("recheck")

    class Mapping:
        reads = 0

        @property
        def keys(self):
            self.reads += 1
            trace.append("read:keys")
            if self.reads == 2 and shape == "vanishing":
                raise AttributeError("gone")
            if self.reads == 2 and shape == "broken":
                raise recheck
            return self.enumerate

        def enumerate(self):
            trace.append("call:keys")
            return ("x",)

        def __getitem__(self, key):
            trace.append("item:" + key)
            if shape in ("duplicate", "good"):
                return 2
            raise original

    class NoKeys:
        def __getattr__(self, key):
            trace.append("missing:" + key)
            raise AttributeError(key)

    def target(**kw):
        trace.append("target")
        return [list(pair) for pair in kw.items()]

    candidate = NoKeys() if shape == "absent" else Mapping()
    prefix = {"x": 1} if shape == "duplicate" else {}
    try:
        if surface == "display":
            out = [list(pair) for pair in {**prefix, **candidate}.items()]
        else:
            out = target(**prefix, **candidate)
    except Exception as e:
        out = [type(e).__name__, e is original, e is recheck, e.__context__ is original]
    return {"events": trace, "outcome": out}



def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_keyword_spec.py /path/to/python_spec")
    executable = Path(sys.argv[1]).resolve(strict=True)
    operation = "call.expand_keywords"
    inputs = []
    expected = []
    for site in ("display", "call"):
        for shape in ("present", "absent", "vanishing", "broken", "duplicate", "good"):
            if shape == "absent":
                initial = "missingKeys"
            else:
                status = {"vanishing": "absent", "broken": "raises"}.get(shape, "present")
                initial = {"value": {"recheck": status, "fails": shape not in ("duplicate", "good")}}
            inputs.append({"minor": sys.version_info.minor, "site": site,
                           "overlap": shape == "duplicate", "initial": initial})
            expected.append(run(site, shape))
    with tempfile.TemporaryDirectory(prefix="molt-kw-spec-") as tmp:
        request = Path(tmp) / "request.json"

        def invoke(rows):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([executable, request], capture_output=True, text=True, timeout=20)

        result = read_reply(executable, operation, invoke(inputs), len(inputs))
        compare_rows(executable, operation, inputs, expected, result)
        invalid = dict(inputs[0], minor=16)
        require_equal(executable, operation, invalid, 2, invoke([invalid]).returncode, kind="protocol_error")
    print(f"{len(inputs)} keyword-expansion traces matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
