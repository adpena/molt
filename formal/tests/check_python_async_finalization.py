"""CPython oracle for asynchronous generator hook capture and finalization."""

import gc
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import warnings

from conformance_evidence import compare_rows, read_reply, require_equal

OP = "generator.async_finalization"


def finish(aw, expected):
    try:
        result = aw.send(None)
    except StopIteration as exc:
        assert exc.value == expected
    else:
        raise AssertionError(f"unexpected inner suspension: {result}")


def observe(case):
    saved = sys.get_asyncgen_hooks()
    events = []
    failure = LookupError("failed firstiter")

    async def body():
        try:
            events.append("enter")
            yield 11
        finally:
            events.append("finally")

    g = body()
    identity = id(g)

    def first_a(obj):
        assert id(obj) == identity
        events.append("firstiter:A")
        if case["first_raises"]:
            raise failure

    def first_b(obj):
        assert id(obj) == identity
        events.append("firstiter:B")

    def final_a(obj):
        assert id(obj) == identity
        events.append("finalizer:A")
        finish(obj.aclose(), None)

    def final_b(obj):
        assert id(obj) == identity
        events.append("finalizer:B")
        finish(obj.aclose(), None)

    method = case["method"]
    stage = case["stage"]
    try:
        sys.set_asyncgen_hooks(firstiter=first_a, finalizer=final_a if case["has_finalizer"] else None)
        if method != "never":
            try:
                if method == "anext":
                    created = g.__anext__()
                elif method == "asend":
                    created = g.asend(None)
                elif method == "athrow":
                    created = g.athrow(failure)
                else:
                    created = g.aclose()
            except LookupError as exc:
                assert exc is failure and case["first_raises"]
                events.append("same:firstiter_error")
                exc.__traceback__ = None  # Drop the hook frame that holds the generator.
            else:
                assert not case["first_raises"]
                # This projection does not compare unawaited-method warnings.
                with warnings.catch_warnings():
                    warnings.simplefilter("ignore", RuntimeWarning)
                    del created
        sys.set_asyncgen_hooks(firstiter=first_b, finalizer=final_b)
        if stage != "unstarted":
            finish(g.__anext__(), 11)
        if stage == "closed":
            finish(g.aclose(), None)
        elif stage == "exhausted":
            try:
                g.__anext__().send(None)
            except StopAsyncIteration:
                pass
            else:
                raise AssertionError("generator did not exhaust")
        before_drop = events.copy()
        del g
        gc.collect()
        return {"before_drop": before_drop, "after_drop": events[len(before_drop):]}
    finally:
        sys.set_asyncgen_hooks(*saved)


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_async_finalization.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = [dict(method=method, stage=stage, first_raises=raises, has_finalizer=finalizer)
              for method, stage, raises, finalizer in itertools.product(
                  ("anext", "asend", "athrow", "aclose"),
                  ("unstarted", "started", "closed", "exhausted"), (False, True), (False, True))]
    inputs.append(dict(method="never", stage="unstarted", first_raises=False, has_finalizer=True))
    with tempfile.TemporaryDirectory(prefix="molt-async-finalization-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, [observe(r) for r in inputs], actual)
        for changes in ({"method": "other"}, {"stage": "running"}, {"first_raises": "yes"},
                        {"method": "never", "stage": "started"}):
            invalid = dict(inputs[0], **changes)
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    print(f"{len(inputs)} async hook/finalizer traces matched CPython {sys.version.split()[0]}; "
          "4 invalid requests rejected")


if __name__ == "__main__":
    main()
