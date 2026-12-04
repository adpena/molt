"""CPython-only holder/waiter witness for an already initializing child."""
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import CapturedWitness, compare_rows, read_reply, record_reference_pass

OP = "import.busy_child"
KEYS = [(api, fail) for api in ("importlib", "builtin") for fail in (False, True)]


def project(row):
    api, fails = row["api"], row["holder_fails"]
    if type(fails) is not bool:
        raise RuntimeError("unexpected holder switch")
    kind, original_error, original_object = row["holder"]
    want = ("raise", True, False) if fails else ("return", False, True)
    if (kind, original_error, original_object) != want:
        raise RuntimeError("unexpected holder identity or result")
    waiter, old, registered, attached, error = row["waiter"]
    if (waiter != "return" or error is not None
            or not (registered is attached and attached is row["child_attached"]
                    and registered is row["child_registered"])
            or not (old or registered)):
        raise RuntimeError("unexpected waiter publication or result identity")
    outcome = "original" if old and registered else "orphan" if old else "reloaded"
    expected_callbacks = [["find", False, "holder"], ["exec", False, "holder"],
                          ["find", True, "holder"], ["exec", True, "holder"]]
    if outcome == "reloaded":
        expected_callbacks += [["find", True, "waiter"], ["exec", True, "waiter"]]
    if row["callbacks"] != expected_callbacks:
        raise RuntimeError("unexpected finder or loader callback order")
    return ({"minor": sys.version_info.minor, "api": api, "holder_fails": fails},
            {"outcome": outcome, "registered": registered, "acquires": row["waiter_acquires"]})


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_busy_child.py /path/to/python_spec")
    exe = Path(sys.argv[1]).resolve(strict=True)
    here = Path(__file__).resolve()
    fixture = here.parent / "fixtures/busy_child.py"
    captured = CapturedWitness.read(fixture)
    with tempfile.TemporaryDirectory(prefix="molt-busy-child-") as tmp:
        # If a timeout occurs, stop the isolated witness process rather than
        # trying to reset import registry state on still-running worker threads.
        source = Path(tmp) / "busy_child.py"
        source.write_bytes(captured.source)

        def replay(observer):
            result = subprocess.run([sys.executable, "-I", "-O", source, observer],
                                    capture_output=True, text=True, timeout=35, check=True)
            return json.loads(result.stdout)

        primary, control = replay("profile"), replay("trace")
        if primary != control or [(r["api"], r["holder_fails"]) for r in primary] != KEYS:
            raise RuntimeError("incomplete, duplicated or observer-dependent CPython case")
        inputs, expected = map(list, zip(*map(project, primary), strict=True))
        request = Path(tmp) / "request.json"

        def invoke(cases):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}))
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=30)

        observed = read_reply(exe, OP, invoke(inputs), len(inputs))
        compare_rows(exe, OP, inputs, expected, observed)
        # Check the exact exception to a tempting “every target retries” rule.
        c = inputs[-1]
        other = dict(c, minor=13 if c["minor"] == 12 else 12)
        contrary, = read_reply(exe, OP, invoke([other]), 1)
        want = {"outcome": "reloaded", "registered": True, "acquires": ["initializing", "absent"]}
        if other["minor"] == 12:
            want = {"outcome": "orphan", "registered": False, "acquires": ["initializing"]}
        if contrary != want or contrary == observed[-1]:
            raise RuntimeError("model erased the builtin retry version boundary")
        malformed = (dict(c, minor=16), dict(c, api="unknown"),
                     dict(c, holder_fails=1), {"minor": 15, "api": "builtin"})
        for bad in malformed:
            rejected = invoke([bad])
            if rejected.returncode != 2 or rejected.stdout:
                raise RuntimeError(f"accepted malformed busy-child input: {bad}")

    spec = here.parents[1] / "lean/MoltPython/Spec"
    if sha256(fixture.read_bytes()).hexdigest() != captured.digest:
        raise RuntimeError("formal busy-child witness changed after capture")
    record_reference_pass(exe, OP, inputs, expected, observed,
                          [here, fixture, here.with_name("conformance_evidence.py"),
                           spec / "ImportAdmission.lean", spec / "Main.lean"])
    print(f"4 busy-child cases matched CPython {sys.version.split()[0]}; "
          "4 alternate observer controls, one version-erasure and 4 malformed controls passed")


if __name__ == "__main__":
    main()
