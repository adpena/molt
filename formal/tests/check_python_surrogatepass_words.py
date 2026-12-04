"""Compare the Lean mathematical surrogate-pass encoding with pinned CPython."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass

OP = "text.surrogatepass_encoding"
UNICODE_COUNT = 0x110000


def cases():
    thresholds = (0, 0x80, 0x800, 0xD800, 0xDC00, 0xE000, 0x10000, 0x110000)
    return [
        [],
        *[[n] for t in thresholds for n in range(max(0, t - 2), min(t + 2, UNICODE_COUNT))],
        [0xD83D, 0xDE00], [0x1F600], [97, 0xFF, 0xD800, 0x10FFFF],
        [0, 128, 2048, 65536, 55296, 57343],
    ]


def expected(points):
    return list("".join(map(chr, points)).encode("utf-8", "surrogatepass"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("spec", type=Path)
    parser.add_argument("--exhaustive", action="store_true")
    args = parser.parse_args()
    if sys.implementation.name != "cpython":
        raise SystemExit("CPython oracle required")
    exe = args.spec.resolve(strict=True)
    inputs = [{"points": points} for points in cases()]
    oracle = [expected(row["points"]) for row in inputs]
    with tempfile.TemporaryDirectory(prefix="molt-surrogatepass-") as tmp:
        req = Path(tmp) / "request.json"

        def run(rows):
            req.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}))
            return subprocess.run([exe, req], capture_output=True, text=True, timeout=45)

        observed = read_reply(exe, OP, run(inputs), len(inputs))
        compare_rows(exe, OP, inputs, oracle, observed)
        for bad in ([-1], [0x110000], ["65536"], [True]):
            reply = run([{"points": bad}])
            if reply.returncode != 2 or reply.stdout:
                raise RuntimeError(f"accepted invalid code point: {bad}")
        if args.exhaustive:
            # Concatenation is homomorphic in both implementations. Compare
            # real CPython and Lean wire bytes, without giant receipt rows.
            for start in range(0, UNICODE_COUNT, 8192):
                points = list(range(start, min(start + 8192, UNICODE_COUNT)))
                batch = [{"points": points}]
                [value] = read_reply(exe, OP, run(batch), 1)
                compare_rows(exe, OP, [dict(first=start, count=len(points))],
                             [expected(points)], [value])
            print(f"{UNICODE_COUNT} individual code point encodings checked in contiguous batches")
    here = Path(__file__).resolve()
    spec = here.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(exe, OP, inputs, oracle, observed, [
        here, here.with_name("conformance_evidence.py"), spec / "Main.lean",
        spec / "AlignedTextSearch.lean", spec / "SurrogatePassWords.lean",
    ])
    print(f"{len(inputs)} surrogate-pass encoding cases matched CPython {sys.version.split()[0]}; "
          "4 malformed controls passed")


if __name__ == "__main__":
    main()
