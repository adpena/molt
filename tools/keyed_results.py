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
import re
import sys
from collections.abc import Iterable, Mapping
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from molt.cli.output import read_json_payload  # noqa: E402
from molt.file_publication import atomic_write_bytes  # noqa: E402
from tools.compat import diff_results  # noqa: E402

# Fields a backend row already carries; the key binds them. ``file`` is the
# program's root-relative path, so the key names the program by content and path.
CELL_FIELDS = (
    "file",
    "backend",
    "compiler_target_python",
    "build_profile",
    "stdlib_profile",
)
DIGEST_FIELDS = (
    "program_sha256",
    "late_tir_digest",
    "runtime_sha256",
    "link_fingerprint_sha256",
)
IDENTITY_FIELDS = (*DIGEST_FIELDS, "host_class")
PASS = "pass"


def host_class() -> str:
    """The digest still holds the program's absolute path, so a key is valid
    only on the host class that wrote it. Every code object carries a path.
    Relocation must preserve the reported path under spec 0025 section 2.3."""
    return f"{platform.system().lower()}-{platform.machine().lower()}"


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def build_identity(build_stdout: str | None, program: Path) -> dict[str, str] | None:
    """The identity of one ``molt build --json`` of ``program``, or None when
    the build omitted a required input (the row stays unkeyed)."""
    try:
        observed = read_json_payload(build_stdout or "")["data"]["observed_toolchain"]
        digest = observed["emission_origin"]["late_tir"]["digest"]
        runtime = observed["runtime"]["identity"]["sha256"]
        link = observed["link_fingerprint_sha256"]
        source = program.read_bytes()
    except (ValueError, KeyError, TypeError, OSError):
        return None
    if not all(isinstance(value, str) for value in (digest, runtime, link)):
        return None
    return {
        "program_sha256": _sha256(source),
        "late_tir_digest": str(digest),
        "runtime_sha256": str(runtime),
        "link_fingerprint_sha256": link,
        "host_class": host_class(),
    }


def row_key(row: Mapping[str, object]) -> str | None:
    """The key of a backend row: its build identity and its cell."""
    if any(
        not isinstance(value := row.get(name), str)
        or re.fullmatch(r"[a-f0-9]{64}", value) is None
        for name in DIGEST_FIELDS
    ) or not isinstance(row.get("host_class"), str):
        return None
    material = {name: row.get(name) for name in (*IDENTITY_FIELDS, *CELL_FIELDS)}
    return _sha256(json.dumps(material, sort_keys=True).encode())


def load(path: Path) -> dict[str, dict]:
    """Keyed backend rows of one results file; a later row for a key wins."""
    return _keyed(path, diff_results.load_rows(path))


def _keyed(path: Path, records: Iterable[Mapping]) -> dict[str, dict]:
    rows: dict[str, dict] = {}
    for row in records:
        if row.get("record_type") == "backend" and isinstance(row.get("key"), str):
            if row_key(row) != row["key"]:
                raise ValueError(
                    f"{path}: key disagrees with inputs for {row.get('file')}"
                )
            rows[row["key"]] = dict(row)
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


class LostPass(ValueError):
    """A complete corpus proved a regression against a passing program."""


def native_results(
    source: Path, programs: set[str], *, require_passes: bool = False
) -> dict[str, dict]:
    """Require exactly the selected programs, including explicit skips."""
    records = diff_results.load_rows(source)
    outcomes = diff_results.outcomes(records)
    if not programs or set(outcomes) != programs:
        raise ValueError(
            f"{source}: incomplete differential corpus "
            f"({len(programs - outcomes.keys())} missing, "
            f"{len(outcomes.keys() - programs)} unexpected)"
        )
    if require_passes:
        missing = sorted(
            name for name, result in outcomes.items() if result.status != "passed"
        )
        if missing:
            raise ValueError(f"{source}: differential programs did not pass: {missing}")
    current = _keyed(source, records)
    backend = [row for row in records if row["record_type"] == "backend"]
    observed = {row["file"] for row in backend}
    if (
        any(item.status in ("errors", "not_run") for item in outcomes.values())
        or len(backend) != len(observed)
        or len(records) - len(backend) != len(programs)
        or any(
            row.get("backend") != "native"
            or row.get("raw_status") not in ("pass", "fail")
            or (
                not isinstance(row.get("key"), str)
                # A matching compile rejection never reached the linker.
                and (
                    row.get("build_failed") is not True
                    or row["raw_status"] != PASS
                    or row.get("expect_molt_fail")
                )
            )
            for row in backend
        )
        or observed
        != {name for name, item in outcomes.items() if item.status != "skipped"}
    ):
        raise ValueError(f"{source}: invalid native differential results")
    return current


def publish_base(
    source: Path, destination: Path, *, commit: str, programs: set[str]
) -> dict[str, int]:
    """The post-submit lease serializes replacement of the live corpus.

    Retain one witness per program and cell. A later compiler may replace
    a passing witness only with another pass. Retirement of a program ends
    its obligation. A partial run cannot retire anything.
    """
    current = native_results(source, programs)
    if not current:
        raise ValueError(f"{source}: no keyed native differential results")
    prior = load(destination) if destination.exists() else {}
    failures = regressions(prior, current)
    passing = {row["file"] for row in prior.values() if row["raw_status"] == PASS}
    now = {row["file"] for row in current.values() if row["raw_status"] == PASS}
    lost = (passing & programs) - now
    if failures or lost:
        raise LostPass(f"{source}: lost differential passes {sorted(lost)} {failures}")
    atomic_write_bytes(
        destination,
        b"".join(
            (json.dumps(dict(row, base_commit=commit), sort_keys=True) + "\n").encode()
            for row in current.values()
        ),
    )
    return summary(current.values())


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
