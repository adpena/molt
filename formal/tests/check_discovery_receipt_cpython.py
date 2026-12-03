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
sys.path[:0] = [str(snapshot / part) for part in sys.argv[3:]]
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

        def check(
            label, imports, expected_edges, expected_misses, good, stale=None,
            *, search_roots=("early", "late"), dropped_edge=None,
        ):
            entry.write_text(imports, encoding="utf-8")
            fingerprint = manifest(root)
            request = hashlib.sha256(json.dumps({
                "version": 1,
                "entry": entry.relative_to(root).as_posix(),
                "source": fingerprint,
                "search_roots": search_roots,
            }, sort_keys=True).encode()).hexdigest()
            actual = run(
                [sys.executable, "-I", "-B", "-c", ORACLE, root, entry, *search_roots],
                check=True,
            )
            evidence = json.loads(actual.stdout)
            assert fingerprint == manifest(root), "fixture changed during the oracle"
            assert evidence["edges"] == sorted(expected_edges), (label, evidence)
            assert evidence["misses"] == sorted(expected_misses), (label, evidence)
            def write_graph(edges):
                graph.write_text(json.dumps({
                    "version": 1,
                    "roots": [ids["entry.py"]],
                    "edges": [(ids[u], ids[v]) for u, v in edges],
                }), encoding="utf-8")

            observed_edges = {tuple(edge) for edge in evidence["edges"]}
            write_graph(sorted(observed_edges))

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
            if dropped_edge is not None:
                producer_edges = observed_edges - {dropped_edge}
                write_graph(sorted(producer_edges))
                # Both graphs have the same rooted result. Only comparison
                # of the observed edges can catch this producer omission.
                verify(good, 0)
                assert observed_edges - producer_edges == {dropped_edge}
                assert not producer_edges - observed_edges
                print(f"PASS {label}: independent edge comparison rejects {dropped_edge}")
            print(f"PASS {label} source={fingerprint} request={request}")
            return fingerprint, request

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

        # Change configuration only: same paths and source bytes on both runs.
        pkg_init.unlink()
        ordered_sources = {
            "early/pkg/plugin.py": "import left_dep\n",
            "late/pkg/plugin.py": "import right_dep\n",
            "early/left_dep.py": "",
            "late/right_dep.py": "",
        }
        for name, body in ordered_sources.items():
            (root / name).write_text(body, encoding="utf-8")
            ids[name] = len(ids) + 1
        early = [("early/pkg/plugin.py", "entry.py"), ("early/left_dep.py", "early/pkg/plugin.py")]
        late = [("late/pkg/plugin.py", "entry.py"), ("late/right_dep.py", "late/pkg/plugin.py")]
        early_source, early_request = check(
            "early namespace root first", "import pkg.plugin\n",
            [[p, n] for n, p in early], [], base + early, base + late,
        )
        late_source, late_request = check(
            "later namespace root first", "import pkg.plugin\n",
            [[p, n] for n, p in late], [], base + late, base + early,
            search_roots=("late", "early"),
        )
        assert early_source == late_source and early_request != late_request

        # Regular package contenders select an initialization path instead
        # of merging namespace portions. Keep both packages and their
        # branch-specific imports in the same frozen source manifest.
        regular_sources = {
            "early/molt_order_probe/__init__.py": "import molt_order_left\n",
            "late/molt_order_probe/__init__.py": "import molt_order_right\n",
            "early/molt_order_left.py": "",
            "late/molt_order_right.py": "",
        }
        for name, body in regular_sources.items():
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(body, encoding="utf-8")
            ids[name] = len(ids) + 1
        early_regular = [
            ("early/molt_order_probe/__init__.py", "entry.py"),
            ("early/molt_order_left.py", "early/molt_order_probe/__init__.py"),
        ]
        late_regular = [
            ("late/molt_order_probe/__init__.py", "entry.py"),
            ("late/molt_order_right.py", "late/molt_order_probe/__init__.py"),
        ]
        regular_import = "import molt_order_probe\n"
        early_source, early_request = check(
            "early regular package root first", regular_import,
            [[parent, node] for node, parent in early_regular], [],
            base + early_regular, base + late_regular,
        )
        late_source, late_request = check(
            "late regular package root first", regular_import,
            [[parent, node] for node, parent in late_regular], [],
            base + late_regular, base + early_regular, search_roots=("late", "early"),
        )
        assert early_source == late_source and early_request != late_request
        assert check(
            "regular package root order restores first result", regular_import,
            [[parent, node] for node, parent in early_regular], [],
            base + early_regular, base + late_regular,
        ) == (early_source, early_request)

        # Same source, same module set, same receipt; one lost dependency.
        ids["early/c.py"] = len(ids) + 1
        (root / "early/a.py").write_text("import c\n", encoding="utf-8")
        (root / "early/b.py").write_text("import c\n", encoding="utf-8")
        (root / "early/c.py").touch()
        diamond = [
            ["entry.py", "early/a.py"], ["entry.py", "early/b.py"],
            ["early/a.py", "early/c.py"], ["early/b.py", "early/c.py"],
        ]
        check(
            "diamond with one missing producer edge", "import a\nimport b\n", diamond,
            [], base + [("early/a.py", "entry.py"), ("early/b.py", "entry.py"),
                        ("early/c.py", "early/b.py")],
            dropped_edge=("early/a.py", "early/c.py"),
        )


if __name__ == "__main__":
    main()
