"""CPython differentials for the Rust module syntax facts (HF-938 R2).

``molt-discovery`` lowers each admitted module into CPython's ``ast`` shape
and ports ``Python/symtable.c`` per target minor. The differentials compare
it with each target minor's own interpreter over that minor's standard
library and the pinned Ruff parser corpus:

- the tree: every node's kind, location and scalar fields, in field order;
- the module names discovery reads (``SourceModuleNames``): the namespace
  universe, initializer bindings, isolate spawn line and flat callables.
- the nested symbol tables: lexical block kind, nesting and each symbol's
  resolved scope, also over the compiled-program differential corpus.

The universe oracle reads each symbol's real scope. ``Lib/symtable.py``
also treats any table named ``top`` as module scope (``module_scope =
table.name == "top"``), which puts a ``def top``'s locals into the
universe; Molt reads scopes, so the oracle does too.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

from molt import python_interpreter
from molt.python_environment_identity import PythonIdentityVerifier
from molt.target_python import _SUPPORTED_TARGET_PYTHON_VERSIONS, TargetPythonVersion
from tests.process_guard_common import run_guarded_test_process

ROOT = Path(__file__).resolve().parents[1]

_CORPUS = r"""
import sys, sysconfig
from pathlib import Path
root = Path(sysconfig.get_paths()["stdlib"])
for path in sorted(root.rglob("*.py")):
    if "site-packages" not in path.parts:
        print(path)
"""

_TREE = r"""
import ast, struct, sys
sys.set_int_max_str_digits(0)
OPS = (ast.operator, ast.unaryop, ast.boolop, ast.cmpop, ast.expr_context)
def h(b): return b.hex()
def const(v):
    if isinstance(v, bool): return f"bool:{v}"
    if isinstance(v, str): return "str:" + h(v.encode("utf-8", "surrogatepass"))
    if isinstance(v, bytes): return "bytes:" + h(v)
    if isinstance(v, int): return f"int:{v}"
    if isinstance(v, float): return "float:" + struct.pack(">d", v).hex()
    if isinstance(v, complex): return f"complex:{struct.pack('>d', v.real).hex()}:{struct.pack('>d', v.imag).hex()}"
    return type(v).__name__
def attrs(n):
    k = type(n).__name__
    if k in ("FunctionDef", "AsyncFunctionDef", "ClassDef"): return n.name
    if k in ("AugAssign", "BinOp", "UnaryOp", "BoolOp"): return type(n.op).__name__
    if k == "Compare": return ",".join(type(o).__name__ for o in n.ops)
    if k == "AnnAssign": return str(n.simple)
    if k == "Import": return "lazy" if getattr(n, "is_lazy", 0) else ""
    if k == "ImportFrom": return f"{n.module or '-'} {n.level or 0}" + (" lazy" if getattr(n, "is_lazy", 0) else "")
    if k in ("Global", "Nonlocal"): return ",".join(n.names)
    if k == "Name": return f"{n.id} {type(n.ctx).__name__}"
    if k == "Attribute": return f"{n.attr} {type(n.ctx).__name__}"
    if k in ("Subscript", "Starred", "List", "Tuple"): return type(n.ctx).__name__
    if k == "FormattedValue": return str(n.conversion)
    if k == "Interpolation": return f"{h(n.str.encode('utf-8', 'surrogatepass'))} {n.conversion}"
    if k in ("Constant", "MatchSingleton"): return const(n.value)
    if k == "comprehension": return str(n.is_async)
    if k in ("ExceptHandler", "MatchStar", "MatchAs"): return n.name or "-"
    if k == "MatchMapping": return n.rest or "-"
    if k == "arg": return n.arg
    if k == "keyword": return n.arg or "-"
    if k == "alias": return f"{n.name} {n.asname or '-'}"
    if k == "MatchClass": return ",".join(n.kwd_attrs)
    if k in ("TypeVar", "ParamSpec", "TypeVarTuple"): return n.name
    if k == "Dict": return ",".join("0" if x is None else "1" for x in n.keys)
    if k == "arguments": return ",".join("0" if x is None else "1" for x in n.kw_defaults)
    return ""
def dump(n, out):
    pos = (f"{n.lineno},{n.col_offset},{n.end_lineno},{n.end_col_offset}"
           if "lineno" in n._attributes else "-")
    out.append(f"{type(n).__name__}|{pos}|{attrs(n)}")
    for c in ast.iter_child_nodes(n):
        if not isinstance(c, OPS):
            dump(c, out)
sys.setrecursionlimit(100000)
for line in sys.stdin:
    path = line.rstrip("\n")
    print(f"#\t{path}")
    try:
        tree = ast.parse(open(path, "rb").read().decode("utf-8"))
    except (SyntaxError, ValueError, UnicodeDecodeError, RecursionError, MemoryError):
        print("REFUSED")
        continue
    out = []
    dump(tree, out)
    print("\n".join(out))
