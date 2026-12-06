from __future__ import annotations

import subprocess

import pytest

from tools import check_codegen_quality


def test_check_output_text_uses_memory_guard(monkeypatch) -> None:
    captured: dict[str, object] = {}

    def fake_guarded_completed_process(cmd, **kwargs):
        captured["cmd"] = cmd
        captured["kwargs"] = kwargs
        return subprocess.CompletedProcess(cmd, 0, stdout="ok\n", stderr="")

    monkeypatch.setattr(
        check_codegen_quality.harness_memory_guard,
        "guarded_completed_process",
        fake_guarded_completed_process,
    )

    assert check_codegen_quality._check_output_text(["tool", "--version"]) == "ok\n"
    assert captured["cmd"] == ["tool", "--version"]
    assert captured["kwargs"]["prefix"] == "MOLT_CODEGEN_QUALITY"
    assert captured["kwargs"]["capture_output"] is True


def test_check_output_text_preserves_check_output_failure(monkeypatch) -> None:
    def fake_guarded_completed_process(cmd, **kwargs):
        return subprocess.CompletedProcess(cmd, 3, stdout="out", stderr="bad")

    monkeypatch.setattr(
        check_codegen_quality.harness_memory_guard,
        "guarded_completed_process",
        fake_guarded_completed_process,
    )

    with pytest.raises(subprocess.CalledProcessError) as exc_info:
        check_codegen_quality._check_output_text(["objdump", "-h", "binary"])

    assert exc_info.value.returncode == 3
    assert exc_info.value.output == "out"
    assert exc_info.value.stderr == "bad"


@pytest.mark.parametrize(
    ("format_name", "section", "assembly", "architecture"),
    [
        ("mach-o arm64", "__TEXT,__text", "bl _target\n4: blr x0\n8: ret", "arm64"),
        (
            "elf64-x86-64",
            ".text",
            "callq target\n4: callq *%rax\n8: retq",
            "x86_64",
        ),
    ],
)
def test_static_metrics_describe_the_artifact_text(
    format_name: str, section: str, assembly: str, architecture: str
) -> None:
    dump = f"""probe:\tfile format {format_name}
Idx Name Size VMA Type
  0 {section.split(",")[-1]} 00000010 00000000 TEXT
Disassembly of section {section}:
0: {assembly}
0000000c <bad>: callq
Disassembly of section .other:
c: callq other
"""
    assert check_codegen_quality.text_metrics(dump) == (architecture, 16, 1, 2)


def test_static_metrics_refuse_an_unidentified_image() -> None:
    with pytest.raises(ValueError, match="one supported"):
        check_codegen_quality.text_metrics("probe: file format wasm\n")
