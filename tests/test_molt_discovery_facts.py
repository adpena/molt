"""Differentials for the Rust binding-analysis layers (HF-938 R3).

``molt-discovery`` ports the binding analysis layer by layer; while the
Python analysis exists it is each layer's oracle. Each test runs one layer
in both implementations over the development interpreter's standard
library and the pinned Ruff parser corpus and requires identical output.

- Static truth: ``static_expression_result`` without binding facts, for
  every expression, encoded field by field (``examples/truth_dump.rs``).
"""

from __future__ import annotations

import json
import sys
import sysconfig
from pathlib import Path

import pytest

from tests.process_guard_common import run_guarded_test_process

ROOT = Path(__file__).resolve().parents[1]

_TRUTH = r"""
import ast, struct, sys
from molt.compiler_analysis.static_truth import static_expression_result
from molt.compiler_analysis.python_source_keys import python_node_source_key
sys.setrecursionlimit(100000)
sys.set_int_max_str_digits(0)
def key(k): return f"{k[0]},{k[1]},{k[2]},{k[3]},{k[4]}"
def scalar(v):
    if v is None: return "None"
    if isinstance(v, bool): return f"bool:{v}"
    if isinstance(v, int): return f"int:{v}"
    if isinstance(v, float): return "float:" + struct.pack(">d", v).hex()
    if isinstance(v, complex):
        return f"complex:{struct.pack('>d', v.real).hex()}:{struct.pack('>d', v.imag).hex()}"
    if isinstance(v, str): return "str:" + v.encode("utf-8", "surrogatepass").hex()
    if isinstance(v, bytes): return "bytes:" + v.hex()
    return "?" + type(v).__name__
def keys(s): return "[" + ";".join(sorted(key(k) for k in s)) + "]"
def deferred(s):
    return "[" + ";".join(sorted(
        f"{key(d.source)}@{d.phase}@{'-' if d.argument_call is None else key(d.argument_call)}"
        for d in s)) + "]"
def enc(r):
    truth = "?" if r.truth is None else ("T" if r.truth else "F")
    value = scalar(r.value) if r.value_known else "-"
    items = "-" if r.items is None else "[" + ",".join(
        ("*" if i.expanded else "") + enc(i.result) for i in r.items) + "]"
    element = "-" if r.element_result is None else enc(r.element_result)
    hooks = lambda s: "-" if s is None else deferred(s)
    length = "-" if r.length is None else str(r.length)
    return (f"R({truth}|{value}|{r.kind}|{'+'.join(sorted(r.scalar_kinds))}|"
            f"{int(r.evaluation_required)}|{items}|{int(r.release_may_call)}|"
            f"{int(r.fresh_container)}|{length}|{element}|{hex(r.identities)}|"
            f"{int(r.exposes_module_globals)}|{keys(r.source_origins)}|"
            f"{keys(r.exposed_source_origins)}|{deferred(r.deferred)}|"
            f"{deferred(r.exposed_deferred)}|{int(r.deferred_complete)}|"
            f"{hooks(r.attribute_hooks)}|{hooks(r.instance_attribute_hooks)}|"
            f"{int(r.class_call_proofs)}|{int(bool(r._publication_release_stable))}|"
            f"{int(r._recursively_stable)})")
for line in sys.stdin:
    path = line.rstrip("\n").split("\t", 1)[1]
    print(f"#\t{path}")
    try:
        tree = ast.parse(open(path, "rb").read().decode("utf-8"))
    except (SyntaxError, ValueError, UnicodeDecodeError, RecursionError, MemoryError):
        print("REFUSED")
        continue
    for node in ast.walk(tree):
        if isinstance(node, ast.expr):
            print(key(python_node_source_key(node)), enc(static_expression_result(node)))
"""


def _corpus() -> list[str]:
    stdlib = Path(sysconfig.get_paths()["stdlib"])
    sources = [
        str(path) for path in stdlib.rglob("*.py") if "site-packages" not in path.parts
    ]
    metadata = run_guarded_test_process(
        ["cargo", "metadata", "--format-version", "1", "--locked"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    parser = next(
        item
        for item in json.loads(metadata.stdout)["packages"]
        if item["name"] == "ruff_python_parser"
    )
    resources = Path(parser["manifest_path"]).parent / "resources"
    sources.extend(str(path) for path in resources.rglob("*.py"))
    return sorted(set(sources))


def _run(command: list[str], stdin: str) -> str:
    return run_guarded_test_process(
        command, cwd=ROOT, check=True, capture_output=True, text=True, input=stdin
    ).stdout


def _differential(script: str, example: str) -> list[str]:
    minor = sys.version_info[1]
    stdin = "".join(f"{minor}\t{path}\n" for path in _corpus())
    prelude = f"import sys; sys.path.insert(0, {str(ROOT / 'src')!r})\n"
    expected = _run(
        [sys.executable, "-I", "-B", "-W", "ignore", "-c", prelude + script], stdin
    )
    actual = _run(
        [
            "cargo",
            "run",
            "--quiet",
            "--release",
            "-p",
            "molt-discovery",
            "--example",
            example,
        ],
        stdin,
    )
    expected_lines, actual_lines = expected.splitlines(), actual.splitlines()
    mismatched = [
        f"{left}\n  rust: {right}"
        for left, right in zip(expected_lines, actual_lines, strict=False)
        if left != right
    ]
    if len(expected_lines) != len(actual_lines):
        mismatched.append(f"line counts {len(expected_lines)} != {len(actual_lines)}")
    return mismatched[:20]


@pytest.mark.slow
def test_rust_static_truth_matches_python() -> None:
    assert _differential(_TRUTH, "truth_dump") == []
