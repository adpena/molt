"""Cross-check the shared lockstep transition against exact CPython zip."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import (
    CapturedWitness,
    compare_rows,
    read_reply,
    record_reference_pass,
    require_equal,
)


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit(
            "usage (CPython): check_python_zip_step.py /path/to/python_spec"
        )
    exe = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    fixture = (
        script.parents[2] / "tests/differential/basic/zip_strict_step_observations.py"
    )
    snapshot = CapturedWitness.read(fixture)
    reference = snapshot.namespace()
    rows = [dict(row, minor=sys.version_info.minor) for row in reference["inputs"]()]
    expected = [reference["observe"](row) for row in rows]
    operation = "builtin.zip_step"
    with tempfile.TemporaryDirectory(prefix="molt-lockstep-zip-") as root:
        request = Path(root) / "request.json"

        def run(inputs):
            request.write_text(
                json.dumps({"version": 1, "operation": operation, "inputs": inputs}),
                encoding="utf-8",
            )
            return subprocess.run(
                [exe, request], capture_output=True, text=True, timeout=20
            )

        actual = read_reply(exe, operation, run(rows), len(rows))
        compare_rows(exe, operation, rows, expected, actual)
        for invalid in (
            {"minor": 16},
            {"routes": [999]},
            {"calls": 0},
            {"calls": 17},
            {"routes": [0], "streams": [["unexpected"]]},
            {"routes": [0] * 9},
            {"streams": [[] for _ in range(9)]},
            {"routes": [0], "streams": [["end"] * 17]},
        ):
            rejected = dict(rows[0], **invalid)
            require_equal(
                exe,
                operation,
                rejected,
                2,
                run([rejected]).returncode,
                kind="protocol_error",
            )
    record_reference_pass(
        exe,
        operation,
        rows,
        expected,
        actual,
        [
            script,
            script.with_name("conformance_evidence.py"),
            fixture,
            spec / "Main.lean",
            spec / "Lockstep.lean",
            spec / "NextProtocol.lean",
            spec / "ZipProtocol.lean",
        ],
        executed_fixture=fixture,
        executed_fixture_sha256=snapshot.digest,
        fixture_observation_id="builtin.zip.step-and-resume",
        validated_sources=(snapshot,),
    )
    print(
        f"{len(rows)} zip schedules matched CPython {sys.version.split()[0]}; 8 invalid requests rejected"
    )


if __name__ == "__main__":
    main()
