"""Differentially check the exact splitlines reference and linked guest source."""

import itertools
import json
from pathlib import Path
import random
import subprocess
import sys
import tempfile

from conformance_evidence import CapturedWitness, compare_rows, read_reply, record_reference_pass, require_equal

OP = "sequence.splitlines_exact"


def rows():
    alphabet = (0, 65, 10, 13, 11, 12, 28, 29, 30, 133, 31, 32, 255)
    extra = (8232, 8233, 8231, 0xD800, 0xDC00, 0x1F600, 0x10FFFF)
    for kind in ("str", "bytes", "bytearray"):
        samples = {(u,) for u in range(256)}
        samples.update(itertools.chain.from_iterable(itertools.product(alphabet, repeat=n) for n in range(4)))
        samples.add(tuple(range(256)))
        if kind == "str":
            samples.update(itertools.product((*alphabet, *extra), repeat=2))
            samples.update(itertools.product((10, 13, 8232, 8233, 0xD800), repeat=3))
        rng = random.Random(4223)
        choices = alphabet + extra if kind == "str" else alphabet
        for _ in range(100):
            samples.add(tuple(rng.choice(choices) for _ in range(rng.randrange(1, 128))))
        for seq in sorted(samples):
            for keep in (False, True):
                yield {"receiver": kind, "units": list(seq), "keep": keep}


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_splitlines.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/splitlines_exact_units.py"
    snapshot = CapturedWitness.read(fixture)
    printed = []
    namespace = snapshot.namespace({"print": printed.append})
    inputs = list(rows())
    expected = [namespace["observe"](x["receiver"], x["units"], x["keep"]) for x in inputs]
    witnessed = [dict(zip(("receiver", "units", "keep"), row, strict=True)) for row in namespace["CASES"]]
    assert len(witnessed) == len(printed) == 13
    with tempfile.TemporaryDirectory(prefix="molt-line-split-") as temp:
        request = Path(temp) / "request.json"

        def run(cases):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}), encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        found = []
        for start in range(0, len(inputs), 256):
            part = inputs[start:start + 256]
            result = read_reply(checker, OP, run(part), len(part))
            compare_rows(checker, OP, part, expected[start:start+len(part)], result)
            found.extend(result)
        actual = read_reply(checker, OP, run(witnessed), len(witnessed))
        compare_rows(checker, OP, witnessed, printed, actual)
        for case in ({"receiver": "bytes", "units": [256], "keep": False},
                     {"receiver": "str", "units": [0x110000], "keep": False},
                     {"receiver": "str", "units": [13], "keep": 1},
                     {"receiver": "tuple", "units": [13], "keep": False}):
            invalid = run([case])
            require_equal(checker, OP, case, 2, invalid.returncode, kind="protocol_error")
            require_equal(checker, OP, case, "", invalid.stdout, kind="protocol_output")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    paths = [script, fixture, script.with_name("conformance_evidence.py"),
             spec / "Main.lean", spec / "SplitLines.lean"]
    record_reference_pass(checker, OP, inputs, expected, found, paths)
    record_reference_pass(checker, OP, witnessed, printed, actual, paths,
                          executed_fixture=fixture, executed_fixture_sha256=snapshot.digest)
    print(f"{len(found)} grid and {len(actual)} exact fixture observations matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
