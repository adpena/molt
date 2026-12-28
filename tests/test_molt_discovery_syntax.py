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
- the lowering scope tree (`closed_world::scope`): the storage of each name
  occurrence against CPython bytecode positions, including PEP 709 scopes.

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
    except SyntaxError as error:
        print(f"NONE\t{error.msg}")
        continue
    except ValueError:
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
    result = run_guarded_test_process(
        [*command, *isolation, "-B", "-W", "ignore", "-c", script],
        cwd=ROOT,
        check=False,
        capture_output=True,
        text=True,
        input=stdin,
    )
    if result.returncode:
        raise AssertionError(result.stderr)
    return result.stdout


def _rust(
    example: str, minor: int, paths: list[str], *, package: str = "molt-discovery"
) -> str:
    return run_guarded_test_process(
        [
            "cargo",
            "run",
            "--quiet",
            "--locked",
            # All probes read frontend facts. Even the backend's scope probe
            # uses NameOperation without generating native code.
            "--no-default-features",
            "--profile",
            "release-fast",
            "-p",
            package,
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


def test_assignment_expression_scopes(
    target: TargetPythonVersion, tmp_path: Path
) -> None:
    programs = (
        "[i for i in (xs := range(3))]",
        "[(i := 2) for i in r]",
        "[[ (i := j) for j in r ] for i in r]",
        "[(x := 1) for i in r for x in r]",
        "class C:\n    seq = [(x := i) for i in r]",
        "type Alias = [(t := i) for i in seq]",
        "class C[T: [(x := i) for i in r]]: pass",
        "class C[T]([(x := i) for i in r]): pass",
        "def f(a: [(y := 1) for _ in r]): pass",
        "def g():\n    z: [(y := 1) for _ in [1]]\n    return y",
        "from __future__ import annotations\ndef g():\n    z: [(y := 1) for _ in [1]]\n    return y",
        "def g():\n    def f(a: [(y := 1) for _ in [1]]): pass\n    class C:\n        nonlocal y\n        y = 2\n    return y",
        "from math import *\ntype X = int",
        "class Base: pass\nclass Outer:\n    class Base: pass\n    class C[T](Base): pass",
        "def f():\n    class Base: pass\n    class Outer:\n        class C[T](Base): pass",
        "class C[T](Base): pass",
        "def f(flag):\n    try:\n        if flag: return\n        first = 1\n        last = 2\n    finally:\n        print(last)",
        "def g(xs):\n    for x in xs:\n        try:\n            if x: continue\n            a, b = x\n        finally:\n            print(b)",
        "type A = tuple[[int for int in (str,)][0], int]",
        "class Base[T]: pass\nclass Outer:\n    class Node[T](Base[T]):\n        def get(self) -> T: ...",
        "def f():\n    global n\n    n += 1",
        "[(__all__ := ['a']) for _ in [1]]",
        "class Base: pass\ndef f(ns):\n    class K[T](ns.update(limit=2) or Base): pass",
        "def f(ns):\n    def g(a:ns.update(limit=2)): pass\n    return g.__annotations__",
        "conv=int\ndef f(conv):\n    class C:\n        conv=conv\n        def m(self,s):return conv(s)",
        "def f():\n    __class__=2\n    class C:\n        r=[__class__ for _ in [1]]",
        "def f(ns):return [ns[k] for k in ks]",
        # Siblings borrow the same enclosing bindings. Neither class shadowing
        # nor an explicit global in one child can leak into the next.
        "def outer[T]():\n    class C:\n        T = 1\n        def method():\n            nonlocal T\n            return T",
        "def outer[T]():\n    class C:\n        T = 1\n    def sibling():\n        nonlocal T\n        return T",
        "def outer():\n    x = 0\n    def child():\n        global x\n        def inner(): return x\n    def sibling():\n        nonlocal x\n        return x",
        "def outer():\n    x = 0\n    class C:\n        global x\n        def inner(): return x\n    def sibling(): return x",
        "class Outer[__T]:\n    def method(self, __x: __T): return __x",
        "def outer():\n    def first():\n        z = 0\n        return lambda: z\n    def sibling():\n        nonlocal z\n        return z",
        "def outer():\n    x=5\n    def f():\n        a=[x for x in [1]]\n        b=[x for _ in [1]]\n        return a,b",
        "x=5\ndef f():\n    a=[x for x in [1]]\n    b=[x for _ in [1]]\n    return a,b",
    )
    paths = []
    for index, program in enumerate(programs):
        source = tmp_path / f"scope_{index}.py"
        source.write_text(program + "\n", encoding="utf-8")
        paths.append(str(source))
    _compare_storage(
        paths,
        _by_file(_cpython(target, _SCOPES, "\n".join(paths) + "\n")),
        _by_file(
            _rust(
                "scopes_dump", target.feature_version[1], paths, package="molt-backend"
            )
        ),
    )
    # An unchanged opcode cannot excuse a missing physical home.
    frame = ["F\t0\tf\tx\tz\ta,b", "Z\t1\t2\t0"]
    changed = [frame[0].removesuffix(",b"), frame[1]]
    assert _compare_frames(frame, frame) == (1, [])
    assert _compare_frames(frame, changed)[1]
    sibling = paths[-1]
    assert any(
        row.startswith("N\t4\t") and row.endswith("\tGLOBAL")
        for row in _by_file(_cpython(target, _SCOPES, sibling + "\n"))[sibling]
    )
    expected = _by_file(_cpython(target, _NAMES, "\n".join(paths) + "\n"))
    assert (
        _by_file(_rust("module_names_dump", target.feature_version[1], paths))
        == expected
    )


@pytest.mark.slow
def test_rust_symbols_match_cpython_symtable(target: TargetPythonVersion) -> None:
    programs = tuple(str(path) for path in (ROOT / "tests/differential").rglob("*.py"))
    assert programs
    assert (
        _mismatches(target, _NAMES, "module_names_dump", extra_sources=programs) == []
    )


_SCOPES = r"""
import ast, dis, symtable, sys, types

LAMBDA = symtable.symtable("lambda: None","<lambda>","exec").get_children()[0].get_name()
GLOBAL = (symtable.GLOBAL_IMPLICIT, symtable.GLOBAL_EXPLICIT)
def storage(block, scope):
    if block == "module" or scope in GLOBAL: return "global"
    if scope == symtable.FREE: return "free"
    if scope == symtable.CELL: return "cell"
    if scope == symtable.LOCAL: return "class" if block == "class" else "fast"
    return "unclassified"
BLOCK = {"TypeVar bound": "type variable", "type parameter": "type parameters"}

def blocks(table, depth):
    block = table.get_type()
    block = getattr(block, "value", block)
    block_index.setdefault((BLOCK.get(block,block),table.get_name(),table.get_lineno()),[]).append(table)
    print(f"B\t{depth}\t{BLOCK.get(block, block)}\t{table.get_name()}")
    for name in sorted(table.get_identifiers()):
        symbol = table.lookup(name)
        print(f"Y\t{name}\t{storage(block, symbol._Symbol__scope)}")
    for child in table.get_children():
        blocks(child, depth + 1)

def binder(node):
    if isinstance(node,ast.arg):
        name=node.arg
    elif isinstance(node,ast.alias):
        name=node.asname or node.name.partition(".")[0]
    elif isinstance(node,ast.MatchMapping):
        name=node.rest
    else:
        name=node.name
    current=node
    while True:
        parent,field=parents[current]
        if isinstance(parent,ast.Module):
            return "global"
        if isinstance(node,ast.type_param) and field=="type_params":
            identity=("type parameters",parent.name.id if isinstance(parent,ast.TypeAlias) else parent.name,parent.lineno)
            break
        if isinstance(parent,(ast.ClassDef,ast.FunctionDef,ast.AsyncFunctionDef,ast.Lambda)) and field in ("body","args"):
            kind="class" if isinstance(parent,ast.ClassDef) else "function"
            identity=(kind,getattr(parent,"name",LAMBDA),parent.lineno)
            break
        current=parent
    # Python mangles a private identifier in the enclosing class.
    scope=parent
    while not isinstance(scope,(ast.Module,ast.ClassDef)):
        scope,_=parents[scope]
    if isinstance(scope,ast.ClassDef) and name.startswith("__") and not name.endswith("__") and scope.name.lstrip("_"):
        name="_"+scope.name.lstrip("_")+name
    choices=block_index.get(identity,())
    symbols=(t.lookup(name) for t in choices if name in t.get_identifiers())
    answers={storage(identity[0],symbol._Symbol__scope) for symbol in symbols
             if not isinstance(node,ast.arg) or symbol.is_parameter()}
    assert len(answers)==1,(path,node.lineno,identity,name,answers)
    return answers.pop()

def stops(op, value):
    return isinstance(value,ast.Constant) and bool(value.value)==isinstance(op,ast.Or)

def truth(expr):
    if isinstance(expr,ast.Constant):
        return bool(expr.value)
    if isinstance(expr,ast.BoolOp) and stops(expr.op,expr.values[0]):
        return isinstance(expr.op,ast.Or)
    return None

def contains(extent, position):
    return (extent is not None
            and (extent.lineno,extent.col_offset) <= (position.lineno,position.col_offset)
            and (position.end_lineno,position.end_col_offset) <= (extent.end_lineno,extent.end_col_offset))

def dump(code, sites, parents=()):
    # CPython locals-plus places free slots after locals and unshared
    # cells. A PEP 709 target can create a cell at a free slot for the
    # extent of the inlined comprehension. Names alone are ambiguous.
    frame=len(frames)
    frames.append(code)
    if not original:
        print("F",frame,code.co_name,",".join(code.co_cellvars),",".join(code.co_freevars),",".join(code.co_varnames),sep="\t")
    for item in code.co_consts:
        if isinstance(item,types.CodeType):
            dump(item,sites,(code, *parents))
    first_free=code.co_nlocals+sum(name not in code.co_varnames for name in code.co_cellvars)
    inline_cells={}
    for inst in dis.get_instructions(code):
        if inst.opname=="MAKE_CELL" and inst.positions.lineno is not None:
            # Nested comprehensions may replace the same free slot. Both
            # cells belong to this frame until the outer extent ends.
            if not contains(inline_cells.get(inst.arg), inst.positions):
                inline_cells[inst.arg]=inst.positions
        op = inst.opname
        if not op.startswith(("LOAD_", "STORE_", "DELETE_")):
            continue
        p = inst.positions
        key = (p.lineno,p.col_offset,p.end_lineno,p.end_col_offset)
        key = original.get(key,key)
        if op.startswith("STORE_") and key in declarations:
            key=declarations[key]
        if key not in sites:
            continue
        kind = op.split("_",1)[1]
        if kind.startswith("FAST"):
            kind = "FAST"
        if kind not in {"FAST","NAME","GLOBAL","DEREF","FROM_DICT_OR_DEREF","FROM_DICT_OR_GLOBALS"}:
            continue
        name = sites[key]
        # Trust the child value operation over the enclosing LOAD_FAST
        # that passes its cell to MAKE_FUNCTION at the very same span.
        # A PEP 709 slot can also be used as an ordinary fast local.
        if key in observed and op.startswith("LOAD_FAST") and inst.argval in (*code.co_cellvars,*code.co_freevars):
            continue
        operands = inst.argval if isinstance(inst.argval,tuple) else (inst.argval,)
        if not any(isinstance(arg,str) and (arg==name or (name.startswith("__") and arg.endswith(name))) for arg in operands):
            continue
        if kind in ("DEREF","FROM_DICT_OR_DEREF"):
            for depth,owner in enumerate((code,*parents)):
                local=inst.argval in owner.co_cellvars
                if depth==0 and inst.argval in owner.co_freevars:
                    local=inst.arg<first_free or contains(inline_cells.get(inst.arg), p)
                if local:
                    print("C",*key,depth,sep="\t")
                    break
                assert inst.argval in owner.co_freevars, (path,inst,owner.co_name)
            else:
                raise AssertionError((path,inst))
        print("Z",*key,frame,sep="\t")
        observed.add(key)
        print("U" if original else "N",*key,kind,sep="\t")

for line in sys.stdin:
    path = line.rstrip("\n")
    print(f"#\t{path}")
    try:
        text = open(path,"rb").read().decode("utf-8")
        tree = ast.parse(text)
    except SyntaxError as error:
        print("PARSE\t" + error.msg.replace("\n","\\n"))
        continue
    try:
        table=symtable.symtable(text,"<module>","exec")
    except SyntaxError as error:
        print(f"NONE\t{error.msg}")
        continue
    except ValueError:
        print("NONE")
        continue
    sites = {(n.lineno,n.col_offset,n.end_lineno,n.end_col_offset):n.id for n in ast.walk(tree) if isinstance(n,ast.Name)}
    declarations={(n.lineno,n.col_offset,n.end_lineno,n.end_col_offset):(n.name.lineno,n.name.col_offset,n.name.end_lineno,n.name.end_col_offset) for n in ast.walk(tree) if isinstance(n,ast.TypeAlias)}
    print("S",len(sites),sep="\t")
    block_index={}
    blocks(table,0)
    parents={child:(parent,field) for parent in ast.walk(tree) for field,items in ast.iter_fields(parent)
             for child in (items if isinstance(items,list) else (items,)) if isinstance(child,ast.AST)}
    for node in ast.walk(tree):
        if (isinstance(node,(ast.arg,ast.FunctionDef,ast.AsyncFunctionDef,ast.ClassDef,ast.type_param))
            or isinstance(node,ast.alias) and node.name!="*"
            or isinstance(node,(ast.ExceptHandler,ast.MatchAs,ast.MatchStar)) and node.name
            or isinstance(node,ast.MatchMapping) and node.rest):
            print("D",node.lineno,node.col_offset,node.end_lineno,node.end_col_offset,binder(node),sep="\t")
    try:
        code = compile(text,"<module>","exec")
    except SyntaxError as error:
        print("COMPILE",error.msg,sep="\t")
        continue
    observed = set()
    original = {}
    frames=[]
    dump(code,sites)
    # A superinstruction has both operands but only its first span.
    # CPython's make_super_instruction cannot combine different lines.
    # Give each missing Name its own line in a second public compile,
    # preserving the syntax and mapping the operand back to its real span.
    missing = {key:sites[key] for key in sites.keys()-observed}
    if missing:
        line = text.count("\n")+1
        for node in ast.walk(tree):
            if isinstance(node,ast.Name):
                key=node.lineno,node.col_offset,node.end_lineno,node.end_col_offset
                if key in missing:
                    line += 1
                    original[line,node.col_offset,line,node.end_col_offset]=key
                    node.lineno=node.end_lineno=line
        frames=[]
        dump(compile(tree,"<module>","exec"),missing)
    remaining=sites.keys()-observed
    if remaining:
        future=any(isinstance(st,ast.ImportFrom) and st.module=="__future__" and any(a.name=="annotations" for a in st.names) for st in tree.body)
        for node in ast.walk(tree):
            if not isinstance(node,ast.Name):continue
            key=node.lineno,node.col_offset,node.end_lineno,node.end_col_offset
            key=original.get(key,key)
            if key not in remaining:continue
            current=node
            reason=None
            while current in parents:
                child=current
                current,field=parents[child]
                if isinstance(current,ast.AnnAssign) and field=="target" and current.value is None:
                    reason="declaration without assignment"
                    break
                if isinstance(current,(ast.If,ast.IfExp)) and truth(current.test) is not None and field==("orelse" if truth(current.test) else "body"):
                    reason="dead conditional expression" if isinstance(current,ast.IfExp) else "constant branch"
                    break
                if isinstance(current,ast.BoolOp) and any(stops(current.op,v) for v in current.values[:current.values.index(child)]):
                    reason="short circuit"
                    break
                if isinstance(current,ast.match_case) and field=="body" and truth(current.guard) is False:
                    reason="constant match guard"
                    break
                if isinstance(current,ast.Try) and field=="orelse" and any(isinstance(st,ast.Raise) for st in current.body):
                    reason="try body raises"
                    break
                siblings=getattr(current,field)
                if isinstance(siblings,list) and isinstance(child,ast.stmt) and any(isinstance(st,(ast.Raise,ast.Return,ast.Break,ast.Continue)) for st in siblings[:siblings.index(child)]):
                    reason="after control transfer"
                    break
                if field in ("annotation","returns"):
                    if future:
                        reason="postponed annotation"
                    elif isinstance(current,ast.AnnAssign) and not current.simple:
                        reason="non-simple annotation target"
                    else:
                        while current in parents:
                            current,_=parents[current]
                            if isinstance(current,(ast.FunctionDef,ast.AsyncFunctionDef)):
                                reason="function-local annotation"
                                break
                            if isinstance(current,(ast.ClassDef,ast.Module)):break
                    break
            if node.id=="__debug__": reason="compile-time debug flag"
            print("X",*key,reason or "unexplained",sep="\t")
    del code
"""


def _frame_rows(
    rows: list[str],
) -> tuple[dict[str, tuple[str, str, str, str]], dict[str, str]]:
    frames: dict[str, tuple[str, str, str, str]] = {}
    sites: dict[str, str] = {}
    for row in rows:
        if row.startswith("F\t"):
            _, index, name, cells, free, variables = row.split("\t")
            assert index not in frames
            frames[index] = name, cells, free, variables
        elif row.startswith("Z\t"):
            site, index = row.rsplit("\t", 1)
            assert sites.setdefault(site, index) == index
    return frames, sites


def _compare_frames(
    source: list[str], lowered: list[str]
) -> tuple[int, list[tuple[str, ...]]]:
    """Match code objects by emitted source positions, independent of traversal order."""
    expected, observed = _frame_rows(source)
    actual, owners = _frame_rows(lowered)
    paired: dict[str, str] = {}
    matched: set[str] = set()
    differences: list[tuple[str, ...]] = []
    for row in lowered:
        if row.startswith("NO_FRAME\t"):
            differences.append(("unavailable code layout", row))
    for site, index in observed.items():
        owner = owners.get(site)
        if owner is None or owner not in actual:
            differences.append(("missing owner", site))
        elif index in paired:
            if owner != paired[index]:
                differences.append(("split frame", site))
        elif owner in matched:
            differences.append(("shared frame", site))
        else:
            paired[index] = owner
            matched.add(owner)
            if expected[index][1:] != actual[owner][1:]:
                differences.append(
                    ("frame layout", site, *expected[index], *actual[owner])
                )
    # Constant-only and empty bodies have no executable Name. Each still
    # consumes its own code object, even when several have the same name.
    remaining = Counter(row for owner, row in actual.items() if owner not in matched)
    for index, layout in expected.items():
        if index not in paired:
            if not remaining[layout]:
                differences.append(("unmatched frame", *layout))
            else:
                remaining[layout] -= 1
    return len(expected), differences


def _compare_storage(
    paths: list[str], expected: dict[str, list[str]], actual: dict[str, list[str]]
) -> None:
    assert len(expected) == len(actual) == len(paths)
    assert set(paths) == expected.keys() == actual.keys()

    # Grammar admission precedes the symbol table. Report its diagnostic
    # differences separately. A one-sided refusal always fails the comparison.
    def parse_refusals(rows: dict[str, list[str]]) -> set[str]:
        return {
            path
            for path, lines in rows.items()
            if lines and lines[0].startswith("PARSE\t")
        }

    parser = parse_refusals(expected)
    assert parser == parse_refusals(actual)
    wording = sum(expected[path] != actual[path] for path in parser)
    symbols = {
        path for path, rows in expected.items() if rows and rows[0].startswith("NONE")
    }
    admitted = len(paths) - len(parser) - len(symbols)
    print(
        f"scopes_dump: {len(paths)} sources, {admitted} admitted, {len(parser)} parser refusals ({wording} different messages), {len(symbols)} symbol refusals",
        file=sys.stderr,
    )
    errors = []
    checked = total = compiled = sites = emitted = unfused = rejected = 0
    blocks = symbols_checked = owners = declarations = frames = 0
    omitted: dict[str, int] = {}
    for path in paths:
        if path in parser:
            continue
        if path in symbols:
            assert expected[path] == actual[path], path
            continue
        assert actual[path] and actual[path][0].startswith("S\t"), path
        projection = [r for r in expected[path] if r.startswith(("B\t", "Y\t"))]
        measured = [r for r in actual[path] if r.startswith(("B\t", "Y\t"))]
        blocks += sum(r.startswith("B\t") for r in projection)
        symbols_checked += len(projection) - sum(
            r.startswith("B\t") for r in projection
        )
        if projection != measured:
            errors.append(
                (
                    path,
                    "blocks",
                    next(
                        ((a, b) for a, b in zip(projection, measured) if a != b),
                        (len(projection), len(measured)),
                    ),
                )
            )
        source_binders = {r for r in expected[path] if r.startswith("D\t")}
        projected_binders = {r for r in actual[path] if r.startswith("D\t")}
        if source_binders != projected_binders:
            errors.append(
                (path, "binders", sorted(source_binders ^ projected_binders)[:4])
            )
        declarations += len(source_binders)
        if expected[path][-1].startswith("COMPILE"):
            rejected += 1
            continue
        sites += int(expected[path][0].split()[1])
        positions = set()
        compiled += 1
        count, frame_errors = _compare_frames(expected[path], actual[path])
        frames += count
        if frame_errors:
            errors.append((path, "frames", len(frame_errors), frame_errors[:3]))
        bindings = {
            line.rsplit("\t", 1)[0]: line.rsplit("\t", 1)[1]
            for line in actual[path][1:]
            if line.startswith(("N\t", "C\t"))
        }
        for row in expected[path][1:]:
            if row.startswith(("B\t", "Y\t", "D\t", "F\t", "Z\t")):
                continue
            if row.startswith("X\t"):
                reason = row.rsplit("\t", 1)[1]
                omitted[reason] = omitted.get(reason, 0) + 1
                site = "N" + row[1:].rsplit("\t", 1)[0]
                if bindings.get(site) in {None, "UNRESOLVED"}:
                    errors.append((path, site, reason, bindings.get(site)))
                if reason == "unexplained":
                    errors.append((path, row))
                continue
            if row.startswith("C\t"):
                key, depth = row.rsplit("\t", 1)
                owners += 1
                if bindings.get(key) != depth:
                    errors.append((path, key, depth, bindings.get(key)))
                continue
            key, opcode = row.rsplit("\t", 1)
            total += 1
            unfused += key.startswith("U")
            key = "N" + key[1:]
            positions.add(key)
            if bindings.get(key) != opcode:
                errors.append((path, key, opcode, bindings.get(key)))
            else:
                checked += 1
        emitted += len(positions)
        assert len(positions) <= int(expected[path][0].split()[1]), path
        assert sum(k.startswith("N\t") for k in bindings) == int(
            actual[path][0].split()[1]
        ), path
    print(
        f"storage: {blocks} blocks, {frames} code objects, {symbols_checked} symbols, {owners} cell owners, {declarations} binding sites, {compiled}/{admitted} compiled, {emitted}/{sites} syntax sites emitted, {checked}/{total} opcodes ({unfused} with distinct lines)",
        file=sys.stderr,
    )
    print("No exact opcode span", omitted, file=sys.stderr)
    assert emitted + sum(omitted.values()) == sites
    assert compiled + rejected == admitted
    assert 0 < emitted <= total
    if errors:
        for path, *difference in errors[:12]:
            print(Path(path).name, difference, file=sys.stderr)
    assert checked == total and not errors, (len(errors), errors[:20])


@pytest.mark.slow
def test_rust_scope_storage_matches_cpython_symtable(
    target: TargetPythonVersion,
) -> None:
    programs = tuple(str(path) for path in (ROOT / "tests/differential").rglob("*.py"))
    assert programs
    corpus = sorted({*_corpus(target), *programs})
    expected = _by_file(
        _cpython(target, _SCOPES, "".join(f"{path}\n" for path in corpus))
    )
    actual = _by_file(
        _rust("scopes_dump", target.feature_version[1], corpus, package="molt-backend")
    )
    _compare_storage(corpus, expected, actual)
