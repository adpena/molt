"""CPython differentials for the Rust module syntax facts (HF-938 R2).

``molt-discovery`` lowers each admitted module into CPython's ``ast`` shape
and ports ``Python/symtable.c`` per target minor. The differentials compare
it with each target minor's own interpreter over that minor's standard
library and the pinned Ruff parser corpus:

- the tree: every node's kind, AST base, location and scalar fields, in field order;
- the module names discovery reads (``SourceModuleNames``): the namespace
  universe, initializer bindings, isolate spawn line and flat callables.
- the nested symbol tables: lexical block kind, nesting and each symbol's
  resolved scope, also over the compiled-program differential corpus.
- the lowering scope tree (`closed_world::scope`): the storage each scope's
  code reads for each name it uses, against the symtable scope classes, over
  the same sources. Lowering reads this tree, not the symtable port.

The universe oracle reads each symbol's real scope. ``Lib/symtable.py``
also treats any table named ``top`` as module scope (``module_scope =
table.name == "top"``), which puts a ``def top``'s locals into the
universe; Molt reads scopes, so the oracle does too.
"""

from __future__ import annotations

import json
import sys
from collections import Counter
from pathlib import Path

import pytest

from molt import python_interpreter
from molt.python_environment_identity import PythonIdentityVerifier
from molt.target_python import TargetPythonVersion, _parse_target_python_version
from molt.target_python_policy import REQUIRED_TARGET_PYTHON_SHORT_VERSIONS
from tests.process_guard_common import run_guarded_test_process

ROOT = Path(__file__).resolve().parents[1]

pytestmark = pytest.mark.parametrize(
    "target",
    tuple(map(_parse_target_python_version, REQUIRED_TARGET_PYTHON_SHORT_VERSIONS)),
    ids=lambda target: target.short,
)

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
    out.append(f"{type(n).__name__}|{int(isinstance(n, ast.stmt))},{int(isinstance(n, ast.expr))}|{pos}|{attrs(n)}")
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


def _cpython(
    target: TargetPythonVersion, script: str, stdin: str, *, site: bool = True
) -> str:
    with PythonIdentityVerifier() as verifier:
        command = python_interpreter.resolve_target_python_command(
            target, verifier=verifier, cwd=ROOT
        )
    isolation = ("-I",) if site else ("-I", "-S")
    return run_guarded_test_process(
        [*command, *isolation, "-B", "-W", "ignore", "-c", script],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
        input=stdin,
    ).stdout


def _rust(example: str, minor: int, paths: list[str]) -> str:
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
    *,
    extra_sources: tuple[str, ...] = (),
) -> list[str]:
    corpus = sorted({*_corpus(target), *extra_sources})
    stdin = "".join(f"{path}\n" for path in corpus)
    expected = _by_file(_cpython(target, script, stdin))
    actual = _by_file(_rust(example, target.feature_version[1], corpus))
    mismatched = sorted(path for path in corpus if expected[path] != actual[path])
    print(
        f"{target.short} {example}: {len(corpus)} sources, {len(mismatched)} mismatched",
        file=sys.stderr,
    )
    return mismatched


@pytest.mark.slow
def test_rust_tree_matches_cpython_ast(target: TargetPythonVersion) -> None:
    assert _mismatches(target, _TREE, "syntax_dump") == []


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
def test_rust_symbols_match_cpython_symtable(target: TargetPythonVersion) -> None:
    programs = tuple(str(path) for path in (ROOT / "tests/differential").rglob("*.py"))
    assert programs
    assert (
        _mismatches(target, _NAMES, "module_names_dump", extra_sources=programs) == []
    )


