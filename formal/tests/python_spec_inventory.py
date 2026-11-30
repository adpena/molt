#!/usr/bin/env python3
"""Project the existing compatibility inventory for Python-spec planning.

This is an inventory, not a coverage or conformance receipt.
"""

import argparse
import json
import sys
import tomllib
from collections import Counter, defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.gen_diff_lanes import _parse_coverage_lists  # noqa: E402
from tools.verified_subset import validate_manifest  # noqa: E402


def associate_observations(records, spec, lanes, repo_root):
    """Left join the contract records; labels never decide admission."""
    if spec.get("schema") != 1:
        raise ValueError("unsupported observation worklist schema")
    by_path = {row["path"]: row for row in records}
    seen_ids = set()
    seen_paths = set()
    counts = Counter()
    for fixture in spec["fixtures"]:
        path = fixture["path"]
        if path in seen_paths or path not in by_path or by_path[path]["role"] != "program":
            raise ValueError(f"invalid or duplicate observation fixture: {path}")
        seen_paths.add(path)
        record = by_path[path]
        current = fixture["sha256"] == record["source_sha256"]
        if not fixture["observations"]:
            raise ValueError(f"no observations for {path}")
        for observation in fixture["observations"]:
            identity = observation["id"]
            if not identity or identity in seen_ids:
                raise ValueError(f"invalid or duplicate observation ID: {identity}")
            seen_ids.add(identity)
            refs = [observation.get(key) for key in ("model", "checker")]
            if any(refs) != all(refs):
                raise ValueError(f"model and checker must be paired: {identity}")
            for ref in filter(None, refs):
                if (not ref.startswith("formal/") or ".." in Path(ref).parts
                        or not (repo_root / ref).is_file()):
                    raise ValueError(f"missing formal reference: {ref}")
            state = "fixture_changed" if not current else (
                "modeled_reference" if all(refs) else "open"
            )
            record.setdefault("observations", []).append({
                **observation,
                "expected_fixture_sha256": fixture["sha256"],
                "source_association": state,
                "proof_receipt": None,
                "cpython_receipts": [],
                "product_receipts": [],
            })
            counts[state] += 1
    for record in records:
        path = record["path"]
        record["coverage_index_lanes"] = sorted(k for k, paths in lanes.items() if path in paths)
        record.setdefault("observations", [])
    return {
        "observations_by_source_association": dict(counts),
        "unclassified_equivalence_programs": sum(
            row["role"] == "program" and row["scope"] == "cpython_equivalence"
            and not row["observations"]
            for row in records
        ),
        "not_indexed_equivalence_programs": sum(
            row["role"] == "program" and row["scope"] == "cpython_equivalence"
            and not row["coverage_index_lanes"]
            for row in records
        ),
    }


def project() -> dict:
    validation = validate_manifest(repo_root=ROOT)
    coordinates = []
    coordinates_by_path = defaultdict(list)
    expected_failures_by_path = defaultdict(list)
    for cell, projection in zip(validation.coordinates, validation.projections, strict=True):
        coordinates.append({"id": cell.id, "target": cell.as_record(), **projection.closure_record()})
        for fixture in projection.applicable:
            coordinates_by_path[fixture.path].append(cell.id)
            if fixture.expect_molt_fail:
                expected_failures_by_path[fixture.path].append(cell.id)

    suites_by_path = defaultdict(list)
    for suite, members in zip(validation.policy.suites, validation.inventory.suite_members, strict=True):
        for path in members:
            suites_by_path[path].append(suite.path)

    records = []
    roles = Counter()
    scopes = Counter()
    equivalence_programs = 0
    for source in validation.inventory.sources:
        path = source.path
        role = source.metadata.source_role
        scope = source.metadata.verification_scope
        roles[role] += 1
        scopes[scope] += 1
        if role == "program" and scope == "cpython_equivalence":
            equivalence_programs += 1
        records.append({
            "path": path,
            "source_sha256": source.source_sha256,
            "role": role,
            "scope": scope,
            "suites": sorted(suites_by_path[path]),
            "applicable_coordinates": sorted(coordinates_by_path[path]),
            "expected_failure_coordinates": sorted(expected_failures_by_path[path]),
        })
    core, stdlib, pyperformance = _parse_coverage_lists()
    with (ROOT / "formal/python_spec_observations.toml").open("rb") as handle:
        spec = tomllib.load(handle)
    coverage = associate_observations(records, spec, {
        "core": core, "stdlib": stdlib, "pyperformance": pyperformance,
    }, ROOT)
    validation.verify_unchanged()
    return {
        "schema": "molt.python-spec.inventory.v2",
        "evidence": "inventory_only",
        "required_build_profiles": sorted(validation.policy.build_profiles),
        "summary": {
            "source_files": len(records),
            "cpython_equivalence_programs": equivalence_programs,
            "sources_applicable_somewhere": len(coordinates_by_path),
            "coordinate_count": len(coordinates),
            "roles": dict(roles),
            "scopes": dict(scopes),
            **coverage,
        },
        "coordinates": coordinates,
        "sources": sorted(records, key=lambda row: row["path"]),
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", action="store_true", help="include all exact sources and coordinates")
    args = parser.parse_args()
    inventory = project()
    print(json.dumps(inventory if args.json else inventory["summary"], sort_keys=True))


if __name__ == "__main__":
    main()
