from __future__ import annotations

import json
import subprocess
from pathlib import Path
from typing import Any

import pytest

from tools import representation_report as mod

# Cargo runs in this file are fakes; build capacity is not under test.
pytestmark = pytest.mark.usefixtures("admitted_build_capacity")


SCALAR_REPRS = {"raw_i64_safe", "raw_i64_full_deopt", "bool", "float_unboxed"}
BOXED_REPRS = {"maybe_bigint", "boxed_immortal", "dynbox"}


def _backend_report(
    *,
    values_by_repr: dict[str, int] | None = None,
    opcodes: dict[str, Any] | None = None,
) -> dict[str, Any]:
    values_by_repr = values_by_repr or {"raw_i64_safe": 3, "dynbox": 1}
    scalar_values = sum(
        count for name, count in values_by_repr.items() if name in SCALAR_REPRS
    )
    boxed_values = sum(
        count for name, count in values_by_repr.items() if name in BOXED_REPRS
    )
    opcodes = opcodes or {
        "Add": {
            "total": 1,
            "result_reprs": {"raw_i64_safe": 1},
            "operand_repr_tuples": {"raw_i64_safe,raw_i64_safe": 1},
            "boxed_result_values": 0,
        }
    }
    stats = {
        "values_by_repr": values_by_repr,
        "values_by_type": {"i64": values_by_repr.get("raw_i64_safe", 0)},
        "scalar_values": scalar_values,
        "boxed_values": boxed_values,
        "opcodes": opcodes,
    }
    return {
        "schema": "molt.typed_repr_report.v2",
        "verified": True,
        "functions": [
            {
                "name": "f",
                "blocks": 1,
                "passes": [],
                "stats": stats,
                "verification": {"tir_errors": []},
            }
        ],
        "aggregate": {"functions": 1, **stats, "tir_errors": 0},
    }


def test_one_guarded_batch_preserves_input_order_and_projection(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    paths = [tmp_path / "first.py", tmp_path / "second.py"]
    calls = []
    for path in paths:
        path.write_text(path.stem, encoding="utf-8")

    def compile_ir(source: str, *, type_hint_policy: str) -> dict[str, Any]:
        assert type_hint_policy == "check"
        return {
            "functions": [
                {"name": source, "ops": [{"kind": "add", "type_hint": "int"}]}
            ],
            "function_metadata": {source: {"gpu_body_origin": {"role": "buffer_get"}}},
        }

    def execute(command: list[str], **kw: object) -> subprocess.CompletedProcess[str]:
        calls.append(command)
        assert command[command.index("-p") + 1] == "molt-tir"
        assert "--bin=typed_repr_report" in command
        assert "--locked" in command
        assert kw["cwd"] == mod.REPO_ROOT
        payload = kw["input"]
        assert isinstance(payload, str)
        documents = [json.loads(line) for line in payload.splitlines()]
        assert all("function_metadata" not in doc for doc in documents)
        assert [doc["functions"][0]["name"] for doc in documents] == ["first", "second"]
        assert documents[0]["functions"][0]["ops"][0]["type_hint"] == "int"
        output = "".join(
            json.dumps(dict(_backend_report(), name=p.stem)) + "\n" for p in paths
        )
        return subprocess.CompletedProcess(command, 0, stdout=output, stderr="")

    monkeypatch.setattr(mod, "compile_to_tir", compile_ir)
    monkeypatch.setattr(mod.harness_memory_guard, "guarded_completed_process", execute)
    reports = mod.analyze_files(paths, "check")
    assert [(r.path, r.report["name"]) for r in reports] == [(p, p.stem) for p in paths]
    assert len(calls) == 1


@pytest.mark.parametrize(
    ("status", "last", "error"),
    [
        (2, "", "bad TIR"),
        (0, "", "expected 2 reports"),
        (0, "null", "schema mismatch"),
        (0, "{", "invalid report"),
        (
            0,
            json.dumps({"schema": mod.BACKEND_SCHEMA, "verified": False}),
            "unverified TIR",
        ),
    ],
)
def test_invalid_tail_rejects_the_batch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, status: int, last: str, error: str
) -> None:
    source = tmp_path / "sample.py"
    source.write_text("pass", encoding="utf-8")

    def execute(command: list[str], **kw: object) -> subprocess.CompletedProcess[str]:
        output = json.dumps(_backend_report()) + "\n" + last
        return subprocess.CompletedProcess(
            command, status, stdout=output, stderr="bad TIR"
        )

    monkeypatch.setattr(mod.harness_memory_guard, "guarded_completed_process", execute)
    with pytest.raises(mod.BackendReportError, match=error):
        mod.analyze_files([source, source], "check")