_SCOPES = r"""
import symtable, sys
GLOBAL = (symtable.GLOBAL_IMPLICIT, symtable.GLOBAL_EXPLICIT)
PEP695 = ("type alias", "type parameters", "type variable")
def storage(block, scope):
    if block == "module" or scope in GLOBAL: return "global"
    if scope == symtable.FREE: return "free"
    if scope == symtable.CELL: return "cell"
    if scope == symtable.LOCAL: return "class" if block == "class" else "fast"
    return "unclassified"
def used(symbol):
    # A free name that only passes a capture through this scope is not read
    # or written by its code, so lowering never asks for its storage.
    return (symbol.is_referenced() or symbol.is_assigned() or symbol.is_parameter()
            or symbol.is_imported() or symbol.is_declared_global() or symbol.is_nonlocal())
def bound(symbol):
    # A walrus target in a module-level comprehension is a declared global.
    return symbol.is_assigned() or symbol.is_imported() or symbol.is_declared_global()
def pep695(table):
    return any(
        getattr(c.get_type(), "value", c.get_type()) in PEP695 or pep695(c)
        for c in table.get_children()
    )
def dump(table, owner=""):
    block = table.get_type()
    block = getattr(block, "value", block)
    # Lambda and comprehension blocks are named `<lambda>`, `<genexpr>`, ...
    name = table.get_name().strip("<>")
    # The Rust tree spells a private definition name mangled, as it binds.
    private = name.startswith("__") and not name.endswith("__")
    if owner and private and block in ("function", "class"):
        name = f"_{owner}{name}"
    print(f"B\t{block}\t{name}\t{table.get_lineno()}")
    # A block enclosing a PEP 695 scope (a `type` statement, a generic
    # definition): lowering refuses it, so the comparison states its differences.
    if pep695(table):
        print("G")
    if block == "class":
        owner = table.get_name().lstrip("_")
    # Every module name is a global by rule, so the module block lists the
    # names it binds: the Rust module scope has no body region to read.
    keep = bound if block == "module" else used
    for name in sorted(table.get_identifiers()):
        symbol = table.lookup(name)
        if keep(symbol):
            print(f"N\t{name}\t{storage(block, symbol._Symbol__scope)}")
    for child in table.get_children():
        dump(child, owner)
for line in sys.stdin:
    path = line.rstrip("\n")
    print(f"#\t{path}")
    try:
        text = open(path, "rb").read().decode("utf-8")
        table = symtable.symtable(text, "<module>", "exec")
    except (SyntaxError, ValueError, UnicodeDecodeError, RecursionError, MemoryError):
        print("REFUSED")
        continue
    dump(table)
"""

type _ScopeBlocks = dict[tuple[str, ...], dict[str, str]] | None

_TYPE_PARAMETER_BLOCKS = frozenset({"type parameters", "type alias", "type variable"})

# Differences that are model choices, each with why lowering does not read the
# storage the two sides disagree on. Any other difference fails the test.
_STATED_ANNOTATION = (
    "annotation scopes: CPython 3.14+ has one `__annotate__` block per annotated "
    "definition, Rust one scope per deferred annotation expression; annotation "
    "scopes are not compared"
)
_STATED_GENERIC = (
    "PEP 695 scopes: Rust has no type-parameter or type-alias scopes, and lowering "
    "refuses a generic definition (the plans' `parameters`), a `type` statement "
    "(no statement arm), and so every body enclosing either"
)
_STATED_MODULE = (
    "module block name set: every module name is global by rule, so only the "
    "names listed can differ (CPython lists `global` declarations, Rust merged "
    "comprehension targets); no storage differs"
)
_STATED_CLASS_CELL = (
    "implicit `__class__`: CPython lists the class cell and a method's free name "
    "even without a `__class__` read (for `super()`); lowering builds that cell "
    "from the class layout, not from `storage`"
)
_STATED_CONDITIONAL = (
    "`__conditional_annotations__`: CPython 3.14+ compiler bookkeeping for "
    "conditional class annotations; the class plan refuses such a class"
)
_STATED_IMPLICIT_PARAMETER = (
    "`.0`: the implicit iterator parameter of a generator expression; lowering "
    "passes the first iterator as the argument, not by name"
)
_STATED_CLASS_COMPREHENSION = (
    "inline comprehension in a class body: CPython's merged table marks its "
    "targets local to the class block, but they run as fast locals "
    "(`LOAD_FAST_AND_CLEAR`), as Rust says"
)
_STATED_ANNOTATION_READ = (
    "annotation-only read: Rust counts a name an annotation reads; CPython 3.14+ "
    "moves it into `__annotate__` or never evaluates it (a local's annotation); "
    "lowering reads no storage for it"
)


def _stated_difference(
    kind: str,
    name: str | None,
    line: str,
    generic_lines: frozenset[str],
    cpython: str | None = None,
    rust: str | None = None,
) -> str | None:
    if kind == "annotation":
        return _STATED_ANNOTATION
    if kind in _TYPE_PARAMETER_BLOCKS or line in generic_lines:
        return _STATED_GENERIC
    if name is None:
        return None
    if kind == "module" and (cpython is None or rust is None):
        return _STATED_MODULE
    if rust is None and name == "__class__":
        return _STATED_CLASS_CELL
    if rust is None and name == "__conditional_annotations__":
        return _STATED_CONDITIONAL
    if rust is None and name.startswith("."):
        return _STATED_IMPLICIT_PARAMETER
    if kind == "class" and (cpython, rust) == ("class", "fast"):
        return _STATED_CLASS_COMPREHENSION
    if kind in ("class", "function") and cpython is None and rust == "global":
        return _STATED_ANNOTATION_READ
    return None


