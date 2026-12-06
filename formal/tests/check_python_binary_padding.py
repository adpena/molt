"""Replay admitted binary padding values, base result types, and receiver identity."""

from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "bytes.padding_identity"
SUPPORTED_MINOR = {(3, minor) for minor in range(12, 16)}


class BytesChild(bytes):
    pass


class BytearrayChild(bytearray):
    pass


RECEIVERS = {
    "bytes": bytes,
    "bytes-subclass": BytesChild,
    "bytearray": bytearray,
    "bytearray-subclass": BytearrayChild,
}


def row(receiver, data, width, fill=32, method="center"):
    return dict(receiver=receiver, data=list(data), width=width, fill=fill, method=method)


def observe(r):
    x = RECEIVERS[r["receiver"]](memoryview(bytes(r["data"])))
    args = (r["width"],) if r["method"] == "zfill" else (r["width"], bytes([r["fill"]]))
    y = getattr(x, r["method"])(*args)
    return dict(payload=list(y), aliases=x is y, type=type(y).__name__)


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython" or tuple(sys.version_info[:2]) not in SUPPORTED_MINOR:
        raise SystemExit("usage on a supported CPython pin: check_python_binary_padding.py /path/to/python_spec")
    executable = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    fixture = script.parents[2] / "tests/differential/basic/str_bytes_center_odd_padding.py"
    fixture_cases = [
        row("bytes", b"ab", 5), row("bytes", b"abc", 6), row("bytes", b"xy", 7),
        row("bytes", b"abcd", 7), row("bytes", b"q", 6), row("bytes", b"ab", 5, 42),
        row("bytearray", b"ab", 5), row("bytearray", b"abc", 6),
        row("bytearray", b"xy", 7, 46),
    ]
    sample = [b"", b"a", b"ab", b"abc", b"abcd", b"000", b"+", b"-", b"+1", b"-2", b"\x00\xff", b" \t"]
    values = fixture_cases + [
        row(r, x, n, fill, op)
        for r in RECEIVERS for x in sample
        for n in sorted({-64, -1, 0, 1, len(x)-1, len(x), len(x)+1, len(x)+2, len(x)+3, 11, 64})
        for op in ("center", "ljust", "rjust", "zfill") for fill in ((32,) if op == "zfill" else (0, 32, 42, 255))
    ]
    expected = [observe(x) for x in values]
    actual = []
    with tempfile.TemporaryDirectory(prefix="molt-binary-padding-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}), encoding="utf-8")
            return subprocess.run([executable, request], capture_output=True, text=True, timeout=20)

        for offset in range(0, len(values), 384):
            chunk = values[offset:offset+384]
            actual.extend(read_reply(executable, OP, run(chunk), len(chunk)))
        compare_rows(executable, OP, values, expected, actual)
        for replacement in ({"data": [256]}, {"data": [0] * 65}, {"receiver": "other"},
                            {"method": "expandtabs"}, {"fill": 256}, {"width": 65}, {"width": True}):
            bad = {**values[0], **replacement}
            rejected = run([bad])
            require_equal(executable, OP, bad, 2, rejected.returncode, kind="protocol_error")
            require_equal(executable, OP, bad, "", rejected.stdout, kind="protocol_output")

    fixture_digest = sha256(fixture.read_bytes()).hexdigest()
    lines = subprocess.check_output([sys.executable, str(fixture)], text=True).splitlines()
    if sha256(fixture.read_bytes()).hexdigest() != fixture_digest:
        raise RuntimeError("center fixture changed during execution")
    selected = [ascii((bytes if x["type"] == "bytes" else bytearray)(x["payload"]))
                for x in actual[:len(fixture_cases)]]
    compare_rows(executable, OP, fixture_cases, lines[16:25], selected)
    sources = [script, script.with_name("conformance_evidence.py"), fixture,
               spec / "Main.lean", spec / "BinaryPadding.lean", spec / "BinaryAffix.lean"]
    record_reference_pass(executable, OP, values, expected, actual, sources)
    record_reference_pass(executable, OP, fixture_cases, lines[16:25], selected, sources,
        executed_fixture=fixture, executed_fixture_sha256=fixture_digest,
        fixture_observation_id="bytes.center-odd-padding-projection")
    print(f"{len(values)} binary padding cases and {len(selected)} exact fixture projections agreed with CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
