"""Bounded set mutator contract, with observable commit timing."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "set.update_publication"


def observe(mode, raises):
    marker = LookupError("set mutation")
    callbacks = []
    if mode == "intersection":
        owner = {1, 2}

        def second():
            callbacks.append(sorted(owner))
            yield 2
            callbacks.append(sorted(owner))
            if raises:
                raise marker
            yield 1

        try:
            done = owner.intersection_update({1}, second())
        except LookupError as e:
            outcome = ["raised", e is marker]
        else:
            outcome = ["returned", done is None]
        return [callbacks, sorted(owner), outcome]

    if mode in ("difference_iterator", "symmetric_iterator"):
        owner = {0, 1}

        def source_iter():
            callbacks.append(sorted(owner))
            yield 0
            callbacks.append(sorted(owner))
            if raises:
                raise marker
            yield 2

        function = (owner.difference_update if mode == "difference_iterator"
                    else owner.symmetric_difference_update)
        try:
            done = function(source_iter())
        except LookupError as e:
            outcome = ["raised", e is marker]
        else:
            outcome = ["returned", done is None]
        return [callbacks, sorted(owner), outcome]

    class Key:
        def __init__(self):
            self.armed = False

        def __hash__(self):
            return 1

        def __eq__(self, other):
            if self.armed:
                callbacks.append(0 in owner)
                if raises:
                    raise marker
            return self is other

    stored, requested = Key(), Key()
    owner, source = {0, stored}, {0, requested}
    stored.armed = True
    function = owner.difference_update if mode == "difference" else owner.symmetric_difference_update
    try:
        done = function(source)
    except LookupError as e:
        outcome = ["raised", e is marker]
    else:
        outcome = ["returned", done is None]
    post = [0 in owner, len(owner), any(x is stored for x in owner),
            any(x is requested for x in owner)]
    return [callbacks, post, outcome]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_set_update_publication.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    rows = [dict(mode=mode, raises=raises)
            for mode in ("intersection", "difference", "symmetric",
                         "difference_iterator", "symmetric_iterator")
            for raises in (False, True)]
    with tempfile.TemporaryDirectory(prefix="molt-set-update-") as folder:
        request = Path(folder) / "request.json"

        def run(inputs):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": inputs}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, OP, run(rows), len(rows))
        expected = [observe(row["mode"], row["raises"]) for row in rows]
        compare_rows(checker, OP, rows, expected, reply)
        for malformed in (dict(mode="update", raises=True), dict(mode="difference", raises="yes")):
            require_equal(checker, OP, malformed, 2, run([malformed]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    specs = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, reply, [
        script, script.with_name("conformance_evidence.py"),
        specs / "Main.lean", specs / "SetDisjointness.lean",
    ])
    print(f"{len(rows)} set update publication traces matched CPython {sys.version.split()[0]}; "
          "2 malformed inputs rejected")


if __name__ == "__main__":
    main()
