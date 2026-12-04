"""Versioned reference observations for str.translate mapping effects."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import CapturedWitness, compare_rows, read_reply, record_reference_pass

OP = "str.translate_custody"


def wire(reply):
    kind, *args = reply
    if kind in ("int", "bool"):
        return dict(kind="code", value=int(args[0]))
    if kind == "text":
        return dict(kind="str", value=[ord(c) for c in args[0]])
    return dict(kind={"key": "copy", "lookup": "copy", "index": "copy",
                      "delete": "erase", "raise": "failure", "bad": "invalid"}[kind])


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_str_translate.py /path/to/python_spec")
    exe = Path(sys.argv[1]).resolve(strict=True)
    here = Path(__file__).resolve()
    fixture = here.parent / "fixtures/string_translate_reference.py"
    cases = fixture.with_name("string_translate_cases.json")
    fixture_capture = CapturedWitness.read(fixture)
    cases_capture = CapturedWitness.read(cases)
    raw = json.loads(cases_capture.source)
    labels = [row[0] for row in raw]
    if len(labels) != 24 or len(set(labels)) != 24:
        raise RuntimeError("incomplete or duplicated translation matrix")
    witness = fixture_capture.namespace()["witness"]
    inputs = [dict(text=[ord(c) for c in text], scripts=[
        dict(key=ord(k), replies=list(map(wire, replies))) for k, replies in streams.items()
    ]) for _, text, streams in raw]
    expected = [dict(events=events, result=result) for _, events, result in map(witness, raw)]
    with tempfile.TemporaryDirectory(prefix="molt-translate-") as tmp:
        request = Path(tmp) / "request.json"

        def invoke(rows):
            request.write_text(json.dumps(dict(version=1, operation=OP, inputs=rows)))
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=30)

        observed = read_reply(exe, OP, invoke(inputs), len(inputs))
        compare_rows(exe, OP, inputs, expected, observed)
        copy = dict(key=97, replies=[dict(kind="copy")])
        bad = [
            dict(text=[0x110000], scripts=[]),
            dict(text=[97], scripts=[dict(key=97, replies=[])]),
            dict(text=[97], scripts=[dict(key=97, replies=[dict(kind="unknown")])]),
            dict(text=[97], scripts=[dict(key=97, replies=[dict(kind="str", value=[-1])])]),
            dict(text=[97], scripts=[copy, copy]),
        ]
        for row in bad:
            result = invoke([row])
            if result.returncode != 2 or result.stdout:
                raise RuntimeError(f"accepted malformed translation row: {row}")

    spec = here.parents[1] / "lean/MoltPython/Spec"
    for item in (fixture_capture, cases_capture):
        if CapturedWitness.read(item.path).digest != item.digest:
            raise RuntimeError("translation source changed after capture")
    record_reference_pass(exe, OP, inputs, expected, observed,
                          [here, fixture, cases, here.with_name("conformance_evidence.py"),
                           spec / "StringTranslate.lean", spec / "Main.lean"])
    print(f"24 translation observations matched CPython {sys.version.split()[0]}; 5 malformed controls passed")


if __name__ == "__main__":
    main()
