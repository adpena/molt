#!/usr/bin/env python3
"""Transport and presentation for the canonical Rust SimpleIR verifier.

Control-flow reconstruction, dominance, PHI ordering, generated field roles,
and structural validation live in ``runtime/molt-ir``. This module owns only
typed transport and CLI presentation; it contains no second verifier API.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

ROOT = Path(__file__).resolve().parents[1]


from molt.cli.backend_ir import lower_import_names  # noqa: E402
from molt.compiler_analysis.python_import_redirects import (  # noqa: E402
    NO_IMPORT_REDIRECTS,
)
from molt.disk_capacity import DiskCapacityError  # noqa: E402
from molt.frontend.module_publication import (  # noqa: E402
    project_frontend_tir_to_executable,
)
from molt.ir_verification import Diagnostic, VerificationResult  # noqa: E402
from tools.rust_ir_verifier import (  # noqa: E402
    close_process_local_verifier,
    verify_ir,
)


def _invalid_format_result(message: str) -> VerificationResult:
    return VerificationResult(
        errors=[
            Diagnostic(
                function="<top-level>",
                op_index=-1,
                kind="invalid-format",
                message=message,
            )
        ],
        warnings=[],
        functions_checked=0,
        ops_checked=0,
        verifier_pid=None,
        verifier_cpu_seconds=0.0,
        verifier_lifetime_peak_rss_bytes=0,
    )


def verify_tir(
    tir: dict[str, Any],
    *,
    request_id: int | None = None,
    timeout_seconds: float | None = None,
) -> VerificationResult:
    """Verify a complete SimpleIR document with the canonical Rust oracle."""
    if not isinstance(tir, dict):
        return _invalid_format_result("TIR JSON root must be an object")
    if "function_metadata" in tir:
        return _invalid_format_result(
            "executable SimpleIR cannot contain function_metadata"
        )
    try:
        return verify_ir(
            tir,
            request_id=request_id,
            timeout_seconds=timeout_seconds,
        )
    except DiskCapacityError:
        raise  # the verifier could not be built; the IR was never checked
    except (TypeError, ValueError) as exc:
        return _invalid_format_result(str(exc))


def verify_frontend_tir(
    tir: dict[str, Any],
    *,
    request_id: int | None = None,
    timeout_seconds: float | None = None,
) -> VerificationResult:
    """Project frontend assembly IR, then invoke the strict SimpleIR oracle."""
    if not isinstance(tir, dict):
        return _invalid_format_result("TIR JSON root must be an object")
    try:
        executable_tir = project_frontend_tir_to_executable(tir)
    except (TypeError, ValueError) as exc:
        return _invalid_format_result(str(exc))
    # The frontend's typed imports (``import_name``) never cross the Rust
    # boundary; without a registry backend_ir lowers each to its protocol
    # call, the executable form this oracle checks (bedrock §13 D3).
    functions = list(executable_tir["functions"])
    lower_import_names(functions, None, NO_IMPORT_REDIRECTS)
    executable_tir = {**executable_tir, "functions": functions}
    return verify_tir(
        executable_tir,
        request_id=request_id,
        timeout_seconds=timeout_seconds,
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify structural well-formedness of SimpleIR JSON.",
    )
    parser.add_argument("file", nargs="?", help="SimpleIR JSON file")
    parser.add_argument("--stdin", action="store_true", help="Read JSON from stdin")
    parser.add_argument("--quiet", "-q", action="store_true")
    parser.add_argument("--warn-as-error", action="store_true")
    args = parser.parse_args(argv)

    if args.stdin:
        raw = sys.stdin.read()
        source_label = "<stdin>"
    elif args.file:
        path = Path(args.file)
        if not path.exists():
            print(f"error: file not found: {path}", file=sys.stderr)
            return 2
        raw = path.read_text(encoding="utf-8")
        source_label = str(path)
    else:
        parser.print_help(sys.stderr)
        return 2

    try:
        tir = json.loads(raw)
    except json.JSONDecodeError as exc:
        print(f"error: invalid JSON from {source_label}: {exc}", file=sys.stderr)
        return 2
    if not isinstance(tir, dict):
        print(
            f"error: TIR JSON root must be an object, got {type(tir).__name__}",
            file=sys.stderr,
        )
        return 2

    try:
        try:
            result = verify_tir(tir)
        except (RuntimeError, TimeoutError) as exc:
            print(f"error: Rust IR verifier transport failed: {exc}", file=sys.stderr)
            return 2
        except DiskCapacityError as exc:
            print(f"error: Rust IR verifier was not built: {exc}", file=sys.stderr)
            return 2
    finally:
        close_process_local_verifier()

    has_issues = bool(result.errors or (args.warn_as_error and result.warnings))
    if result.errors:
        print(f"ERRORS ({len(result.errors)}):")
        for diagnostic in result.errors:
            print(diagnostic)
    if result.warnings:
        print(f"WARNINGS ({len(result.warnings)}):")
        for diagnostic in result.warnings:
            print(diagnostic)
    if not args.quiet:
        status = "PASS" if result.ok else "FAIL"
        print(
            f"\nIR structure check: {status}"
            f" | {result.functions_checked} functions"
            f" | {result.ops_checked} ops"
            f" | {len(result.errors)} errors"
            f" | {len(result.warnings)} warnings"
        )
    return 1 if has_issues else 0


if __name__ == "__main__":
    raise SystemExit(main())
