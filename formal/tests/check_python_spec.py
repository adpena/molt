#!/usr/bin/env python3
"""Differential check for the executable, exact-int Python specification."""

import argparse
import json
import subprocess
import sys
import tempfile
from pathlib import Path


def oracle(a: int, b: int) -> dict:
    try:
        q, r = divmod(a, b)
        return {"return": [q, r]}
    except ZeroDivisionError:
        return {"raise": "ZeroDivisionError"}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checker", type=Path)
    parser.add_argument("--build", action="store_true")
    args = parser.parse_args()
    if sys.implementation.name != "cpython":
        raise SystemExit("the differential oracle requires CPython")
    if args.build:
        subprocess.run(["lake", "build", "python_spec"], check=True, timeout=240)
    checker = args.checker.resolve(strict=True)
    signed = range(-64, 65)
    large = [
        -(1 << 521), -(1 << 63), -(1 << 63) - 1, -(1 << 31),
        -3, -1, 0, 1, 3, 1 << 31, 1 << 63, (1 << 521) + 1,
    ]
    inputs = list(dict.fromkeys(
        [(a, b) for a in signed for b in signed]
        + [(a, b) for a in large for b in large]
    ))
    expected = [oracle(*pair) for pair in inputs]
    request = {"version": 1, "operation": "int.divmod", "inputs": inputs}
    with tempfile.TemporaryDirectory(prefix="molt-python-spec-") as tmp:
        path = Path(tmp) / "request.json"

        def run(body: dict) -> subprocess.CompletedProcess:
            path.write_text(json.dumps(body), encoding="utf-8")
            return subprocess.run(
                [checker, path], capture_output=True, text=True, timeout=20, check=False,
            )

        result = run(request)
        result.check_returncode()
        reply = json.loads(result.stdout)
        if reply.get("version") != 1:
            raise AssertionError("missing or wrong spec protocol version")
        for pair, actual, wanted in zip(inputs, reply["outputs"], expected, strict=True):
            if actual != wanted:
                raise AssertionError((pair, actual, wanted))
        for wrong in (dict(request, version=2), dict(request, operation="not-covered")):
            if run(wrong).returncode != 2:
                raise AssertionError("invalid request was not rejected")
    print(f"{len(inputs)} exact-int cases matched CPython {sys.version.split()[0]}; 2 invalid requests rejected")


if __name__ == "__main__":
    main()
