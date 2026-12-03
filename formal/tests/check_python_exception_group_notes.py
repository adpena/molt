"""Observe the note copy and callback boundary of exception group derivation."""

import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def observe(mode, action, selector):
    events, installed = [], []
    marker, token = RuntimeError("guarded callback"), object()
    seed = object()

    class IterableNotes:
        def __iter__(self):
            events.append("iter")
            return iter([token])

    class SequenceNotes(IterableNotes):
        def __iter__(self):
            if mode == "iteration-error":
                events.append("iter")
                raise marker
            return super().__iter__()

        def __getitem__(self, index):
            events.append("getitem")
            return [token][index]

        def __len__(self):
            events.append("length")
            return 1

    original_notes = {
        "iter-only": IterableNotes(), "list": [token], "tuple": (token,), "text": "xy",
        "sequence": SequenceNotes(), "iteration-error": SequenceNotes(),
        "setter-error": [token], "empty": [],
    }.get(mode)

    class Target(ExceptionGroup):
        def __setattr__(self, key, value):
            if key == "__notes__":
                events.append("set")
                if mode == "setter-error":
                    raise marker
            super().__setattr__(key, value)

    class Source(ExceptionGroup):
        @property
        def __notes__(self):
            events.append("get")
            if mode == "getter-error":
                raise marker
            if mode == "absent":
                raise AttributeError("no notes")
            return original_notes

        def derive(self, items):
            events.append("derive-" + type(items[0]).__name__)
            target = Target(self.message, items)
            BaseException.__setattr__(target, "__notes__", [seed])
            return target

    source = Source("source", [ValueError(), TypeError()])
    try:
        result = getattr(source, action)({
            "ValueError": ValueError, "Exception": Exception, "KeyboardInterrupt": KeyboardInterrupt,
        }[selector])
    except RuntimeError as exc:
        return [events, ["raise", type(exc).__name__, "same-exception" if exc is marker else "other"]]

    def label(group):
        if group is None:
            return "absent"
        if group is source:
            return "original"
        notes = group.__notes__
        if type(notes) is not list:
            return "wrong-type"
        if notes is original_notes or any(notes is seen for seen in installed):
            return "aliased"
        installed.append(notes)
        if len(notes) == 1 and notes[0] is seed:
            return "unchanged"
        if len(notes) == 1 and notes[0] is token:
            return "fresh/same-element"
        if notes == ["x", "y"]:
            return "fresh/text-items"
        if notes == []:
            return "fresh/empty"
        return "wrong-content"

    parts = result if action == "split" else (result,)
    return [events, ["return", *(label(part) for part in parts)]]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_exception_group_notes.py /path/to/python_spec")
    exe = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    operation = "exception.group_notes_custody"
    modes = ("absent", "iter-only", "list", "tuple", "text", "sequence", "empty",
             "getter-error", "iteration-error", "setter-error")
    rows = [dict(minor=sys.version_info.minor, source=mode, action=action, selector=selector)
            for mode, action, selector in itertools.product(modes, ("split", "subgroup"),
                                                              ("ValueError", "Exception", "KeyboardInterrupt"))]
    expected = [observe(r["source"], r["action"], r["selector"]) for r in rows]
    with tempfile.TemporaryDirectory(prefix="molt-exception-group-notes-") as tmp:
        request = Path(tmp) / "request.json"

        def run(inputs):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": inputs}), encoding="utf-8")
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(exe, operation, run(rows), len(rows))
        compare_rows(exe, operation, rows, expected, actual)
        for invalid in ({"minor": 16}, {"source": "invalid"}, {"action": "invalid"}, {"selector": "invalid"}):
            row = dict(rows[0], **invalid)
            require_equal(exe, operation, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(exe, operation, rows, expected, actual,
                          [script, script.with_name("conformance_evidence.py"), spec / "Main.lean", spec / "ExceptionGroup.lean"])
    print(f"{len(rows)} derived-group notes observations matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
