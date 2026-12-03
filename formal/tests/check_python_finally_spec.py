#!/usr/bin/env python3
"""Compare the terminal finally rule with fixed CPython control transfers."""

import itertools
import json
import subprocess
import sys
import tempfile
import warnings
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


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


def activation_events(first, second, nested):
    events = [
        {"event": "resume", "caller": first},
        {"event": "observe"},
        {"event": "enter", "identity": "local"},
        {"event": "observe"},
    ]
    if nested:
        events.extend([{"event": "enter", "identity": "inner"}, {"event": "observe"}])
    events.extend([
        {"event": "suspend"},
        {"event": "resume", "caller": second},
        {"event": "observe"},
    ])
    if nested:
        events.extend([{"event": "leave"}, {"event": "observe"}])
    events.extend([{"event": "leave"}, {"event": "observe"}, {"event": "finish"}])
    return events


def cpython_handled_activation(first, second, nested):
    # All exceptions have the same class. Only identity can distinguish them.
    objects = {n: ValueError(n) for n in ("caller1", "caller2", "local", "inner")}
    trace = []

    def label(error):
        if error is None:
            return None
        for name, obj in objects.items():
            if obj is error:
                return name
        raise AssertionError("unexpected exception identity")

    def observer():
        # An ordinary callback is an observer, not part of the generator frame.
        exc = sys.exception()
        trace.append(None if exc is None else {
            "identity": label(exc), "context": label(exc.__context__),
            "cause": label(exc.__cause__), "suppressed": exc.__suppress_context__,
        })

    def generator():
        observer()
        try:
            raise objects["local"]
        except ValueError:
            observer()
            if nested:
                try:
                    raise objects["inner"]
                except ValueError:
                    observer()
                    yield
                    observer()
                observer()
            else:
                yield
                observer()
        observer()

    activation = generator()

    def run(exhausted):
        try:
            next(activation)
        except StopIteration:
            if not exhausted:
                raise AssertionError("generator finished before suspension") from None
        else:
            if exhausted:
                raise AssertionError("generator failed to finish")
        observer()

    def invoke(caller, exhausted):
        if caller is None:
            run(exhausted)
        else:
            try:
                raise objects[caller]
            except ValueError:
                run(exhausted)

    invoke(first, False)
    invoke(second, True)
    return trace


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
            [checker, request], capture_output=True, text=True, timeout=20, check=False,
        )
        outcomes = read_reply(checker, "control.finally", result, len(inputs))
        compare_rows(checker, "control.finally", inputs, expected, outcomes)
        script = Path(__file__).resolve()
        spec = script.parents[1] / "lean/MoltPython/Spec"
        evidence_sources = [
            script, script.with_name("conformance_evidence.py"),
            spec / "Main.lean", spec / "ControlProtocol.lean",
            spec / "CellStore.lean", spec / "StatementExit.lean",
        ]
        # Divergence is model-only; the CPython receipt must omit that row.
        record_reference_pass(
            checker, "control.finally", inputs[:count_cpython],
            expected[:count_cpython], outcomes[:count_cpython], evidence_sources,
        )
        link_inputs = list(exception_cases())
        request.write_text(json.dumps({
            "version": 1, "operation": "control.finally_exception", "inputs": link_inputs,
        }), encoding="utf-8")
        result = subprocess.run(
            [checker, request], capture_output=True, text=True, timeout=20, check=False,
        )
        outcomes = read_reply(checker, "control.finally_exception", result, len(link_inputs))
        link_expected = [cpython_exception(case) for case in link_inputs]
        compare_rows(checker, "control.finally_exception", link_inputs, link_expected, outcomes)
        invalid = {"ambient": None, "pending": None, "cleanup": {"kind": "reraise"}}
        request.write_text(json.dumps({
            "version": 1, "operation": "control.finally_exception", "inputs": [invalid],
        }), encoding="utf-8")
        rejected = subprocess.run([checker, request], capture_output=True, timeout=20)
        require_equal(checker, "control.finally_exception", invalid, 2,
                      rejected.returncode, kind="protocol_error")
        record_reference_pass(checker, "control.finally_exception", link_inputs,
                              link_expected, outcomes, evidence_sources)
        activation_cases = list(itertools.product([None, "caller1"], [None, "caller2"], [False, True]))
        activation_inputs = [activation_events(*case) for case in activation_cases]
        request.write_text(json.dumps({
            "version": 1, "operation": "control.handled_activation", "inputs": activation_inputs,
        }), encoding="utf-8")
        result = subprocess.run([checker, request], capture_output=True, text=True, timeout=20)
        outcomes = read_reply(checker, "control.handled_activation", result, len(activation_inputs))
        compare_rows(checker, "control.handled_activation", activation_inputs,
                     [cpython_handled_activation(*case) for case in activation_cases], outcomes)
        invalid_activation = [{"event": "leave"}]
        request.write_text(json.dumps({
            "version": 1, "operation": "control.handled_activation", "inputs": [invalid_activation],
        }), encoding="utf-8")
        rejected = subprocess.run([checker, request], capture_output=True, timeout=20)
        require_equal(checker, "control.handled_activation", invalid_activation, 2,
                      rejected.returncode, kind="protocol_error")
    print(f"{len(activation_cases)} handled activation traces matched CPython {sys.version.split()[0]}")
    print(f"{len(link_inputs)} finally exception identity and link observations matched "
          f"CPython {sys.version.split()[0]}")
    print(f"{count_cpython} terminal finally combinations matched CPython {sys.version.split()[0]}; "
          "1 model-only divergence check passed")


if __name__ == "__main__":
    main()
