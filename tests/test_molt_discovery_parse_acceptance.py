"""CPython parse-acceptance differential for the Rust source admission (HF-938).

``molt-discovery`` admits a module for a target minor exactly when that
minor's own CPython parser accepts it (docs/design/rust_compiler_pipeline.md,
decision 3). Two corpora: each target interpreter's standard library, and the
pinned Ruff parser's own valid/invalid resource corpus, whose refusals cover
the grammar's edges (managed interpreters ship no ``Lib/test``).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

from molt import python_interpreter
from molt.python_environment_identity import PythonIdentityVerifier
from molt.target_python import TargetPythonVersion, _parse_target_python_version
from molt.target_python_policy import REQUIRED_TARGET_PYTHON_SHORT_VERSIONS
from tests.process_guard_common import run_guarded_test_process

ROOT = Path(__file__).resolve().parents[1]

_CPYTHON_VERDICTS = r"""
import ast, sys, sysconfig
from pathlib import Path
root = Path(sysconfig.get_paths()["stdlib"])
paths = [p for p in sorted(root.rglob("*.py")) if "site-packages" not in p.parts]
paths += [Path(line) for line in sys.stdin.read().splitlines() if line]
for path in paths:
    data = path.read_bytes()
    try:
        data.decode("utf-8")
    except UnicodeDecodeError:
        print(f"{path}\tencoding")
        continue
    try:
        ast.parse(data, filename=str(path))
    except (SyntaxError, ValueError):
        print(f"{path}\tsyntax")
    else:
        print(f"{path}\taccept")
"""


def _ruff_parser_corpus() -> list[str]:
    """The pinned Ruff parser's resource corpus, located through Cargo."""
    metadata = run_guarded_test_process(
        ["cargo", "metadata", "--format-version", "1", "--locked"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    package = next(
        item
        for item in json.loads(metadata.stdout)["packages"]
        if item["name"] == "ruff_python_parser"
    )
    resources = Path(package["manifest_path"]).parent / "resources"
    return sorted(str(path) for path in resources.rglob("*.py"))


def _cpython_verdicts(target: TargetPythonVersion, corpus: list[str]) -> dict[str, str]:
    with PythonIdentityVerifier() as verifier:
        command = python_interpreter.resolve_target_python_command(
            target, verifier=verifier, cwd=ROOT
        )
    result = run_guarded_test_process(
        [*command, "-I", "-B", "-W", "ignore", "-c", _CPYTHON_VERDICTS],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
        input="".join(f"{path}\n" for path in corpus),
    )
    return dict(line.split("\t", 1) for line in result.stdout.splitlines())


def _rust_verdicts(minor: int, paths: list[str]) -> dict[str, str]:
    result = run_guarded_test_process(
        [
            "cargo",
            "run",
            "--quiet",
            "--release",
            "-p",
            "molt-discovery",
            "--example",
            "parse_acceptance",
        ],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
        input="".join(f"{minor}\t{path}\n" for path in paths),
    )
    verdicts: dict[str, str] = {}
    for line in result.stdout.splitlines():
        _minor, path, verdict = line.split("\t")
        verdicts[path] = verdict
    return verdicts


@pytest.mark.slow
@pytest.mark.parametrize(
    "target",
    tuple(map(_parse_target_python_version, REQUIRED_TARGET_PYTHON_SHORT_VERSIONS)),
    ids=lambda target: target.short,
)
def test_rust_source_admission_matches_cpython_parser(
    target: TargetPythonVersion,
) -> None:
    corpus = _ruff_parser_corpus()
    cpython = _cpython_verdicts(target, corpus)
    readable = sorted(
        path for path, verdict in cpython.items() if verdict != "encoding"
    )
    rust = _rust_verdicts(target.feature_version[1], readable)
    mismatched = sorted(
        (path, cpython[path], rust[path])
        for path in readable
        if (cpython[path] == "accept") != (rust[path] == "accept")
    )
    accepted = sum(cpython[path] == "accept" for path in readable)
    print(
        f"{target.short}: {len(readable)} sources, {accepted} accepted, "
        f"{len(readable) - accepted} refused, {len(mismatched)} mismatched",
        file=sys.stderr,
    )
    assert mismatched == []
