"""Generate review leads from the verified-subset inventory; never grant coverage."""
import argparse
import ast
import builtins
from collections import Counter, defaultdict
from hashlib import sha256
import json
from pathlib import Path
import sys

from python_spec_inventory import ROOT, project

SCHEMA = "molt.python-spec.triage.v1"
BUILTIN_CALL_NAMES = frozenset(
    name for name, value in vars(builtins).items()
    if not name.startswith("_") and callable(value)
)
NODES = {
    ast.AsyncFor: "async-for", ast.AsyncFunctionDef: "async-function",
    ast.AsyncWith: "async-with", ast.Await: "await", ast.ClassDef: "class",
    ast.Delete: "delete", ast.DictComp: "dict-comprehension",
    ast.FormattedValue: "formatted-value", ast.GeneratorExp: "generator-expression",
    ast.Global: "global-declaration", ast.Lambda: "lambda", ast.ListComp: "list-comprehension",
    ast.NamedExpr: "named-expression", ast.Nonlocal: "nonlocal-declaration",
    ast.Raise: "raise", ast.SetComp: "set-comprehension", ast.Slice: "slice",
    ast.Try: "try", ast.TryStar: "except-star", ast.With: "with",
    ast.Yield: "yield", ast.YieldFrom: "yield-from",
}
MATCH_NODES = {
    ast.MatchAs: "capture-or-as", ast.MatchClass: "class", ast.MatchMapping: "mapping",
    ast.MatchOr: "or", ast.MatchSequence: "sequence", ast.MatchSingleton: "singleton",
    ast.MatchStar: "star", ast.MatchValue: "value",
}


def clues(tree: ast.AST) -> dict[str, list[int]]:
    found: dict[str, set[int]] = defaultdict(set)

    def mark(node: ast.AST, name: str) -> None:
        found[name].add(node.lineno)

    for node in ast.walk(tree):
        if hint := NODES.get(type(node)):
            mark(node, f"syntax:{hint}")
        if pattern := MATCH_NODES.get(type(node)):
            mark(node, f"pattern:{pattern}")
        if isinstance(node, ast.Try | ast.TryStar) and node.finalbody:
            mark(node, "syntax:finally")
        if isinstance(node, ast.Subscript):
            mark(node, "syntax:subscript-" + type(node.ctx).__name__.lower())
        if isinstance(node, ast.Attribute) and isinstance(node.ctx, ast.Store | ast.Del):
            mark(node, "syntax:attribute-" + type(node.ctx).__name__.lower())
        if isinstance(node, ast.BinOp | ast.BoolOp | ast.UnaryOp | ast.AugAssign):
            mark(node, f"operator:{type(node).__name__}:{type(node.op).__name__}")
        if isinstance(node, ast.Compare):
            for op in node.ops:
                mark(node, f"operator:Compare:{type(op).__name__}")
            if len(node.ops) > 1:
                mark(node, "syntax:comparison-chain")
        if isinstance(node, ast.ClassDef) and node.keywords:
            mark(node, "syntax:class-keyword")
        if isinstance(node, ast.Import):
            for alias in node.names:
                mark(node, f"import-spelling:{alias.name.split('.')[0]}")
        if isinstance(node, ast.ImportFrom):
            top = (node.module or "").split(".")[0]
            mark(node, "syntax:relative-import" if node.level else "syntax:from-import")
            if top and not node.level:
                mark(node, f"import-spelling:{top}")
        if isinstance(node, ast.Call):
            if isinstance(node.func, ast.Name) and node.func.id in BUILTIN_CALL_NAMES:
                # The syntax cannot establish that the name resolves to this builtin.
                mark(node, f"builtin-name-spelling:{node.func.id}")
            if any(isinstance(arg, ast.Starred) for arg in node.args):
                mark(node, "syntax:call-star")
            if any(k.arg is None for k in node.keywords):
                mark(node, "syntax:call-double-star")
        if isinstance(node, ast.FunctionDef | ast.AsyncFunctionDef):
            name = node.name
            if name.startswith("__") and name.endswith("__"):
                mark(node, f"protocol-spelling:{name}")
    return {name: sorted(lines) for name, lines in sorted(found.items())}


def triage(inventory: dict, root: Path) -> dict:
    if inventory.get("schema") != "molt.python-spec.inventory.v2":
        raise ValueError("expected the verified-subset inventory, schema v2")
    report = []
    by_clue = defaultdict(Counter)
    statuses = Counter()
    seen_paths = set()
    for source in inventory["sources"]:
        if source["role"] != "program" or source["scope"] != "cpython_equivalence":
            continue
        name = source["path"]
        path = Path(name)
        if path.is_absolute() or ".." in path.parts or name in seen_paths:
            raise ValueError(f"invalid or duplicate program path: {name}")
        seen_paths.add(name)
        raw = (root / path).read_bytes()
        source_hash = sha256(raw).hexdigest()
        if source_hash != source["source_sha256"]:
            raise ValueError(f"source changed since inventory projection: {name}")
        known = bool(source["observations"])
        record = {"path": name, "source_sha256": source_hash,
                  "has_curated_observation": known, "clues": {}}
        try:
            tree = ast.parse(raw, filename=name)
        except (SyntaxError, UnicodeError) as exc:
            record.update(status="parse_gap", error_type=type(exc).__name__,
                          error_line=getattr(exc, "lineno", None))
        else:
            matches = clues(tree)
            record.update(status="has_clue" if matches else "no_clue", clues=matches)
            for clue in matches:
                by_clue[clue]["with_curated_observation" if known else "without_curated_observation"] += 1
        statuses[record["status"]] += 1
        report.append(record)
    if len(report) != inventory["summary"]["cpython_equivalence_programs"]:
        raise ValueError("triage did not retain the exact equivalent program population")
    return {"schema": SCHEMA, "evidence": "heuristic_triage_only",
            "parser": ".".join(map(str, sys.version_info[:3])),
            "summary": {"programs": len(report), "status": dict(sorted(statuses.items())),
                        "distinct_clues": len(by_clue)},
            "clue_index": {k: dict(sorted(n.items())) for k, n in sorted(by_clue.items())},
            "programs": report}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", action="store_true", help="include path, hash, and line leads")
    arg = parser.parse_args()
    report = triage(project(), ROOT)
    if not arg.json:
        del report["programs"]
    print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    main()
