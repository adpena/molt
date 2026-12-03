"""Observe exception note argument admission and list publication in CPython."""

import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


class Text(str):
    pass


class Notes(list):
    def append(self, value):
        raise AssertionError("Python append override must not execute")


def observe(note_kind, lookup, setter):
    events = []
    marker = RuntimeError("attribute hook")
    note = {"text": "new note", "subclass": Text("new note"), "number": 42, "none": None}[note_kind]
    existing = Notes(["old"]) if lookup == "subclass" else ["old"]
    published = []
    replacement = ["replacement"]

    class Hooked(Exception):
        @property
        def __notes__(self):
            events.append("get")
            if lookup == "raises":
                raise marker
            if lookup == "found":
                return existing
            raise AttributeError("not yet assigned")

        @__notes__.setter
        def __notes__(self, value):
            events.append("set-empty" if type(value) is list and not value else "set-not-empty")
            published.append(value)
            if setter == "raises":
                raise marker
            self.retained = replacement if setter == "replace" else value

    hooked = lookup in ("missing", "raises", "found")
    exc = Hooked() if hooked else Exception()
    if lookup in ("existing", "subclass"):
        exc.__notes__ = existing
    elif lookup == "wrong":
        exc.__notes__ = ("old",)
    try:
        returned = exc.add_note(note)
    except TypeError as error:
        if published or (not hooked and lookup == "plain-missing" and hasattr(exc, "__notes__")):
            raise AssertionError("invalid input published a list") from error
        if existing != ["old"]:
            raise AssertionError("invalid input appended an item") from error
        return [events, ["raise", type(error).__name__, str(error)]]
    except RuntimeError as error:
        if any(value for value in published):
            raise AssertionError("failed setter observed appended note") from error
        return [events, ["raise", type(error).__name__, "same-exception" if error is marker else "other"]]
    if returned is not None:
        raise AssertionError("add_note must return None")
    if lookup in ("existing", "subclass", "found"):
        destination, target = "existing", existing
        if not hooked and exc.__notes__ is not existing:
            raise AssertionError("an existing list was replaced")
        if len(existing) != 2 or existing[0] != "old":
            raise AssertionError("the existing list was not appended to")
    else:
        target = published[0] if hooked else exc.__notes__
        retained = exc.retained if hooked else exc.__notes__
        destination = "published" if retained is target else "detached"
        if len(target) != 1 or (destination == "detached" and retained != ["replacement"]):
            raise AssertionError("the new list was not appended to independently")
    return [events, ["return", destination, "same-note" if target[-1] is note else "copied-note"]]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_exception_notes.py /path/to/python_spec")
    exe = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    root = script.parents[1] / "lean/MoltPython/Spec"
    operation = "exception.notes_custody"
    lookup_setter = [(mode, "keep") for mode in ("plain-missing", "existing", "subclass", "wrong", "raises", "found")]
    lookup_setter += [("missing", setter) for setter in ("keep", "replace", "raises")]
    rows = [dict(minor=sys.version_info.minor, note=note, lookup=lookup, setter=setter)
            for note, (lookup, setter) in itertools.product(("text", "subclass", "number", "none"), lookup_setter)]
    expected = [observe(row["note"], row["lookup"], row["setter"]) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-note-custody-") as tmp:
        request = Path(tmp) / "input.json"

        def run(inputs):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": inputs}), encoding="utf-8")
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(exe, operation, run(rows), len(rows))
        compare_rows(exe, operation, rows, expected, actual)
        for invalid in ({"minor": 16}, {"note": "invalid"}, {"lookup": "invalid"}, {"setter": "invalid"}):
            row = dict(rows[0], **invalid)
            require_equal(exe, operation, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(exe, operation, rows, expected, actual,
                          [script, script.with_name("conformance_evidence.py"), root / "Main.lean", root / "ExceptionNotes.lean"])
    print(f"{len(rows)} exception note custody observations matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
