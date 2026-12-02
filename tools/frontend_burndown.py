"""Count the tracked Python implementation in the compiler migration at a Git revision."""

from __future__ import annotations

import argparse
from collections import defaultdict
from dataclasses import asdict, dataclass
import json
from pathlib import Path
import sys
import tomllib


_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from tools.command_execution import CommandExecutor  # noqa: E402

_COMMANDS = CommandExecutor.for_file(__file__, stem="MOLT_DEV")
AREAS = ("src/molt",)


@dataclass
class Count:
    files: int = 0
    lines: int = 0
    generated_files: int = 0
    generated_lines: int = 0


def git(*args: str, stdin: bytes | None = None) -> bytes:
    result = _COMMANDS.run(
        ["git", *args], cwd=_REPO_ROOT, input=stdin, capture_output=True, check=True
    )
    if not isinstance(result.stdout, bytes):
        raise TypeError("Git census requires byte output")
    return result.stdout


def area(path: Path) -> str:
    package = path.parts[2]
    if len(path.parts) == 3:
        if path.name in {"type_facts.py", "source_callable_bodies.py"}:
            return path.name
        return "molt/other package files"
    if package == "frontend":
        return "frontend/" + (path.parts[3] if len(path.parts) > 4 else "package")
    if package == "cli" and path.name.startswith("frontend_"):
        return "cli/frontend_*"
    return "cli/other" if package == "cli" else package


def snapshot(revision: str) -> tuple[str, dict[str, Count]]:
    commit = (
        git("rev-parse", "--verify", "--end-of-options", f"{revision}^{{commit}}")
        .decode()
        .strip()
    )
    manifest = tomllib.loads(
        git("show", f"{commit}:tools/generator_manifest.toml").decode()
    )
    generated = {path for entry in manifest["generator"] for path in entry["outputs"]}
    empty_tree = git("hash-object", "-t", "tree", "--stdin", stdin=b"").decode().strip()
    records = git(
        "diff",
        "--numstat",
        "-z",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--text",
        empty_tree,
        commit,
        "--",
        *AREAS,
    )
    counts: dict[str, Count] = defaultdict(Count)
    for record in records.split(b"\0"):
        if not record:
            continue
        added, _, encoded = record.split(b"\t", 2)
        path = Path(encoded.decode())
        if path.suffix != ".py":
            continue
        count = counts[area(path)]
        if path.as_posix() in generated:
            count.generated_files += 1
            count.generated_lines += int(added)
        else:
            count.files += 1
            count.lines += int(added)
    return commit, dict(sorted(counts.items()))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("revision", nargs="?", default="HEAD")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    commit, rows = snapshot(args.revision)
    if args.json:
        print(
            json.dumps(
                {
                    "commit": commit,
                    "areas": {key: asdict(row) for key, row in rows.items()},
                },
                indent=2,
            )
        )
    else:
        print(f"Commit {commit}")
        print(
            f"{'Area':24} {'Files':>7} {'Lines':>9} {'Generated files':>16} {'Generated lines':>16}"
        )
        for key, row in rows.items():
            print(
                f"{key:24} {row.files:7,d} {row.lines:9,d} {row.generated_files:16,d} {row.generated_lines:16,d}"
            )


if __name__ == "__main__":
    main()
