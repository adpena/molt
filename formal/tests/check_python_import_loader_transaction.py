"""Compare bounded file-free loader transactions to real CPython."""
import ast
from contextlib import redirect_stdout
from io import StringIO
from itertools import product
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import CapturedWitness, compare_rows, read_reply, record_reference_pass, require_equal


OPERATION = "import.loader_transaction"
OBSERVATION = "import.loader-transaction.method-admission"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_import_loader_transaction.py /path/to/python_spec")
    script = Path(__file__).resolve()
    exe = Path(sys.argv[1]).resolve(strict=True)
    spec = script.parents[1] / "lean/MoltPython/Spec"
    fixture = script.parents[2] / "tests/differential/basic/import_loader_transaction.py"
    snapshot = CapturedWitness.read(fixture)
    stdout = StringIO()
    with redirect_stdout(stdout):
        snapshot.namespace()
    rows, expected = [], []
    for case, line in zip(product((False, True), repeat=3), stdout.getvalue().splitlines(), strict=True):
        reload, exec_method, create_method = case
        args = line.split(" ", 3)
        observed = tuple(map(ast.literal_eval, args[:3]))
        if observed != case:
            raise ValueError(f"fixture coordinate differs: expected {case}, got {observed}")
        rows.append(dict(minor=sys.version_info.minor, reload=reload,
                         exec_method=exec_method, create_method=create_method))
        expected.append(list(ast.literal_eval(args[3])))
    with tempfile.TemporaryDirectory(prefix="molt-loader-transaction-") as directory:
        request = Path(directory) / "request.json"

        def run(items):
            request.write_text(json.dumps({"version": 1, "operation": OPERATION, "inputs": items}), encoding="utf-8")
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=25)

        actual = read_reply(exe, OPERATION, run(rows), len(rows))
        compare_rows(exe, OPERATION, rows, expected, actual)
        for invalid in (dict(rows[0], minor=16), dict(rows[0], create_method="false"),
                        {k: v for k, v in rows[0].items() if k != "exec_method"}):
            require_equal(exe, OPERATION, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    record_reference_pass(
        exe, OPERATION, rows, expected, actual,
        [script, script.with_name("conformance_evidence.py"), fixture, spec / "Main.lean",
         spec / "ImportAdmission.lean"],
        executed_fixture=fixture, executed_fixture_sha256=snapshot.digest,
        fixture_observation_id=OBSERVATION, validated_sources=(snapshot,),
    )
    print(f"{len(rows)} loader transactions matched CPython {sys.version.split()[0]}; 3 invalid requests rejected")


if __name__ == "__main__":
    main()
