"""Durable first-divergence receipts for the executable formal checks."""
from functools import cache
from hashlib import file_digest, sha256
import json
import os
from pathlib import Path
import sys
import tempfile


@cache
def binary_digest(executable):
    with Path(executable).open("rb") as handle:
        return file_digest(handle, "sha256").hexdigest()


def require_equal(
    executable, operation, case, expected, observed, *,
    boundary="lean_spec", kind="behavior_mismatch", index=None,
):
    if observed == expected:
        return
    case_hash = sha256(json.dumps(case, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
    record = {
        "schema": "molt.conformance.divergence.v1",
        "boundary": boundary,
        "kind": kind,
        "operation": operation,
        "cpython": sys.version.split()[0],
        "candidate_revision": os.environ.get("MOLT_CONFORMANCE_REVISION"),
        "candidate_sha256": binary_digest(executable),
        "case_index": index,
        "case_sha256": case_hash,
        "case": case,
        "expected": expected,
        "observed": observed,
    }
    encoded = json.dumps(record, ensure_ascii=True, sort_keys=True)
    print("MOLT_CONFORMANCE_DIVERGENCE " + encoded, file=sys.stderr)
    output = os.environ.get("MOLT_CONFORMANCE_EVIDENCE_DIR")
    if output:
        directory = Path(output)
        directory.mkdir(parents=True, exist_ok=True)
        record_hash = sha256(encoded.encode()).hexdigest()
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=directory, delete=False) as handle:
            temporary = Path(handle.name)
            handle.write(encoded + "\n")
        temporary.replace(directory / f"{boundary}-{record_hash}.json")
    raise AssertionError(f"{boundary} {operation}: {kind} at case {index} ({case_hash[:12]})")


def read_reply(executable, operation, result, count):
    require_equal(
        executable, operation, {"batch_size": count}, 0,
        result.returncode, kind="execution_error",
    )
    try:
        reply = json.loads(result.stdout)
    except (ValueError, TypeError):
        reply = None
    version = reply.get("version") if isinstance(reply, dict) else None
    require_equal(
        executable, operation, {"batch_size": count}, 1, version, kind="protocol_error",
    )
    outputs = reply.get("outputs")
    require_equal(
        executable, operation, {"batch_size": count}, count,
        len(outputs) if isinstance(outputs, list) else None, kind="protocol_error",
    )
    return outputs


def compare_rows(executable, operation, cases, expected, observed):
    for index, (case, wanted, actual) in enumerate(zip(cases, expected, observed, strict=True)):
        require_equal(executable, operation, case, wanted, actual, index=index)
