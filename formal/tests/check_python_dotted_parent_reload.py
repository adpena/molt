"""Reference-only check of cold dotted imports after a registry removes the parent."""
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import CapturedWitness, compare_rows, read_reply, record_reference_pass

OP = "import.dotted_parent_reload"
APIS = ("public_importlib", "builtin_fromlist")
OBJECTS = {"_molt_parent_disappearance": "parent", "_molt_parent_disappearance.leaf": "child"}


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_dotted_parent_reload.py /path/to/python_spec")
    exe = Path(sys.argv[1]).resolve(strict=True)
    here = Path(__file__).resolve()
    fixture = here.parent / "fixtures/dotted_parent_reload.py"
    captured = CapturedWitness.read(fixture)
    docs = []
    captured.namespace({"print": lambda text: docs.append(json.loads(text))})
    expected_keys = [(api, mode) for api in APIS for mode in (False, True)]
    if len(docs) != len(expected_keys):
        raise RuntimeError("incomplete dotted parent replay")
    minor = sys.version_info.minor
    inputs = []
    expected = []
    for row, key in zip(docs, expected_keys, strict=True):
        api, drop, events, returned_child, attached_child, parent_at_second = row
        if (api, drop) != key or type(drop) is not bool:
            raise RuntimeError("unexpected or duplicated dotted parent case")
        if returned_child is not True or attached_child is not True:
            raise RuntimeError("CPython did not return and attach the registry child")
        if parent_at_second is not (minor == 15):
            raise RuntimeError("second child registry lookup absent or saw the wrong parent state")
        inputs.append({"minor": minor, "drop_parent": drop})
        expected.append([f"{effect}:{OBJECTS[name]}" for effect, name in events])

    with tempfile.TemporaryDirectory(prefix="molt-dotted-reload-") as tmp:
        request = Path(tmp) / "request.json"

        def run(inputs):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": inputs}))
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=30)

        observed = read_reply(exe, OP, run(inputs), len(inputs))
        compare_rows(exe, OP, inputs, expected, observed)
        alternate = [dict(case, minor=14 if minor == 15 else 15) for case in inputs]
        wrong = read_reply(exe, OP, run(alternate), len(alternate))
        for i in range(0, len(inputs), 2):
            clean = expected[i]
            changed = clean[:2] + ["remove:parent", *clean[:2]] + clean[2:]
            if (expected[i + 1] != (changed if minor == 15 else clean)
                    or wrong[i] != clean or wrong[i + 1] != (clean if minor == 15 else changed)):
                raise RuntimeError(f"dotted parent reload did not distinguish Python epochs: {inputs[i:i+2]}")
        malformed = (dict(inputs[0], minor=11), dict(inputs[0], minor=16),
                     dict(inputs[0], drop_parent="true"), {"minor": minor})
        for bad in malformed:
            rejected = run([bad])
            if rejected.returncode != 2 or rejected.stdout:
                raise RuntimeError(f"accepted malformed dotted parent request: {bad}")

    spec = here.parents[1] / "lean/MoltPython/Spec"
    if sha256(fixture.read_bytes()).hexdigest() != captured.digest:
        raise RuntimeError("formal dotted parent witness changed after capture")
    record_reference_pass(exe, OP, inputs, expected, observed,
                          [here, fixture, here.with_name("conformance_evidence.py"),
                           spec / "ImportAdmission.lean", spec / "Main.lean"])
    print(f"4 CPython parent reload cases matched {sys.version.split()[0]}; "
          "2 wrong-epoch rows differ; 4 malformed requests rejected")


if __name__ == "__main__":
    main()
