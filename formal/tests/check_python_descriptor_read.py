"""Compare generic attribute reads and live descriptor type mutations to CPython."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal
from descriptor_reference import cases, class_cases, observe, observe_class
from class_hook_reference import cases as class_hook_cases, observe as observe_class_hooks
from class_bases_reference import cases as class_base_cases, observe as observe_class_bases
from class_cell_reference import cases as class_cell_cases, observe as observe_class_cells
from class_annotation_reference import cases as class_annotation_cases, observe as observe_class_annotations
from descriptor_write_reference import observe_write, write_cases


def check(checker, op, rows, oracle, malformed):
    with tempfile.TemporaryDirectory(prefix="molt-descriptor-read-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, [oracle(row) for row in rows], reply)
        for key, value in malformed:
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    print(f"{len(rows)} {op} traces matched CPython {sys.version.split()[0]}; "
          f"{len(malformed)} invalid requests rejected")


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_descriptor_read.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    check(checker, "object.descriptor_read", list(cases()), observe,
          (("nearest", "invalid"), ("instance", 0),
           ("action", "unknown"), ("mutation", "drop-set")))
    check(checker, "object.class_descriptor_read", list(class_cases()), observe_class,
          (("meta", "invalid"), ("fallback", 1), ("action", "unknown")))
    check(checker, "object.descriptor_write", list(write_cases()), observe_write,
          (("nearest", "invalid"), ("present", 0), ("action", "unknown"), ("operation", "read")))
    check(checker, "object.class_hooks", list(class_hook_cases()), observe_class_hooks,
          (("mutation", "unknown"), ("failure", "late"), ("decorate", 0)))
    check(checker, "object.class_bases", list(class_base_cases()), observe_class_bases,
          (("left", "other"), ("right", False)))
    check(checker, "object.class_cell", list(class_cell_cases()), observe_class_cells,
          (("prepare", "unknown"), ("action", "opaque"), ("cell_needed", "true")))
    check(checker, "object.class_annotations", list(class_annotation_cases(sys.version_info.minor)),
          observe_class_annotations, (("mode", "unknown"), ("minor", 16), ("mutation", 0)))


if __name__ == "__main__":
    main()