def test_json_output_aggregates_backend_reports(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    first = tmp_path / "first.py"
    second = tmp_path / "second.py"
    first.write_text("def f():\n    return 1\n", encoding="utf-8")
    second.write_text("def g():\n    return 2\n", encoding="utf-8")
    reports = [
        mod.FileReport(first, _backend_report(values_by_repr={"raw_i64_safe": 2})),
        mod.FileReport(
            second,
            _backend_report(values_by_repr={"bool": 1, "maybe_bigint": 2, "dynbox": 1}),
        ),
    ]

    monkeypatch.setattr(mod, "analyze_files", lambda paths, type_hints: reports)

    rc = mod.main([str(first), str(second), "--json"])

    assert rc == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["type_hints"] == "check"
    assert payload["aggregate"]["values_by_repr"] == {
        "bool": 1,
        "dynbox": 1,
        "maybe_bigint": 2,
        "raw_i64_safe": 2,
    }
    assert payload["aggregate"]["scalar_values"] == 3
    assert payload["aggregate"]["boxed_values"] == 3
    assert payload["aggregate"]["tir_errors"] == 0


def test_text_output_reports_boxed_values(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    source = tmp_path / "sample.py"
    source.write_text("def f():\n    return 1\n", encoding="utf-8")
    report = mod.FileReport(
        source,
        _backend_report(
            values_by_repr={"raw_i64_safe": 1, "maybe_bigint": 1, "dynbox": 1}
        ),
    )
    monkeypatch.setattr(mod, "analyze_files", lambda paths, type_hints: [report])

    rc = mod.main([str(source)])

    assert rc == 0
    output = capsys.readouterr().out
    assert "scalar_values=1" in output
    assert "boxed_values=2" in output
    assert "maybe_bigint" in output


def test_markdown_output_documents_maybe_bigint_as_boxed_lane(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    source = tmp_path / "sample.py"
    source.write_text("def f():\n    return 1\n", encoding="utf-8")
    markdown = tmp_path / "report.md"
    report = mod.FileReport(
        source, _backend_report(values_by_repr={"raw_i64_safe": 1, "maybe_bigint": 1})
    )
    monkeypatch.setattr(mod, "analyze_files", lambda paths, type_hints: [report])

    rc = mod.main([str(source), "--markdown-out", str(markdown)])

    assert rc == 0
    text = markdown.read_text(encoding="utf-8")
    assert "<!-- GENERATED by tools/representation_report.py --update-doc." in text
    assert "| `maybe_bigint` | boxed |" in text
    assert "- scalar_values: `1`" in text
    assert "- boxed_values: `1`" in text


def test_update_doc_uses_default_generated_report_path(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    doc_path = tmp_path / "backend_representation.generated.md"
    monkeypatch.setattr(mod, "DEFAULT_MARKDOWN_PATH", doc_path)
    report = mod.FileReport(
        tmp_path / "sample.py",
        _backend_report(values_by_repr={"bool": 1, "maybe_bigint": 1}),
    )
    monkeypatch.setattr(mod, "analyze_files", lambda paths, type_hints: [report])

    rc = mod.main(["--update-doc"])

    assert rc == 0
    text = doc_path.read_text(encoding="utf-8")
    assert "- scalar_values: `1`" in text
    assert "- boxed_values: `1`" in text
