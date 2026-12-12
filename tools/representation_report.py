#!/usr/bin/env python3
"""Report backend representation coverage.

The report compiles source to SimpleIR, delegates representation accounting to
the native TIR diagnostic, and fails if backend lowering or
TIR verification fails. It does not count legacy frontend
transport hints such as `raw_int` or `type_hint` as optimization
evidence.

Example:
  python3 tools/representation_report.py examples/hello.py
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from typing import Any, TYPE_CHECKING

if TYPE_CHECKING:
    from molt.type_facts import TypeHintPolicy

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from molt.process_environment import ProcessEnvironment  # noqa: E402
from molt.frontend import compile_to_tir  # noqa: E402
from molt.frontend.module_publication import project_frontend_tir_to_executable  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[1]


from tools import harness_memory_guard  # noqa: E402
from molt.cargo_execution_policy import admit_cargo_build  # noqa: E402
from molt.dx import development_artifact_env  # noqa: E402

BACKEND_SCHEMA = "molt.typed_repr_report.v2"
DEFAULT_MARKDOWN_PATH = (
    REPO_ROOT
    / "docs"
    / "spec"
    / "areas"
    / "compiler"
    / "backend_representation.generated.md"
)
DEFAULT_REPORT_PATHS = (REPO_ROOT / "examples" / "hello.py",)


class BackendReportError(RuntimeError):
    """Raised when backend representation evidence cannot be produced."""


@dataclass(frozen=True)
class FileReport:
    path: Path
    report: dict[str, Any]


def _canonical_env() -> ProcessEnvironment:
    return development_artifact_env(
        REPO_ROOT,
        os.environ,
        session_prefix="representation-report",
        session_id=os.environ.get("MOLT_SESSION_ID") or "representation-report",
        create_dirs=True,
    )


def _display_path(path: Path) -> str:
    try:
        return str(path.relative_to(REPO_ROOT))
    except ValueError:
        return str(path)


def analyze_files(paths: list[Path], type_hints: TypeHintPolicy) -> list[FileReport]:
    """One guarded Cargo invocation, one ordered response per input."""

    def document(path: Path) -> str:
        ir = compile_to_tir(
            path.read_text(encoding="utf-8"), type_hint_policy=type_hints
        )
        return json.dumps(project_frontend_tir_to_executable(ir), separators=(",", ":"))

    payload = "\n".join(map(document, paths))
    env = _canonical_env()
    command = [
        "cargo",
        "run",
        "--locked",
        "--quiet",
        "--profile",
        "release-fast",
        "-p",
        "molt-tir",
        "--features=native-backend",
        "--bin=typed_repr_report",
    ]
    admit_cargo_build(command, cwd=REPO_ROOT, env=env)
    completed = harness_memory_guard.guarded_completed_process(
        command,
        prefix="MOLT_TEST_SUITE",
        input=payload,
        cwd=REPO_ROOT,
        env=env,
        limits=harness_memory_guard.limits_from_env("MOLT_TEST_SUITE", env),
    )
    if completed.returncode != 0:
        detail = completed.stderr.strip() or completed.stdout.strip()
        raise BackendReportError(
            f"typed_repr_report failed with exit code {completed.returncode}: {detail}"
        )
    lines = completed.stdout.removesuffix("\n").split("\n") if completed.stdout else []
    if len(lines) != len(paths):
        raise BackendReportError(
            f"expected {len(paths)} reports, received {len(lines)}"
        )
    results = []
    for path, line in zip(paths, lines, strict=True):
        try:
            report = json.loads(line)
        except json.JSONDecodeError as exc:
            raise BackendReportError(f"{path}: invalid report JSON: {exc}") from exc
        if not isinstance(report, dict) or report.get("schema") != BACKEND_SCHEMA:
            raise BackendReportError(f"{path}: typed_repr_report schema mismatch")
        if report.get("verified") is not True:
            raise BackendReportError(
                f"{path}: typed_repr_report returned unverified TIR"
            )
        results.append(FileReport(path, report))
    return results


def _counter_from_json(value: object) -> Counter[str]:
    counter: Counter[str] = Counter()
    if isinstance(value, dict):
        for key, raw_count in value.items():
            if isinstance(raw_count, int):
                counter[str(key)] += raw_count
    return counter


def aggregate_reports(file_reports: list[FileReport]) -> dict[str, Any]:
    values_by_repr: Counter[str] = Counter()
    values_by_type: Counter[str] = Counter()
    opcodes: dict[str, dict[str, Any]] = {}
    scalar_values = 0
    boxed_values = 0
    tir_errors = 0
    functions = 0

    for file_report in file_reports:
        aggregate = file_report.report["aggregate"]
        functions += int(aggregate.get("functions", 0))
        scalar_values += int(aggregate.get("scalar_values", 0))
        boxed_values += int(aggregate.get("boxed_values", 0))
        tir_errors += int(aggregate.get("tir_errors", 0))
        values_by_repr.update(_counter_from_json(aggregate.get("values_by_repr")))
        values_by_type.update(_counter_from_json(aggregate.get("values_by_type")))

        for opcode, raw_stats in aggregate.get("opcodes", {}).items():
            if not isinstance(raw_stats, dict):
                continue
            stats = opcodes.setdefault(
                str(opcode),
                {
                    "total": 0,
                    "result_reprs": Counter(),
                    "operand_repr_tuples": Counter(),
                    "boxed_result_values": 0,
                },
            )
            stats["total"] += int(raw_stats.get("total", 0))
            stats["boxed_result_values"] += int(raw_stats.get("boxed_result_values", 0))
            stats["result_reprs"].update(
                _counter_from_json(raw_stats.get("result_reprs"))
            )
            stats["operand_repr_tuples"].update(
                _counter_from_json(raw_stats.get("operand_repr_tuples"))
            )

    return {
        "functions": functions,
        "values_by_repr": dict(sorted(values_by_repr.items())),
        "values_by_type": dict(sorted(values_by_type.items())),
        "scalar_values": scalar_values,
        "boxed_values": boxed_values,
        "tir_errors": tir_errors,
        "opcodes": {
            opcode: {
                "total": stats["total"],
                "result_reprs": dict(sorted(stats["result_reprs"].items())),
                "operand_repr_tuples": dict(
                    sorted(stats["operand_repr_tuples"].items())
                ),
                "boxed_result_values": stats["boxed_result_values"],
            }
            for opcode, stats in sorted(opcodes.items())
        },
    }


def report_payload(
    file_reports: list[FileReport], type_hints: TypeHintPolicy
) -> dict[str, Any]:
    return {
        "schema": BACKEND_SCHEMA,
        "type_hints": type_hints,
        "files": {
            str(file_report.path): file_report.report for file_report in file_reports
        },
        "aggregate": aggregate_reports(file_reports),
    }


def _format_count_map(title: str, counts: dict[str, int]) -> list[str]:
    lines = [title]
    if not counts:
        return lines + ["  none"]
    width = max(len(key) for key in counts)
    return lines + [f"  {key:<{width}} {count:6d}" for key, count in counts.items()]


def format_report(payload: dict[str, Any]) -> str:
    aggregate = payload["aggregate"]
    lines = [
        f"type_hints={payload['type_hints']}",
        "== Backend Representation Coverage ==",
        f"functions={aggregate['functions']}",
        f"scalar_values={aggregate['scalar_values']}",
        f"boxed_values={aggregate['boxed_values']}",
        f"tir_errors={aggregate['tir_errors']}",
        "",
    ]
    lines.extend(_format_count_map("== Values By Repr ==", aggregate["values_by_repr"]))
    lines.append("")
    lines.extend(_format_count_map("== Values By Type ==", aggregate["values_by_type"]))
    lines.append("")
    lines.append("== Opcode Result Reprs ==")
    if not aggregate["opcodes"]:
        lines.append("  none")
    for opcode, stats in aggregate["opcodes"].items():
        result_reprs = ", ".join(
            f"{repr_name}:{count}" for repr_name, count in stats["result_reprs"].items()
        )
        lines.append(
            f"  {opcode:<22} total={stats['total']:5d} "
            f"boxed_results={stats['boxed_result_values']:5d} "
            f"results=[{result_reprs}]"
        )
    return "\n".join(lines)


def format_markdown_report(payload: dict[str, Any]) -> str:
    aggregate = payload["aggregate"]
    lines = [
        "# Backend Representation Report",
        "",
        "<!-- GENERATED by tools/representation_report.py --update-doc. Do not hand-edit. -->",
        "",
        "This generated report records the carrier every backend receives for each",
        "TIR value: the representation plan (`repr_by_value_for`) over verified final",
        "TIR. Boxed carriers pay NaN-box tag checks; scalar carriers do not.",
        "",
        "## Representation Contract",
        "",
        "| Repr | Accounting lane | Contract |",
        "| --- | --- | --- |",
        "| `raw_i64_safe` | scalar | Bare `i64` proven inside the inline-int window. |",
        "| `raw_i64_full_deopt` | scalar | Bare `i64` whose checked overflow promotes to BigInt. |",
        "| `bool` | scalar | Exactly 0 or 1. |",
        "| `float_unboxed` | scalar | Bare `f64` register. |",
        "| `maybe_bigint` | boxed | NaN-boxed int of unknown magnitude. |",
        "| `boxed_immortal` | boxed | Boxed word with no heap credit (immortal singleton). |",
        "| `dynbox` | boxed | Any NaN-boxed Python object. |",
        "| `never` | none | Unreachable value. |",
        "",
        "## Aggregate",
        "",
        f"- type_hints: `{payload['type_hints']}`",
        f"- functions: `{aggregate['functions']}`",
        f"- scalar_values: `{aggregate['scalar_values']}`",
        f"- boxed_values: `{aggregate['boxed_values']}`",
        f"- tir_errors: `{aggregate['tir_errors']}`",
        "",
    ]
    lines.extend(_markdown_count_table("Values By Repr", aggregate["values_by_repr"]))
    lines.append("")
    lines.extend(_markdown_count_table("Values By Type", aggregate["values_by_type"]))
    lines.append("")
    lines.extend(_markdown_opcode_table(aggregate["opcodes"]))
    lines.append("")
    return "\n".join(lines)


def _markdown_count_table(title: str, counts: dict[str, int]) -> list[str]:
    lines = [f"## {title}", "", "| Name | Count |", "| --- | ---: |"]
    if not counts:
        return lines + ["| none | 0 |"]
    return lines + [f"| `{name}` | {count} |" for name, count in counts.items()]


def _markdown_opcode_table(opcodes: dict[str, Any]) -> list[str]:
    lines = [
        "## Opcode Result Representations",
        "",
        "| Opcode | Total | Boxed results | Result reprs |",
        "| --- | ---: | ---: | --- |",
    ]
    if not opcodes:
        return lines + ["| none | 0 | 0 |  |"]
    for opcode, stats in opcodes.items():
        result_reprs = ", ".join(
            f"`{repr_name}`:{count}"
            for repr_name, count in stats["result_reprs"].items()
        )
        lines.append(
            f"| `{opcode}` | {stats['total']} | {stats['boxed_result_values']} | {result_reprs} |"
        )
    return lines


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("paths", nargs="*", type=Path, help="Python source files")
    parser.add_argument(
        "--type-hints",
        choices=("ignore", "trust", "check"),
        default="check",
        help="Frontend type hint policy (default: check)",
    )
    parser.add_argument("--json", action="store_true", help="Emit JSON report")
    parser.add_argument(
        "--markdown-out",
        type=Path,
        help="Write generated Markdown report to the given path",
    )
    parser.add_argument(
        "--update-doc",
        action="store_true",
        help=f"Refresh {_display_path(DEFAULT_MARKDOWN_PATH)}",
    )
    args = parser.parse_args(argv)

    paths = args.paths or list(DEFAULT_REPORT_PATHS)
    file_reports = analyze_files(paths, args.type_hints)
    payload = report_payload(file_reports, args.type_hints)
    markdown_path = DEFAULT_MARKDOWN_PATH if args.update_doc else args.markdown_out
    if markdown_path is not None:
        markdown_path.parent.mkdir(parents=True, exist_ok=True)
        markdown_path.write_text(format_markdown_report(payload), encoding="utf-8")
    if args.json:
        json.dump(payload, sys.stdout, indent=2, sort_keys=True)
        print()
    else:
        print(format_report(payload))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
