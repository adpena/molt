"""Keyed program results: one format, one writer, one reader.

The writer is the differential harness: each backend row it appends to
``MOLT_DIFF_RESULTS_JSONL`` carries the build identity of the program it ran
(``build_identity``) and the row key (``row_key``). The reader is the landing
check (``regressions``) and the must-pass count (``summary``).
docs/design/foundation/25_op_kind_registry.md, "Keyed results", owns the key.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import platform
import sys
from collections.abc import Iterable, Mapping
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from molt.cli.output import read_json_payload  # noqa: E402

# Fields a backend row already carries; the key binds them. ``file`` is the
# program's root-relative path, so the key names the program by content and path.
CELL_FIELDS = (
    "file",
    "backend",
    "compiler_target_python",
    "build_profile",
    "stdlib_profile",
)
IDENTITY_FIELDS = (
    "program_sha256",
    "late_tir_digest",
    "runtime_sha256",
    "link_sha256",
    "host_class",
)
PASS = "pass"


def host_class() -> str:
    """The digest still holds the program's absolute path, so a key is valid
    only on the host class that wrote it. When the digest carries the
    root-relative path and an observes-path bit, replace this field with the
    program root, present only when that bit is set."""
    return f"{platform.system().lower()}-{platform.machine().lower()}"


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def build_identity(build_stdout: str | None, program: Path) -> dict[str, str] | None:
    """The identity of one ``molt build --json`` of ``program``, or None when
    the build reported no late-TIR facts (the row stays unkeyed)."""
    try:
        observed = read_json_payload(build_stdout or "")["data"]["observed_toolchain"]
        digest = observed["emission_origin"]["late_tir"]["digest"]
        runtime = observed["runtime"]["identity"]["sha256"]
        link = observed.get("link_input_observation")
        source = program.read_bytes()
    except (ValueError, KeyError, TypeError, OSError):
        return None
    return {
        "program_sha256": _sha256(source),
        "late_tir_digest": str(digest),
        "runtime_sha256": str(runtime),
        "link_sha256": _sha256(json.dumps(link, sort_keys=True).encode()),
        "host_class": host_class(),
    }


def row_key(row: Mapping[str, object]) -> str | None:
    """The key of a backend row: its build identity and its cell."""
    if any(not isinstance(row.get(name), str) for name in IDENTITY_FIELDS):
        return None
    material = {name: row.get(name) for name in (*IDENTITY_FIELDS, *CELL_FIELDS)}
    return _sha256(json.dumps(material, sort_keys=True).encode())


def load(path: Path) -> dict[str, dict]:
    """Keyed backend rows of one results file; a later row for a key wins."""
    rows: dict[str, dict] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        row = json.loads(line)
        if row.get("record_type") == "backend" and isinstance(row.get("key"), str):
            rows[row["key"]] = row
    return rows


def regressions(
    base: Mapping[str, Mapping], candidate: Mapping[str, Mapping]
) -> list[str]:
    """The landing rule: no key that passes on base may fail on the candidate,
    and an expected-failure pin holds only for a program that fails on base."""
    found = [
        f"{row['file']} [{row['backend']}]: passes on base, {row['raw_status']} here"
        for key, row in candidate.items()
        if row["raw_status"] != PASS and base.get(key, {}).get("raw_status") == PASS
    ]
    base_passing = {
        (row["file"], row["backend"])
        for row in base.values()
        if row["raw_status"] == PASS
    }
    found += [
        f"{row['file']} [{row['backend']}]: expected to fail, but it passes on base"
        for row in candidate.values()
        if row.get("expect_molt_fail") and (row["file"], row["backend"]) in base_passing
    ]
    return sorted(found)


def summary(rows: Iterable[Mapping]) -> dict[str, int]:
    rows = list(rows)
    passing = sum(row["raw_status"] == PASS for row in rows)
    return {"keys": len(rows), "must_pass": passing, "failing": len(rows) - passing}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("results", type=Path, help="the candidate's results file")
    parser.add_argument("--base", type=Path, help="the base's results file")
    args = parser.parse_args(argv)
    candidate = load(args.results)
    print(json.dumps(summary(candidate.values()), sort_keys=True))
    if args.base is None:
        return 0
    found = regressions(load(args.base), candidate)
    for line in found:
        print(line)
    return 1 if found else 0


if __name__ == "__main__":
    raise SystemExit(main())