"""

_NAMES = r"""
import ast, re, symtable, sys
IMPLICIT = {"__name__", "__package__", "__spec__", "__path__", "__file__",
            "__cached__", "__loader__", "__doc__", "__builtins__", "__all__",
            "__annotations__", "__annotate__", "__conditional_annotations__",
            "__dict__", "__getattr__", "__dir__", "__class__", "__debug__"}
GLOBAL = (symtable.GLOBAL_IMPLICIT, symtable.GLOBAL_EXPLICIT)
IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
def scope_names(table):
    names = {s.get_name() for s in table.get_symbols()}
    pending = list(table.get_children())
    while pending:
        child = pending.pop()
        names.update(s.get_name() for s in child.get_symbols() if s._Symbol__scope in GLOBAL)
        pending.extend(child.get_children())
    return names
def key(n): return (n.lineno, n.col_offset, n.end_lineno, n.end_col_offset, type(n).__name__)
def plain(st):
    if isinstance(st, (ast.Pass, ast.Global)): return True
    if isinstance(st, ast.Return): return st.value is None or isinstance(st.value, (ast.Constant, ast.Name))
    if isinstance(st, ast.Expr): return isinstance(st.value, ast.Constant)
    if isinstance(st, ast.Assign):
        return isinstance(st.value, (ast.Constant, ast.Name)) and all(isinstance(t, ast.Name) for t in st.targets)
    return False
for line in sys.stdin:
    path = line.rstrip("\n")
    print(f"#\t{path}")
    try:
        text = open(path, "rb").read().decode("utf-8")
        tree = ast.parse(text)
    except (SyntaxError, ValueError, UnicodeDecodeError, RecursionError, MemoryError):
        print("REFUSED")
        continue
    try:
        table = symtable.symtable(text, "<module>", "exec")
    except (SyntaxError, ValueError):
        print("NONE")
        continue
    universe = scope_names(table) | IMPLICIT
    spawn = None
    for node in ast.walk(tree):
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            universe.update(IDENT.findall(node.value))
            if node.value == "molt_thread_spawn" and (spawn is None or node.lineno < spawn):
                spawn = node.lineno
        annotation = (node.annotation if isinstance(node, (ast.arg, ast.AnnAssign))
                      else node.returns if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
                      else None)
        if annotation is not None:
            universe.update(n.id for n in ast.walk(annotation) if isinstance(n, ast.Name))
    init = {s.get_name() for s in table.get_symbols()
            if s.is_assigned() or s.is_imported() or s.is_namespace()}
    for name in sorted(universe): print(f"U {name}")
    for name in sorted(init): print(f"I {name}")
    if spawn is not None: print(f"S {spawn}")
    for k, name in sorted((key(n), n.name) for n in tree.body if isinstance(n, ast.FunctionDef)
                          and not n.decorator_list and all(plain(s) for s in n.body)):
        print(f"C {k[0]},{k[1]},{k[2]},{k[3]},{k[4]} {name}")
"""

_BINDINGS = r"""
import ast, symtable, sys

SCOPE = {
    0: "unclassified",
    symtable.LOCAL: "local",
    symtable.GLOBAL_EXPLICIT: "global explicit",
    symtable.GLOBAL_IMPLICIT: "global implicit",
    symtable.FREE: "free",
    symtable.CELL: "cell",
}
BLOCK = {"TypeVar bound": "type variable", "type parameter": "type parameters"}

def dump(table, depth):
    block = table.get_type()
    block = getattr(block, "value", block)
    print(f"B\t{depth}\t{BLOCK.get(block, block)}\t{table.get_name()}")
    for name in sorted(table.get_identifiers()):
        symbol = table.lookup(name)
        print(f"N\t{name}\t{SCOPE[symbol._Symbol__scope]}")
    for child in table.get_children():
        dump(child, depth + 1)

for line in sys.stdin:
    path = line.rstrip("\n")
    print(f"#\t{path}")
    try:
        text = open(path, "rb").read().decode("utf-8")
        ast.parse(text, filename=path)
    except (SyntaxError, ValueError, UnicodeDecodeError, RecursionError, MemoryError):
        print("REFUSED")
        continue
    try:
        table = symtable.symtable(text, path, "exec")
    except (SyntaxError, ValueError):
        print("NONE")
        continue
    dump(table, 0)
