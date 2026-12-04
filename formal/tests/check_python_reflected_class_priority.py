"""Compare typed priority decisions with class lookup and cleanup in CPython."""
import json
from hashlib import sha256
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import CapturedWitness, compare_rows, read_reply, record_reference_pass, require_equal


OP = "object.reflected_class_priority"


PHASES = {
    "class:Child":"lookupRight", "class:Parent":"lookupLeft",
    "ne:Parent:Child":"compare", "drop:Parent":"releaseLeft",
    "drop:Child":"releaseRight", "truth":"truth", "drop:comparison":"releaseComparison",
}
INVOCATIONS = {
    "same_raw": ["instance:Child", "right:old"],
    "replace_right": ["right:new"],
    "missing_right": ["left", "instance:Child", "right:old"],
    "equal_distinct": ["left", "instance:Child", "right:old"],
    "truth_true": ["instance:Child", "right:old"],
    "truth_false": ["left", "instance:Child", "right:old"],
}
COMPARISONS = {"equal_distinct":"equal", "truth_true":"truth-true", "truth_false":"truth-false"}

def project(minor, form, scenario, result, trace):
    active = form != "pow3" or minor >= 14
    invocation = INVOCATIONS[scenario] if active else ["left"]
    expected_result = "TypeError" if not active else ("new" if scenario=="replace_right" else "old")
    if result != expected_result or trace[-len(invocation):] != invocation:
        raise ValueError("wrong callback result or suffix")
    prefix = trace[:-len(invocation)]
    if not active and prefix:
        raise ValueError("class effects in an ineligible case")
    if any(step not in PHASES for step in prefix):
        raise ValueError("unknown or misplaced class effect")
    return [[PHASES[step] for step in prefix], active and invocation[0]!="left"]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_reflected_class_priority.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/reflected_class_priority_custody.py"
    snapshot = CapturedWitness.read(fixture)
    observed = []
    snapshot.namespace({"print": lambda text: observed.append(json.loads(text))})
    assert len(observed) == 24
    raw_digest = sha256(json.dumps(observed, separators=(",", ":")).encode()).hexdigest()
    minor = sys.version_info.minor
    inputs = [
        dict(minor=minor, form=form, strict_subtype=True, both_python_wrappers=True,
             right="missing" if scenario=="missing_right" else "owned", left="owned",
             comparison=COMPARISONS.get(scenario, "unequal"))
        for form, scenario, _, _ in observed
    ]
    expected = [project(minor, *row) for row in observed]

    form, scenario, result, trace = observed[0]
    assert trace == ["class:Child","class:Parent","ne:Parent:Child","drop:Parent","drop:Child",
                     "instance:Child","right:old"]
    swapped = trace[:3] + [trace[4],trace[3]] + trace[5:]
    assert project(minor,form,scenario,result,swapped) != expected[0]
    for broken in (trace[:2]+["ne:Child:Parent"]+trace[3:], trace[:3]+trace[5:]+trace[3:5],
                   trace[:-2], trace[:3]+["unexpected"]+trace[3:]):
        try:
            project(minor,form,scenario,result,broken)
        except ValueError:
            pass
        else:
            raise AssertionError("invalid trace mutation was accepted")

    base = inputs[0]
    controls = (
        (dict(base, strict_subtype=False), [[], False]),
        (dict(base, both_python_wrappers=False), [[], False]),
        (dict(base, right="raises"), [["lookupRight"], None]),
        (dict(base, left="raises"), [["lookupRight","lookupLeft","releaseRight"], None]),
        (dict(base, comparison="identical"), [["lookupRight","lookupLeft","releaseLeft","releaseRight"], False]),
        (dict(base, comparison="truth-raises"), [["lookupRight","lookupLeft","compare","truth","releaseComparison","releaseLeft","releaseRight"], None]),
    )
    invalid = (dict(base, minor=16), dict(base, form="unsupported"),
               dict(base, right="ignored"), dict(base, comparison="unknown"))
    with tempfile.TemporaryDirectory(prefix="molt-class-priority-") as d:
        p = Path(d) / "request.json"
        def run(batch):
            p.write_text(json.dumps({"version":1, "operation":OP, "inputs":batch}))
            return subprocess.run([checker,p], capture_output=True, text=True, timeout=20)
        reply = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, expected, reply)
        model_rows = [row for row,_ in controls]
        model_reply = read_reply(checker, OP, run(model_rows), len(model_rows))
        compare_rows(checker, OP, model_rows, [e for _,e in controls], model_reply)
        for row in invalid:
            require_equal(checker, OP, row, 2, run([row]).returncode, kind="protocol_error")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, inputs, expected, reply,
        [script, fixture, script.with_name("conformance_evidence.py"), spec/"Main.lean", spec/"NumericDispatch.lean"],
        executed_fixture=fixture, executed_fixture_sha256=snapshot.digest)
    print(f"24 CPython class priority observations; 5 trace mutations rejected; 6 model controls; 4 invalid requests on {sys.version.split()[0]}; raw trace digest {raw_digest}")


if __name__ == "__main__":
    main()
