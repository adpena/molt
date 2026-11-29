#!/usr/bin/env python3
"""Smoke the independently built discovery receipt CLI."""

import json
import subprocess
import sys
import tempfile
from pathlib import Path


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit("usage: check_discovery_receipt_cli.py /path/to/discovery_receipt")
    checker = Path(sys.argv[1]).resolve(strict=True)
    graph = {"version": 1, "roots": [0], "edges": [[0, 1], [1, 0], [1, 2]]}
    rows = [{"node": 0, "parent": None}, {"node": 1, "parent": 0}, {"node": 2, "parent": 1}]
    cases = [
        ("reachable cycle", graph, rows, 0),
        (
            "alternate support",
            dict(graph, roots=[1]),
            [{"node": 1, "parent": None}, {"node": 0, "parent": 1}, rows[2]],
            0,
        ),
        ("empty result after last root cut", dict(graph, roots=[]), [], 0),
        ("stale receipt after last root cut", dict(graph, roots=[]), rows, 1),
        (
            "self-supporting cycle",
            dict(graph, roots=[]),
            [{"node": 0, "parent": 1}, {"node": 1, "parent": 0}],
            1,
        ),
        ("missing root", graph, [], 1),
        ("missing outgoing closure", graph, rows[:2], 1),
        ("duplicate module row", graph, [*rows, rows[0]], 1),
        ("invented edge", graph, [rows[0], {"node": 2, "parent": 0}], 1),
        ("missing parent field", graph, [{"node": 0}, *rows[1:]], 2),
        ("unknown graph version", dict(graph, version=2), rows, 2),
    ]
    with tempfile.TemporaryDirectory(prefix="molt-discovery-receipt-") as tmp:
        graph_path = Path(tmp) / "graph.json"
        receipt_path = Path(tmp) / "receipt.json"
        for name, candidate_graph, cert, status in cases:
            graph_path.write_text(json.dumps(candidate_graph), encoding="utf-8")
            receipt_path.write_text(json.dumps({"version": 1, "rows": cert}), encoding="utf-8")
            result = subprocess.run(
                [str(checker), str(graph_path), str(receipt_path)],
                capture_output=True,
                text=True,
                timeout=10,
                check=False,
            )
            if result.returncode != status:
                raise AssertionError((name, status, result.returncode, result.stderr, result.stdout))
            print(f"PASS {name}: {status}")


if __name__ == "__main__":
    main()
