"""Observe explicit list.clear publication before a last-owner finalizer."""
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "list.clear_publication"


def observe(row):
    class Receiver(list):
        __slots__ = ("label",)

    owner = Receiver() if row["subclass"] else []
    if row["subclass"]:
        owner.label = "live"
    events = []

    class Victim:
        def __del__(self):
            events.append([list.__len__(owner), getattr(owner, "label", None)])
            if row["append"]:
                list.append(owner, "callback")

    victim = None
    if row["occupied"]:
        victim = Victim()
        list.append(owner, victim)
        if not row["held"]:
            victim = None
    list.clear(owner)
    first = ["clear", events.copy(), list(owner), getattr(owner, "label", None)]
    victim = None
    second = ["release", events.copy(), list(owner), getattr(owner, "label", None)]
    return [first, second]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_list_clear_publication.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    rows = [dict(subclass=slot, held=held, append=append, occupied=occupied)
            for slot, held, append, occupied in itertools.product((False, True), repeat=4)
            if not held or occupied]
    with tempfile.TemporaryDirectory(prefix="molt-list-clear-") as directory:
        path = Path(directory) / "request.json"

        def run(inputs):
            path.write_text(json.dumps({"version": 1, "operation": OP, "inputs": inputs}))
            return subprocess.run([checker, path], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, OP, run(rows), len(rows))
        expected = [observe(row) for row in rows]
        compare_rows(checker, OP, rows, expected, reply)
        for patch in ({"append": 3}, {"occupied": False, "held": True}, {"subclass": None}):
            invalid = dict(rows[0], **patch)
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    script = Path(__file__).resolve()
    specs = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, reply, [
        script, script.with_name("conformance_evidence.py"), specs / "Main.lean",
        specs / "ListProtocol.lean", specs / "ListStore.lean",
    ])
    print(f"{len(rows)} list clear publication traces matched CPython {sys.version.split()[0]}; "
          "3 malformed inputs rejected")


if __name__ == "__main__":
    main()
