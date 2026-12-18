"""Bind the modeled annotation cache's post-callback state to real CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import (
    CapturedWitness, compare_rows, read_reply, record_reference_pass, require_equal,
)

OP = "annotation.cache_publication"
OWNERS = ("function", "class", "module")
OBS = "annotation.reentrant-cache-publication"

SCENARIOS = {
    "assign-value": ("assigned", None, "dictionary", "generated"),
    "assign-evaluator": (None, "later", "dictionary", "generated"),
    "assign-none": (None, None, "dictionary", "generated"),
    "assign-value-then-fail": ("assigned", None, "raised", "Witness"),
    "fail-then-retry": (None, "initial", "raised", "Witness"),
    "return-nondict": (None, "initial", "invalid_result", None),
}


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_annotation_cache_publication.py /path/to/python_spec")
    if sys.version_info < (3, 14):
        print("deferred annotation cache publication is not applicable before CPython 3.14")
        return
    checker = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    root = script.parents[2]
    model = root / "formal/lean/MoltPython/Spec"
    fixture = root / "tests/differential/basic/annotation_cache_publication.py"
    captured = CapturedWitness.read(fixture)
    observed = captured.namespace()["observations"]()
    expected_pairs = sorted((kind, action) for kind in OWNERS for action in SCENARIOS)
    require_equal(checker, OP, "exact owner/action coverage", expected_pairs,
                  sorted((kind, action) for kind, action, *_ in observed))
    seen = set()
    inputs, expected = [], []
    for kind, action, reads, retained, calls in observed:
        require_equal(checker, OP, [kind, action, "unique"], False, (kind, action) in seen)
        seen.add((kind, action))
        cache, fn, outcome, identity = SCENARIOS[action]
        inputs.append({"live_cache": cache, "live_evaluator": fn,
                       "outcome": {"kind": outcome, **({"identity": identity} if identity else {})}})
        expected_calls = 3 if action == "return-nondict" else 2 if action == "fail-then-retry" else 1
        require_equal(checker, OP, [kind, action, "exact calls and formats"],
                      [["initial", 1]] * expected_calls, calls)
        if outcome == "raised":
            require_equal(checker, OP, [kind, action, "exception identity"],
                          ["Witness", True], reads[0])
        if len(calls) > 1:
            next_read = "invoke:initial"
            if outcome == "invalid_result":
                require_equal(checker, OP, [kind, action, "retries"],
                              [["TypeError", False]] * 3, reads)
            else:
                require_equal(checker, OP, [kind, action, "only one retry"],
                              [["generated", True]] * 2, reads[1:])
        else:
            require_equal(checker, OP, [kind, action, "cache identity"],
                          [reads[1][0], True], reads[1])
            require_equal(checker, OP, [kind, action, "cache reuse"], reads[1], reads[2])
            next_read = "cache:" + reads[1][0]
        expected.append([reads[0][0], next_read, retained])
    row = inputs[0]
    malformed = [
        {}, {**row, "live_cache": ""}, {**row, "live_evaluator": 1},
        {**row, "outcome": {"kind": "dictionary"}},
        {**row, "outcome": {"kind": "bogus"}},
        {**row, "outcome": {"kind": "raised", "identity": None}},
    ]
    with tempfile.TemporaryDirectory(prefix="molt-annotation-cache-") as temp:
        request = Path(temp) / "input.json"

        def run(cases):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}),
                               encoding="utf-8")
            return subprocess.run([checker, request], check=False, capture_output=True,
                                  text=True, timeout=30)

        outputs = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, expected, outputs)
        for row in malformed:
            broken = run([row])
            require_equal(checker, OP, row, 2, broken.returncode, kind="protocol_error")
            require_equal(checker, OP, row, "", broken.stdout, kind="protocol_output")
    record_reference_pass(
        checker, OP, inputs, expected, outputs,
        [script, script.with_name("conformance_evidence.py"), fixture,
         model / "Main.lean", model / "AnnotationCachePublication.lean"],
        executed_fixture=fixture, executed_fixture_sha256=captured.digest,
        fixture_observation_id=OBS, validated_sources=(captured,),
    )
    print(f"{len(inputs)} annotation cache cases matched CPython; {len(malformed)} invalid rows rejected")


if __name__ == "__main__":
    main()
