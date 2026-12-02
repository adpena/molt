"""Field-cache authority controls, not CPython or product execution receipts."""

from copy import deepcopy
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal


def cases():
    old = {
        "address": 1, "birth": 10, "name": "x", "slot": 1,
        "ordinary": True, "epoch": 42,
        "mro": [
            {"address": 1, "birth": 10, "target": None, "getattribute": None,
             "getattr": None, "unrelated": 1},
            {"address": 2, "birth": 20, "target": None, "getattribute": 0,
             "getattr": None, "unrelated": 1},
        ],
    }
    # Each row fixes independently whether the old plan is reusable, whether
    # generic lookup can still use a direct read, and which physical slot.
    edits = (
        ("unchanged", lambda _w: None, True, 1),
        ("renew-layout", lambda w: w.update(slot=0), False, 0),
        ("clear-layout", lambda w: w.update(slot=None), False, None),
        ("foreign-layout", lambda w: w.update(ordinary=False), False, None),
        ("other-name", lambda w: w.update(name="y"), False, 1),
        ("recycled-address", lambda w: w.update(birth=11), False, 1),
        ("other-class", lambda w: w.update(address=3), False, 1),
        ("parent-recycled", lambda w: w["mro"][1].update(birth=21), False, 1),
        ("target-inserted-here", lambda w: w["mro"][0].update(target=10), False, None),
        ("target-inserted-parent", lambda w: w["mro"][1].update(target=12), False, None),
        ("custom-getattribute", lambda w: w["mro"][0].update(getattribute=2), False, None),
        ("getattr-installed", lambda w: w["mro"][0].update(getattr=3), False, None),
        ("default-removed", lambda w: w["mro"][1].update(getattribute=None), False, None),
        ("mro-changed", lambda w: w["mro"].reverse(), False, 1),
        ("unrelated-name", lambda w: w["mro"][0].update(unrelated=17), True, 1),
    )
    for edit, dictionary, ready, start_admitted in itertools.product(
        edits, (False, True), (False, True), (False, True)
    ):
        label, change, compatible, slot = edit
        before, after = deepcopy(old), deepcopy(old)
        if not start_admitted:
            before["ordinary"] = False
        change(after)
        if label != "unchanged":
            after["epoch"] += 1
        retained = start_admitted and compatible
        words = [3, 5] if ready else [None, None]
        generic = None if dictionary or slot is None else words[slot]
        row = {"before": before, "after": after, "dictionary": dictionary, "words": words}
        yield row, [start_admitted, retained, retained and label == "unchanged",
                    generic if retained else None, generic]


def main():
    if len(sys.argv) != 2:
        raise SystemExit("usage: check_field_receipt.py /path/to/python_spec")
    exe = Path(sys.argv[1]).resolve(strict=True)
    op = "compiler.field_receipt"
    inputs, expected = map(list, zip(*cases(), strict=True))
    with tempfile.TemporaryDirectory(prefix="molt-field-receipt-") as d:
        request = Path(d) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(exe, op, run(inputs), len(inputs))
        compare_rows(exe, op, inputs, expected, actual)
        for key, bad in (("mro", []), ("name", ""), ("birth", True)):
            invalid = deepcopy(inputs[0])
            invalid["after"][key] = bad
            require_equal(exe, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    print(f"{len(inputs)} field receipt controls passed; 3 invalid requests rejected")


if __name__ == "__main__":
    main()