"""


def _ruff_parser_corpus() -> list[str]:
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


def _cpython(target: TargetPythonVersion, script: str, stdin: str) -> str:
    with PythonIdentityVerifier() as verifier:
        command = python_interpreter.resolve_target_python_command(
            target, verifier=verifier, cwd=ROOT
        )
    return run_guarded_test_process(
        [*command, "-I", "-B", "-W", "ignore", "-c", script],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
        input=stdin,
    ).stdout


def _rust(example: str, minor: int, paths: list[str], *example_args: str) -> str:
    return run_guarded_test_process(
        [
            "cargo",
            "run",
            "--quiet",
            "--release",
            "-p",
            "molt-discovery",
            "--example",
            example,
            "--",
            *example_args,
        ],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
        input="".join(f"{minor}\t{path}\n" for path in paths),
    ).stdout


def _by_file(output: str) -> dict[str, list[str]]:
    files: dict[str, list[str]] = {}
    current: list[str] = []
    for line in output.splitlines():
        if line.startswith("#\t"):
            current = files.setdefault(line[2:], [])
        else:
            current.append(line)
    return files


def _corpus(target: TargetPythonVersion) -> list[str]:
    stdlib = _cpython(target, _CORPUS, "").split()
    return sorted({*stdlib, *_ruff_parser_corpus()})


def _mismatches(
    target: TargetPythonVersion,
    script: str,
    example: str,
    *example_args: str,
    extra_sources: tuple[str, ...] = (),
) -> list[str]:
    corpus = sorted({*_corpus(target), *extra_sources})
    stdin = "".join(f"{path}\n" for path in corpus)
    expected = _by_file(_cpython(target, script, stdin))
    actual = _by_file(_rust(example, target.feature_version[1], corpus, *example_args))
    mismatched = sorted(path for path in corpus if expected[path] != actual[path])
    print(
        f"{target.short} {example}: {len(corpus)} sources, {len(mismatched)} mismatched",
        file=sys.stderr,
    )
    return mismatched


@pytest.mark.slow
@pytest.mark.parametrize(
    "target", _SUPPORTED_TARGET_PYTHON_VERSIONS, ids=lambda target: target.short
)
def test_rust_tree_matches_cpython_ast(target: TargetPythonVersion) -> None:
    assert _mismatches(target, _TREE, "syntax_dump") == []


@pytest.mark.parametrize(
    "target", _SUPPORTED_TARGET_PYTHON_VERSIONS, ids=lambda target: target.short
)
def test_rust_string_literals_keep_python_code_points(
    target: TargetPythonVersion, tmp_path: Path
) -> None:
    source = tmp_path / "literal_code_points.py"
    target_sensitive = tmp_path / "raw_format_escape.py"
    text = r"""
lone = "\ud800"
replacement = "�\ufffd"
replacement_named = "\N{REPLACEMENT CHARACTER}"
replacement_escaped = "\ufffd\\ud800"
replacement_raw = r"�\ud800"
pair = "\ud83d\ude00"
scalar = "\U0001f600"
raw = r"\ud800"
escaped = "\\ud800"
mixed = "\ufffd" "\ud800" U"\U0000DFFF" r"\ud800"
formatted = f"{{\ud800}}{1}\ufffd"
formatted_replacement = f"�\\ud800{1}"
raw_formatted = rf"{{\ud800}}{1}"
combined = "\ud800" f"{1}" "\ude00"
nested = f"{7:\ud800{2}\ufffd}"
raw_nested = rf"{7:\ud800{2}\ufffd}"
named = f"\N{LATIN SMALL LETTER E WITH ACUTE}{'\ud800'}"
debug = f"{'\ud800'=}"
"""
    if target.feature_version >= (3, 14):
        text += r'template = t"{{\ud800}}{7:\udfff}" rt"\ud800"' + "\n"
    text += "physical_newline = '''first\r\nsecond\rthird'''\n"
    text += "formatted_newline = rf'''first\r\n{1}\rthird'''\n"
    text += 'escaped_newline_control = "\\r"\n'
    source.write_bytes(text.encode("utf-8"))
    target_sensitive.write_text(r'value = rf"{7:\uQ}"' + "\n", encoding="utf-8")
    paths = [str(source), str(target_sensitive)]
    expected = _by_file(_cpython(target, _TREE, "\n".join(paths) + "\n"))
    assert expected[str(source)][0].startswith("Module|")
    assert (expected[str(target_sensitive)] == ["REFUSED"]) == (
        target.feature_version == (3, 12)
    )
    assert _by_file(_rust("syntax_dump", target.feature_version[1], paths)) == expected


@pytest.mark.slow
@pytest.mark.parametrize(
    "target", _SUPPORTED_TARGET_PYTHON_VERSIONS, ids=lambda target: target.short
)
def test_rust_module_names_match_cpython_symtable(target: TargetPythonVersion) -> None:
    assert _mismatches(target, _NAMES, "module_names_dump") == []


@pytest.mark.slow
@pytest.mark.parametrize(
    "target", _SUPPORTED_TARGET_PYTHON_VERSIONS, ids=lambda target: target.short
)
def test_rust_lexical_bindings_match_cpython_symtable(
    target: TargetPythonVersion,
) -> None:
    programs = tuple(str(path) for path in (ROOT / "tests/differential").rglob("*.py"))
    assert programs
    assert (
        _mismatches(
            target, _BINDINGS, "module_names_dump", "--bindings", extra_sources=programs
        )
        == []
    )
