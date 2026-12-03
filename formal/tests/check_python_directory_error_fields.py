"""Check which object survives in the POSIX directory error payload."""

import errno
import io
import itertools
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


class PathOperand:
    def __init__(self, result):
        self.result = result

    def __fspath__(self):
        return self.result


def run_reference(root):
    inputs, expected = [], []
    shapes = [("descriptor", None), ("direct", "str"), ("direct", "bytes"),
              ("pathlike", "str"), ("pathlike", "bytes")]
    for constructor, (kind, flavor) in itertools.product((open, io.FileIO), shapes):
        path = os.fsencode(root) if flavor == "bytes" else root
        if kind == "descriptor":
            operand = os.open(root, os.O_RDONLY)
        elif kind == "pathlike":
            operand = PathOperand(path)
        else:
            operand = path
        try:
            try:
                with constructor(operand, "rb"):
                    raise AssertionError("accepted directory")
            except OSError as exc:
                name = exc.filename
                origin = "supplied" if name is operand else "resolved" if name is path else "other"
                expected.append(dict(
                    error=type(exc).__name__, errno=errno.errorcode.get(exc.errno, "unknown"),
                    filename_origin=origin, filename_type="pathlike" if isinstance(name, PathOperand)
                    else type(name).__name__, filename2=exc.filename2, args_length=len(exc.args),
                ))
                inputs.append(dict(minor=sys.version_info.minor, constructor=constructor.__name__,
                                   input=kind, flavor=flavor))
        finally:
            if kind == "descriptor":
                os.close(operand)
    return inputs, expected


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_directory_error_fields.py /path/to/python_spec")
    if os.name != "posix":
        print("directory error field witness is POSIX-only")
        return
    executable = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    operation = "stdlib.directory_error_fields"
    with tempfile.TemporaryDirectory(prefix="molt-directory-error-fields-") as directory:
        inputs, expected = run_reference(directory)
        request = Path(directory) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([executable, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(executable, operation, run(inputs), len(inputs))
        compare_rows(executable, operation, inputs, expected, reply)
        for mutation in ({"minor": 16}, {"input": "unknown"}, {"constructor": "internal"},
                         {"input": "pathlike", "flavor": "int"}):
            row = dict(inputs[0], **mutation)
            require_equal(executable, operation, row, 2, run([row]).returncode, kind="protocol_error")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(executable, operation, inputs, expected, reply, [
        script, script.with_name("conformance_evidence.py"), spec / "Main.lean", spec / "PathProtocol.lean",
    ])
    print(f"{len(inputs)} POSIX directory error fields rows matched CPython {sys.version.split()[0]}; "
          "4 invalid requests rejected")


if __name__ == "__main__":
    main()
