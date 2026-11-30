#!/usr/bin/env python3
"""Compare the terminal finally rule with fixed CPython control transfers."""

import itertools
import json
import subprocess
import sys
import tempfile
import warnings
from pathlib import Path


def token(kind: str, payload: str | None = None) -> dict[str, str]:
    return {"kind": kind} if payload is None else {"kind": kind, "payload": payload}


def alternatives(phase: str, error: str):
    return [
        (token("fallthrough"), "pass"),
        (token("return", phase), f"return {phase!r}"),
        (token("raise", error), f"raise {error}({phase!r})"),
        (token("break"), "break"),
        (token("continue"), "continue"),
    ]


def observe(body: str, cleanup: str) -> dict:
    program = f"""
def witness(trace):
    for _ in range(1):
        try:
            trace.append("body")
            {body}
        finally:
            trace.append("cleanup")
            {cleanup}
        trace.append("fallthrough")
    else:
        trace.append("loop-else")
"""
    scope: dict = {}
    with warnings.catch_warnings():
        # 3.14+ warns about return/break/continue in finally. This checks
        # runtime semantics only, not that separate diagnostic obligation.
        warnings.simplefilter("ignore", SyntaxWarning)
        exec(compile(program, "<finally witness>", "exec"), scope)
    trace: list[str] = []
    try:
        result = scope["witness"](trace)
    except (ValueError, TypeError) as exc:
        observed = token("raise", type(exc).__name__)
    else:
        if result is not None:
            observed = token("return", result)
        elif "fallthrough" in trace:
            observed = token("fallthrough")
        elif "loop-else" in trace:
            observed = token("continue")
        else:
            observed = token("break")
    if trace[:2] != ["body", "cleanup"] or trace.count("cleanup") != 1:
        raise AssertionError((trace, observed))
    return {"cleanup_entered": "cleanup" in trace, "outcome": observed}


def main() -> None:
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_finally_spec.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = []
    expected = []
    for ((pending, body), (replacement, cleanup)) in itertools.product(
        alternatives("body", "ValueError"), alternatives("cleanup", "TypeError")
    ):
        inputs.append([pending, replacement])
        expected.append(observe(body, cleanup))
    count_cpython = len(inputs)
    inputs.append([token("diverge"), token("return", "unreachable")])
    expected.append({"cleanup_entered": False, "outcome": token("diverge")})
    with tempfile.TemporaryDirectory(prefix="molt-finally-spec-") as tmp:
        request = Path(tmp) / "request.json"
        request.write_text(json.dumps({
            "version": 1, "operation": "control.finally", "inputs": inputs,
        }), encoding="utf-8")
        result = subprocess.run(
            [checker, request], capture_output=True, text=True, timeout=20, check=True,
        )
        reply = json.loads(result.stdout)
        if reply["version"] != 1:
            raise AssertionError("wrong finally protocol version")
        for pair, got, want in zip(inputs, reply["outputs"], expected, strict=True):
            if got != want:
                raise AssertionError((pair, got, want))
    print(f"{count_cpython} terminal finally combinations matched CPython {sys.version.split()[0]}; "
          "1 model-only divergence check passed")


if __name__ == "__main__":
    main()
