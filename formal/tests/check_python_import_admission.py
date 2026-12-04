"""CPython reference harness; module-lock lookups are not guest fixtures."""
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import CapturedWitness, compare_rows, read_reply, record_reference_pass

OP = "import.dotted_child_admission"
APIS = ("importlib", "builtin")
SCENARIOS = ("ordinary", "warm_parent", "parent_error", "publish_child")
OBJECTS = {"_molt_spec_parent_order": "parent", "_molt_spec_parent_order.leaf": "child"}


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_import_admission.py /path/to/python_spec")
    executable = Path(sys.argv[1]).resolve(strict=True)
    here = Path(__file__).resolve()
    fixture = here.parent / "fixtures/dotted_import_admission.py"
    captured = CapturedWitness.read(fixture)
    def read_rows(trace_locks):
        docs = []
        captured.namespace({"print": lambda text: docs.append(json.loads(text)),
                            "trace_locks": trace_locks})
        if len(docs) != 1 or docs[0]["version"] != sys.version.split()[0]:
            raise RuntimeError("incomplete or wrong-version import observation")
        rows = docs[0]["rows"]
        if len(rows) != 8 or {(r["admission"], r["mode"]) for r in rows} != {
            (api, scenario) for api in APIS for scenario in SCENARIOS
        }:
            raise RuntimeError("incomplete or duplicate import observation matrix")
        return rows

    rows = read_rows(True)
    without_locks = [{**row, "events": [event for event in row["events"] if event[0] != "lock"]}
                     for row in rows]
    if without_locks != read_rows(False):
        raise RuntimeError("module lock observer changed callbacks or public result")
    minor = sys.version_info.minor
    cases = [{"minor": minor, "scenario": r["mode"]} for r in rows]
    expected = [{"events": [f"{a}:{OBJECTS[b]}" for a, b in r["events"]],
                 "result": r["result"]} for r in rows]
    wrong = [dict(c, minor=14 if minor == 15 else 15) for c in cases]

    with tempfile.TemporaryDirectory(prefix="molt-dotted-admission-") as tmp:
        request = Path(tmp) / "request.json"

        def run(inputs):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": inputs}))
            return subprocess.run([executable, request], capture_output=True, text=True, timeout=30)

        observed = read_reply(executable, OP, run(cases), len(cases))
        compare_rows(executable, OP, cases, expected, observed)
        mismatched = read_reply(executable, OP, run(wrong), len(wrong))
        for case, want, unlike in zip(cases, expected, mismatched, strict=True):
            events = want["events"].copy()
            if case["scenario"] != "warm_parent":
                if "lock:child" in events:
                    events.remove("lock:child")
                if minor == 15:
                    events.insert(0, "lock:child")
                elif case["scenario"] != "parent_error":
                    position = events.index("exec:parent") + 1
                    events.insert(position, "lock:child")
            projected = {"events": events, "result": want["result"]}
            if (projected == want) != (case["scenario"] == "warm_parent"):
                raise RuntimeError(f"child lock ordering failed to distinguish epochs: {case}")
            if unlike != projected:
                raise RuntimeError(f"wrong-epoch model changed more than child lock order: {case}")
        malformed = (dict(cases[0], minor=16), dict(cases[0], scenario="unknown"),
                     {"minor": minor}, dict(cases[0], minor="15"))
        for bad in malformed:
            failed = run([bad])
            if failed.returncode != 2 or failed.stdout:
                raise RuntimeError(f"accepted malformed import request: {bad}")

    spec = here.parents[1] / "lean/MoltPython/Spec"
    # This CPython-internal witness is a bound formal source, not a guest
    # differential fixture eligible for product inventory credit.
    if sha256(fixture.read_bytes()).hexdigest() != captured.digest:
        raise RuntimeError("formal import witness changed after capture")
    record_reference_pass(executable, OP, cases, expected, observed,
                          [here, fixture, here.with_name("conformance_evidence.py"),
                           spec / "ImportAdmission.lean", spec / "Main.lean"])
    digest = sha256(json.dumps(rows, separators=(",", ":")).encode()).hexdigest()
    print(f"8 CPython import admissions matched {sys.version.split()[0]}; "
          f"8 observer controls passed; "
          f"6 wrong-epoch rows differ; 4 malformed requests rejected; raw trace {digest}")


if __name__ == "__main__":
    main()
