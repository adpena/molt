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


def exception_cases():
    for ambient, pending in itertools.product([None, "ambient"], [None, "pending"]):
        actions = [
            {"kind": "normal"},
            {"kind": "raise", "identity": "replacement", "cause_mode": "implicit"},
            {"kind": "raise", "identity": "replacement", "cause_mode": "suppress"},
            {"kind": "raise", "identity": "replacement", "cause_mode": "explicit", "cause": "explicit"},
        ]
        if ambient or pending:
            actions.append({"kind": "reraise"})
        if pending:
            actions.append({
                "kind": "raise", "identity": "replacement", "cause_mode": "explicit",
                "cause": "pending",
            })
        for cleanup in actions:
            yield {"ambient": ambient, "pending": pending, "cleanup": cleanup}


def cpython_exception(request):
    cleanup = request["cleanup"]
    objects = {
        "ambient": LookupError("ambient"),
        "pending": ValueError("pending"),
        "replacement": TypeError("replacement"),
        "explicit": ArithmeticError("explicit cause"),
    }

    def label(value):
        if value is None:
            return None
        for name, candidate in objects.items():
            if candidate is value:
                return name
        raise AssertionError("unexpected exception identity")

    observed = []

    def witness():
        try:
            if request["pending"]:
                raise objects[request["pending"]]
        finally:
            observed.append(label(sys.exception()))
            if cleanup["kind"] == "reraise":
                raise
            if cleanup["kind"] == "raise":
                replacement = objects[cleanup["identity"]]
                if cleanup["cause_mode"] == "explicit":
                    raise replacement from objects[cleanup["cause"]]
                if cleanup["cause_mode"] == "suppress":
                    raise replacement from None
                raise replacement

    try:
        if request["ambient"]:
            try:
                raise objects[request["ambient"]]
            except LookupError:
                witness()
        else:
            witness()
    except (LookupError, ValueError, TypeError) as exc:
        links = {
            "identity": label(exc), "context": label(exc.__context__),
            "cause": label(exc.__cause__), "suppressed": exc.__suppress_context__,
        }
    else:
        links = None
    if len(observed) != 1:
        raise AssertionError(("expected one cleanup", observed))
    return {"cleanup_entered": True, "active": observed[0], "exception": links}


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
        link_inputs = list(exception_cases())
        request.write_text(json.dumps({
            "version": 1, "operation": "control.finally_exception", "inputs": link_inputs,
        }), encoding="utf-8")
        result = subprocess.run(
            [checker, request], capture_output=True, text=True, timeout=20, check=True,
        )
        reply = json.loads(result.stdout)
        if reply["version"] != 1:
            raise AssertionError("wrong finally exception protocol version")
        for source, actual in zip(link_inputs, reply["outputs"], strict=True):
            expected_exception = cpython_exception(source)
            if actual != expected_exception:
                raise AssertionError((source, actual, expected_exception))
        invalid = {"ambient": None, "pending": None, "cleanup": {"kind": "reraise"}}
        request.write_text(json.dumps({
            "version": 1, "operation": "control.finally_exception", "inputs": [invalid],
        }), encoding="utf-8")
        if subprocess.run([checker, request], capture_output=True, timeout=20).returncode != 2:
            raise AssertionError("unmodeled re-raise must fail closed")
    print(f"{len(link_inputs)} finally exception identity and link observations matched "
          f"CPython {sys.version.split()[0]}")
    print(f"{count_cpython} terminal finally combinations matched CPython {sys.version.split()[0]}; "
          "1 model-only divergence check passed")


if __name__ == "__main__":
    main()
