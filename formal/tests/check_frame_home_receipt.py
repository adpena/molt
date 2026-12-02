"""Mutation-resistant synthetic checks for finalized compiler frame-join receipts."""
from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import read_reply, require_equal


def cases():
    def raw(key, value, ty="i64"):
        return dict(key=key, value=value, type=ty, binding="raw",
                    normal=True, refcount_noop=True)

    base = {"type": "i64", "edges": [70, 21], "arrivals": [raw(70, 42), raw(21, 8)]}
    yield base, [42, 8]

    for changed in ("f64", "bool"):
        alternate = deepcopy(base)
        alternate["type"] = changed
        for edge in alternate["arrivals"]:
            edge["type"] = changed
        yield alternate, [42, 8]

    nested = deepcopy(base)
    nested["arrivals"][1]["binding"] = "joined"
    yield nested, [42, 8]
    mixed = deepcopy(nested)
    mixed["arrivals"][1]["type"] = "bool"
    yield mixed, None

    for field, values in (
        ("binding", ("top", "unknown", "unbound")),
        ("normal", (False,)),
        ("refcount_noop", (False,)),
        ("type", ("DynBox", "f64")),
        ("key", (70, 22)),
    ):
        for value in values:
            alternate = deepcopy(base)
            alternate["arrivals"][1][field] = value
            yield alternate, None

    for replacement in ([], [21, 70], [70, 21, 4], [70, 70]):
        alternate = dict(base, edges=replacement)
        yield alternate, None

    boxed = deepcopy(base)
    boxed["type"] = "DynBox"
    for edge in boxed["arrivals"]:
        edge["type"] = "DynBox"
    yield boxed, None

    partial = deepcopy(base)
    partial["arrivals"].pop()
    yield partial, None

    long = dict(base, edges=[62, 6, 7, 2],
                arrivals=[raw(62, 101), raw(6, 3), raw(7, 66), raw(2, 4)])
    yield long, [101, 3, 66, 4]


def replay_host_recipe():
    fixture = Path(__file__).with_name("data") / "frame_home_versioned_loop_exit.json"
    row = json.loads(fixture.read_bytes())
    if row["schema"] != "molt.frame-home.host-recipe.v1":
        raise ValueError("unexpected host frame-home recipe version")
    return row["proposal"], row["original_predecessor_values"]


def main():
    if len(sys.argv) != 2:
        raise SystemExit("usage: check_frame_home_receipt.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    operation = "tir.frame_home_receipt"
    controls = list(cases())
    controls.append(replay_host_recipe())
    with tempfile.TemporaryDirectory(prefix="molt-frame-home-receipt-") as directory:
        request = Path(directory) / "request.json"

        def run(rows):
            request.write_text(json.dumps(
                {"version": 1, "operation": operation, "inputs": rows}),
                encoding="utf-8")
            return subprocess.run([checker, request], check=False, capture_output=True,
                                  text=True, timeout=20)

        actual = read_reply(checker, operation, run([case for case, _ in controls]), len(controls))
        for i, ((case, wanted), result) in enumerate(zip(controls, actual, strict=True)):
            require_equal(checker, operation, case, wanted, result,
                          boundary="lean_frame_home", index=i)
        malformed = deepcopy(controls[0][0])
        malformed["arrivals"][0]["value"] = True
        require_equal(checker, operation, malformed, 2, run([malformed]).returncode,
                      boundary="lean_frame_home", kind="protocol_error")
    print(f"{len(controls)-1} isolated frame-home controls and one Rust host recipe passed; "
          "one malformed request rejected")


if __name__ == "__main__":
    main()
