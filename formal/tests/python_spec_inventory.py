#!/usr/bin/env python3
"""Project the existing compatibility inventory for Python-spec planning.

This is an inventory, not a coverage or conformance receipt.
"""

import argparse
import json
import sys
from collections import Counter, defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.verified_subset import validate_manifest  # noqa: E402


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
    validation.verify_unchanged()
    return {
        "schema": "molt.python-spec.inventory.v1",
        "evidence": "inventory_only",
        "required_build_profiles": sorted(validation.policy.build_profiles),
        "summary": {
            "source_files": len(records),
            "cpython_equivalence_programs": equivalence_programs,
            "sources_applicable_somewhere": len(coordinates_by_path),
            "coordinate_count": len(coordinates),
            "roles": dict(roles),
            "scopes": dict(scopes),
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
