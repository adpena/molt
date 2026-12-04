"""Replay bytes/bytearray join lifecycle using existing CPython observations."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import (CapturedWitness, compare_rows, read_reply,
                                  record_reference_pass, require_equal)

LABELS = {
    "join-separator": ("edited_separator", "blocked_resize"),
    "join-separator-released": ("edited_release", "blocked_release"),
    "join-error-release": ("error_release",),
    "join-exporter-memory-error": ("bytes_exporter_error", "array_exporter_error"),
    "managed-result": ("repeated_result",),
    "managed-events": ("repeated_leases",),
}


def json_value(value):
    if isinstance(value, (bytes, bytearray)):
        return {"kind": type(value).__name__, "hex": value.hex()}
    if isinstance(value, (list, tuple)):
        return [json_value(element) for element in value]
    return value


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython" or not __debug__:
        raise SystemExit("usage (unoptimized CPython): check_python_bytes_join.py /path/to/python_spec")
    executable = Path(sys.argv[1]).resolve(strict=True)
    operation = "builtin.bytes_join_custody"
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/bytes_constructors.py"
    positions = dict.fromkeys(LABELS, 0)
    inputs, expected = [], []

    def capture(label, *tail):
        if not isinstance(label, str) or label not in LABELS:
            return
        if label.startswith("managed-") and tail[0] != "join":
            return
        case = LABELS[label][positions[label]]
        positions[label] += 1
        inputs.append({"minor": sys.version_info.minor, "case": case})
        expected.append(json_value((label, *tail)))

    snapshot = CapturedWitness.read(fixture)
    snapshot.namespace({"print": capture})
    assert all(positions[key] == len(cases) for key, cases in LABELS.items())
    with tempfile.TemporaryDirectory(prefix="molt-bytes-join-") as d:
        request = Path(d) / "request.json"

        def run(batch):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": batch}),
                               encoding="utf-8")
            return subprocess.run([executable, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(executable, operation, run(inputs), len(inputs))
        compare_rows(executable, operation, inputs, expected, reply)
        for key, value in (("minor", 11), ("minor", 16), ("case", "")):
            invalid = dict(inputs[0], **{key: value})
            require_equal(executable, operation, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(executable, operation, inputs, expected, reply, [
        script, fixture, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "BufferCustody.lean",
    ], executed_fixture=fixture, executed_fixture_sha256=snapshot.digest)
    print(f"{len(inputs)} bytes join custody traces matched CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
