"""Cross-check descriptor ownership and exceptional cleanup using disposable files."""

import errno
import io
import itertools
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_fd_custody.py /path/to/python_spec")
    executable = Path(sys.argv[1]).resolve(strict=True)
    operation = "stdlib.fd_custody"
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/file_handle_attrs_basic.py"
    runpy.run_path(str(fixture), init_globals={"print": lambda *_: None})
    inputs, expected = [], []
    with tempfile.TemporaryDirectory(prefix="molt-fd-custody-") as directory:
        root = Path(directory)
        filename = root / "fixture"
        filename.write_bytes(b"sample")
        for constructor, origin, phase, closefd in itertools.product(
            ("open", "FileIO"), ("caller", "opener"),
            ("close", "invalid-mode", "directory", "encoding"), (True, False),
        ):
            if (constructor == "FileIO" and phase == "encoding"
                    or phase == "directory" and os.name != "posix"):
                continue
            fd = os.open(root if phase == "directory" else filename, os.O_RDONLY)
            calls = []

            def opener(path, flags):
                calls.append(1)
                return fd

            constructor_fn = open if constructor == "open" else io.FileIO
            options = {"closefd": closefd}
            if origin == "opener":
                options["opener"] = opener
            if phase == "encoding":
                options["encoding"] = "molt-nonexistent-test-codec"
            mode = {"invalid-mode": "q", "encoding": "r"}.get(phase, "rb")
            try:
                try:
                    with constructor_fn(fd if origin == "caller" else filename, mode, **options) as handle:
                        status = "ok" if handle.fileno() == fd else "different-descriptor"
                except Exception as exc:
                    status = type(exc).__name__
                try:
                    os.fstat(fd)
                except OSError as exc:
                    assert exc.errno == errno.EBADF
                    alive = False
                else:
                    alive = True
            finally:
                try:
                    os.close(fd)
                except OSError as exc:
                    assert exc.errno == errno.EBADF
            inputs.append(dict(minor=sys.version_info.minor, constructor=constructor,
                               origin=origin, phase=phase, closefd=closefd))
            expected.append([len(calls), status, alive])
        request = root / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([executable, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(executable, operation, run(inputs), len(inputs))
        compare_rows(executable, operation, inputs, expected, reply)
        for mutation in ({"minor": 16}, {"origin": "foreign"}, {"closefd": "no"},
                         {"constructor": "FileIO", "phase": "encoding"}):
            row = dict(inputs[0], **mutation)
            require_equal(executable, operation, row, 2, run([row]).returncode, kind="protocol_error")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(executable, operation, inputs, expected, reply, [
        script, fixture, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "PathProtocol.lean",
    ])
    print(f"{len(inputs)} file descriptor custody traces matched CPython {sys.version.split()[0]}; "
          "4 invalid requests rejected")


if __name__ == "__main__":
    main()
