"""Check selected one-octet CPython identity observations using the spec executable."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "bytes.identity_exact_octet"
PINS = {(3, 12, 16): 312, (3, 13, 18): 313, (3, 14, 10): 314, (3, 15, 2): 315}


def observe(octet):
    payload = repr(bytes((octet,)))
    # Use two independent CPython code objects, not a host constant-folded is.
    expected = eval(compile(payload, "<byte-identity-1>", "eval"))
    other = eval(compile(payload, "<byte-identity-2>", "eval"))
    assert expected is other
    keep = octet in (10, 13)
    data = bytes((octet, 105)) if keep else bytes((octet, 10, 105))
    return [
        data.splitlines(keep)[0] is expected,
        bytes([octet]) is expected,
        bytes((octet,)) is expected,
        bytes.fromhex(f"{octet:02x}") is expected,
        bytes((octet, 105))[:1] is expected,
    ]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_byte_identity.py /path/to/python_spec")
    pin = PINS.get(tuple(sys.version_info[:3]))
    if pin is None:
        raise SystemExit("a supported pinned CPython reference is required")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = [{"pin": pin, "octet": n} for n in range(256)]
    expected = [observe(n) for n in range(256)]
    with tempfile.TemporaryDirectory(prefix="molt-byte-identity-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}), encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        values = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, expected, values)
        for bad in ({"pin": 316, "octet": 1}, {"pin": pin, "octet": 256}, {"pin": pin, "octet": True}):
            rejected = run([bad])
            require_equal(checker, OP, bad, 2, rejected.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", rejected.stdout, kind="protocol_output")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(
        checker, OP, inputs, expected, values,
        [script, script.with_name("conformance_evidence.py"), spec / "Main.lean",
         spec / "ByteIdentity.lean", spec / "SplitLines.lean"],
    )
    print(f"{len(inputs)} exact octet tuples agreed with CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
