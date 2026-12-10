"""Check versioned, bounded lifetime observations for pairwise result custody."""
import json
import subprocess
import sys
import tempfile
import weakref
from itertools import pairwise
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "itertools.pairwise_result_lifetime"


def observe(length, duration):
    references = []

    class Item:
        def __init__(self, label):
            self.label = label

    class Source:
        def __iter__(self):
            return self

        def __next__(self):
            label = len(references)
            if label == length:
                raise StopIteration
            item = Item(label)
            references.append(weakref.ref(item))
            return item

    def alive():
        return [i for i, item in enumerate(references) if item() is not None]

    wrapper = pairwise(Source())
    held = None
    result = []
    for request in range(1, length + 3):
        pair = next(wrapper, None)
        if request == 1 and duration > 0:
            held = pair
        answer = None if pair is None else [item.label for item in pair]
        del pair
        result.append(["request", answer, alive()])
        if request == duration:
            held = None
            result.append(["release_held", alive()])
    del held
    result.append(["release_held", alive()])
    del wrapper
    result.append(["release_wrapper", alive()])
    return result


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_itertools_pairwise_lifetime.py python_spec")
    if hasattr(sys, "_is_gil_enabled") and not sys._is_gil_enabled():
        raise SystemExit("pairwise lifetime witness requires immediate GIL CPython reference semantics")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/stdlib/itertools_pairwise_cached_lifetime.py"
    subprocess.run([sys.executable, fixture], check=True, capture_output=True, timeout=15)
    modern = sys.version_info[:2] >= (3, 13)
    rows = [[n, duration, modern] for n in range(11) for duration in range(n + 4)]
    expected = [observe(n, duration) for n, duration, _ in rows]
    with tempfile.TemporaryDirectory(prefix="molt-pairwise-lifetime-") as directory:
        path = Path(directory) / "request.json"

        def replay(cases):
            path.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}), encoding="utf-8")
            return subprocess.run([checker, path], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in ([], [-1, 0, modern], [11, 0, modern], [2, 6, modern], [2, 0, "modern"]):
            result = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
        other = [2, 0, not modern]
        opposite = read_reply(checker, OP, replay([other]), 1)
        require_equal(checker, OP, other, True, opposite[0] != observe(2, 0), kind="wrong_version_detected")
    formal = script.parents[1]
    record_reference_pass(checker, OP, rows, expected, actual, [
        script, fixture, script.with_name("conformance_evidence.py"),
        formal / "lean/MoltPython/Spec/Main.lean", formal / "lean/MoltPython/Spec/Pairwise.lean",
    ])
    print(f"{len(rows)} pairwise lifetime traces matched CPython {sys.version.split()[0]}; five wire controls rejected")


if __name__ == "__main__":
    main()