def _scope_blocks(
    output: str,
) -> tuple[dict[str, _ScopeBlocks], dict[str, frozenset[tuple[str, ...]]]]:
    """Each file's blocks, and the blocks that host a PEP 695 scope."""
    files: dict[str, _ScopeBlocks] = {}
    hosts: dict[str, frozenset[tuple[str, ...]]] = {}
    for path, lines in _by_file(output).items():
        blocks: dict[tuple[str, ...], dict[str, str]] = {}
        seen: Counter[tuple[str, ...]] = Counter()
        names: dict[str, str] = {}
        key: tuple[str, ...] = ()
        generic: set[tuple[str, ...]] = set()
        refused = False
        for line in lines:
            if line == "REFUSED":
                refused = True
                break
            tag, *fields = line.split("\t")
            if tag == "B":
                head = tuple(fields)
                seen[head] += 1
                key = (*head, str(seen[head]))
                names = blocks.setdefault(key, {})
            elif tag == "G":
                generic.add(key)
            else:
                names[fields[0]] = fields[1]
        files[path] = None if refused else blocks
        hosts[path] = frozenset(generic)
    return files, hosts


def _scope_differences(
    expected: dict[str, _ScopeBlocks],
    actual: dict[str, _ScopeBlocks],
    generic_hosts: dict[str, frozenset[tuple[str, ...]]],
) -> tuple[Counter[str], Counter[str], dict[str, str], int]:
    """Count storage disagreements by class, with one example of each.

    The first table holds unstated differences; the second counts the stated
    model classes by reason.
    """
    table: Counter[str] = Counter()
    stated: Counter[str] = Counter()
    examples: dict[str, str] = {}
    compared = 0

    def note(difference: str, where: str, reason: str | None = None) -> None:
        if reason is not None:
            stated[reason] += 1
            return
        table[difference] += 1
        examples.setdefault(difference, where)

    for path, cpython in expected.items():
        rust = actual.get(path)
        if cpython is None or rust is None:
            if (cpython is None) != (rust is None):
                note(
                    f"file refused by {'CPython' if cpython is None else 'Rust'}", path
                )
            continue
        generic_lines = frozenset(
            block[2] for block in cpython if block[0] in _TYPE_PARAMETER_BLOCKS
        ) | frozenset(
            block[2]
            for block in generic_hosts.get(path, frozenset())
            if block[0] in ("function", "class")
        )
        for block in sorted(cpython.keys() | rust.keys()):
            where = f"{path}:{block[2]} {block[0]} {block[1]}"
            reason = _stated_difference(block[0], None, block[2], generic_lines)
            if block not in rust:
                note(f"{block[0]} block only in CPython", where, reason)
                continue
            if block not in cpython:
                note(f"{block[0]} block only in Rust", where, reason)
                continue
            ours, theirs = rust[block], cpython[block]
            for name in sorted(ours.keys() | theirs.keys()):
                if name not in ours:
                    note(
                        f"{block[0]}: {theirs[name]} name only in CPython",
                        f"{where}: {name}",
                        reason
                        or _stated_difference(
                            block[0], name, block[2], generic_lines, theirs[name]
                        ),
                    )
                elif name not in theirs:
                    note(
                        f"{block[0]}: {ours[name]} name only in Rust",
                        f"{where}: {name}",
                        reason
                        or _stated_difference(
                            block[0], name, block[2], generic_lines, None, ours[name]
                        ),
                    )
                else:
                    compared += 1
                    if ours[name] != theirs[name]:
                        note(
                            f"{block[0]}: CPython {theirs[name]}, Rust {ours[name]}",
                            f"{where}: {name}",
                            reason
                            or _stated_difference(
                                block[0],
                                name,
                                block[2],
                                generic_lines,
                                theirs[name],
                                ours[name],
                            ),
                        )
    return table, stated, examples, compared


@pytest.mark.slow
def test_rust_scope_storage_matches_cpython_symtable(
    target: TargetPythonVersion,
) -> None:
    """Lowering reads `ScopeTree::storage`, not the symtable port; check it."""
    programs = tuple(str(path) for path in (ROOT / "tests/differential").rglob("*.py"))
    corpus = sorted({*_corpus(target), *programs})
    expected, generic_hosts = _scope_blocks(
        _cpython(target, _SCOPES, "".join(f"{path}\n" for path in corpus))
    )
    actual, _ = _scope_blocks(_rust("scopes_dump", target.feature_version[1], corpus))
    table, stated, examples, compared = _scope_differences(
        expected, actual, generic_hosts
    )
    print(
        f"{target.short} scopes_dump: {len(corpus)} sources, {compared} names compared",
        file=sys.stderr,
    )
    for reason, count in stated.most_common():
        print(f"stated {count}\t{reason}", file=sys.stderr)
    for difference, count in table.most_common():
        print(f"{count}\t{difference}\t{examples[difference]}", file=sys.stderr)
    assert not table
