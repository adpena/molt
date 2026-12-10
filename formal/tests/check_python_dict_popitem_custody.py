"""Compare popitem on exact dictionaries and subclasses containing deleted positions."""
import importlib.util
import itertools
import json
from pathlib import Path
import random
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "dict.popitem_custody"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_dict_popitem_custody.py /path/to/python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/dict_popitem_custody.py"
    spec = importlib.util.spec_from_file_location("popitem_reference_fixture", fixture)
    reference = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(reference)
    rng = random.Random(202612100710)
    inputs = [[i+1 if filled else None for i, filled in enumerate(flags)]
              for length in range(10) for flags in itertools.product((False, True), repeat=length)]
    inputs.extend([rng.randrange(10_000) if rng.randrange(4) else None
                   for _ in range(rng.randrange(24))] for _ in range(128))
    rows, expected = [], []
    for slots in inputs:
        exact = reference.observe(slots)
        subclass = reference.observe(slots, subclass=True)
        assert exact == subclass, (slots, exact, subclass)
        rows.append(dict(slots=slots))
        expected.append(exact)
    with tempfile.TemporaryDirectory(prefix="molt-dict-popitem-") as directory:
        source = Path(directory) / "request.json"

        def replay(cases):
            source.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}), encoding="utf-8")
            return subprocess.run([checker, source], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in ({}, {"slots": "a"}, {"slots": [0, {"not": "a slot"}]}, {"slots": [-1]}):
            result = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    formal = script.parents[1]
    record_reference_pass(checker, OP, rows, expected, actual, [script, fixture,
        script.with_name("conformance_evidence.py"), formal / "lean/MoltPython/Spec/Main.lean",
        formal / "lean/MoltPython/Spec/DictKeyIdentity.lean"])
    print(f"{len(rows)} popitem traces and subclass controls matched CPython {sys.version.split()[0]}; four wire controls rejected")


if __name__ == "__main__":
    main()
