#!/usr/bin/env python3
"""Compare fixture receipts with live CPython import evidence, not Molt's graph."""

import hashlib
import json
import subprocess
import sys
import tempfile
from pathlib import Path

# This child only executes fixture files constructed by this test. In particular,
# do not apply it to user packages or treat import tracing as static discovery.
ORACLE = """
import builtins
import json
import runpy
import sys
from pathlib import Path

snapshot, entry = map(Path, sys.argv[1:3])
sys.path[:0] = [str(snapshot / part) for part in ('early', 'late')]
real_import = builtins.__import__
edges = set()
misses = set()

def traced(name, globals=None, locals=None, fromlist=(), level=0):
    caller = (globals or {}).get('__file__')
    if caller and Path(caller).is_relative_to(snapshot):
        parent = Path(caller).relative_to(snapshot).as_posix()
        try:
            result = real_import(name, globals, locals, fromlist, level)
        except ModuleNotFoundError as exc:
            if exc.name != name:
                raise
            misses.add((parent, name))
            raise
        finally:
            parts = name.split('.')
            for i in range(1, len(parts) + 1):
                module = sys.modules.get('.'.join(parts[:i]))
                spec = None if module is None else module.__spec__
                path = None if spec is None else spec.origin
                if path is not None and Path(path).is_relative_to(snapshot):
                    edges.add((parent, Path(path).relative_to(snapshot).as_posix()))
        return result
    return real_import(name, globals, locals, fromlist, level)

builtins.__import__ = traced
try:
    runpy.run_path(str(entry))
finally:
    builtins.__import__ = real_import
print(json.dumps({'edges': sorted(edges), 'misses': sorted(misses)}))
"""


def run(args, **kwargs):
    return subprocess.run(args, capture_output=True, text=True, timeout=10, **kwargs)


def manifest(root):
    files = [(p.relative_to(root).as_posix(), hashlib.sha256(p.read_bytes()).hexdigest())
             for p in sorted(root.rglob("*.py"))]
    return hashlib.sha256(json.dumps(files).encode()).hexdigest()


def main():
    if len(sys.argv) != 2:
        raise SystemExit("usage: check_discovery_receipt_cpython.py /path/to/discovery_receipt")
    checker = Path(sys.argv[1]).resolve(strict=True)
    print(f"Oracle: {sys.implementation.name} {sys.version.split()[0]}")
    if sys.implementation.name != "cpython":
        raise SystemExit("this oracle requires CPython")
    with tempfile.TemporaryDirectory(prefix="molt-cpython-oracle-") as tmp:
        work = Path(tmp)
        root = work / "source"
        for path in ("early/pkg", "late/pkg"):
            (root / path).mkdir(parents=True)
        sources = {
            "early/a.py": "import b\n",
            "early/b.py": "import a\n",
            "early/pkg/child.py": "",
        }
        for name, body in sources.items():
            (root / name).write_text(body, encoding="utf-8")
        entry = root / "entry.py"
        pkg_init = root / "late/pkg/__init__.py"
        graph = work / "graph.json"
        receipt = work / "receipt.json"
        ids = {name: i for i, name in enumerate(("entry.py", "early/a.py", "early/b.py",
                                                "early/pkg/child.py", "late/pkg/__init__.py",
                                                "late/pkg/child.py"), start=1)}
        pkg_import = "try:\n    import pkg.child\nexcept ModuleNotFoundError:\n    pass\n"

        def check(label, imports, expected_edges, expected_misses, good, stale=None):
            entry.write_text(imports, encoding="utf-8")
            fingerprint = manifest(root)
            actual = run([sys.executable, "-I", "-B", "-c", ORACLE, root, entry], check=True)
            evidence = json.loads(actual.stdout)
            assert fingerprint == manifest(root), "fixture changed during the oracle"
            assert evidence["edges"] == sorted(expected_edges), (label, evidence)
            assert evidence["misses"] == sorted(expected_misses), (label, evidence)
            graph.write_text(json.dumps({
                "version": 1,
                "roots": [ids["entry.py"]],
                "edges": [(ids[u], ids[v]) for u, v in evidence["edges"]],
            }), encoding="utf-8")

            def verify(rows, expected):
                receipt.write_text(json.dumps({
                    "version": 1,
                    "rows": [{"node": ids[n], "parent": None if p is None else ids[p]}
                             for n, p in rows],
                }), encoding="utf-8")
                result = run([checker, graph, receipt])
                assert result.returncode == expected, (label, result.stderr, result.stdout)

            verify(good, 0)
            if stale is not None:
                verify(stale, 1)
            print(f"PASS {label} source={fingerprint}")

        base = [("entry.py", None)]
        cycle = [("early/a.py", "entry.py"), ("early/b.py", "early/a.py")]
        reciprocal = [["early/a.py", "early/b.py"], ["early/b.py", "early/a.py"]]
        check("cycle with two entry imports", "import a\nimport b\n",
              [*reciprocal, ["entry.py", "early/a.py"], ["entry.py", "early/b.py"]],
              [], base + cycle)
        check("cycle with alternate support", "import a\n",
              [*reciprocal, ["entry.py", "early/a.py"]], [], base + cycle)
        check("cycle loses its last entry import", "", [], [], base, base + cycle)

        child = base + [("early/pkg/child.py", "entry.py")]
        pkg_edge = [["entry.py", "early/pkg/child.py"]]
        check("namespace child found", pkg_import, pkg_edge, [], child)
        pkg_init.touch()
        check(
            "later regular package shadows an unchanged child",
            pkg_import,
            [["entry.py", "late/pkg/__init__.py"]],
            [["entry.py", "pkg.child"]],
            base + [("late/pkg/__init__.py", "entry.py")],
            child,
        )
        pkg_init.unlink()
        check("removal invalidates cached miss", pkg_import, pkg_edge, [], child, base)

        (root / "late/pkg/child.py").touch()
        check("namespace prefers earlier matching child", pkg_import, pkg_edge, [], child)
        pkg_init.touch()
        check(
            "child remains present but changes identity",
            pkg_import,
            [["entry.py", "late/pkg/__init__.py"], ["entry.py", "late/pkg/child.py"]],
            [],
            base + [("late/pkg/__init__.py", "entry.py"), ("late/pkg/child.py", "entry.py")],
            child,
        )


if __name__ == "__main__":
    main()
