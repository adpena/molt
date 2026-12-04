#!/usr/bin/env python3
"""Project the existing compatibility inventory for Python-spec planning.

This is an inventory, not a coverage or conformance receipt.
"""

import argparse
from hashlib import sha256
import json
import re
import sys
import tomllib
from collections import Counter, defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from conformance_evidence import reference_source_root  # noqa: E402
from tools.gen_diff_lanes import _parse_coverage_lists  # noqa: E402
from tools.verified_subset import validate_manifest  # noqa: E402


_SHA256 = re.compile(r"[0-9a-f]{64}").fullmatch


def read_reference_passes(directory, repo_root):
    """Check record and source identities, not authenticity or product parity."""
    root = repo_root.resolve()
    if not directory.is_dir():
        raise ValueError("reference comparison directory is not readable")
    for path in sorted(directory.glob("reference-pass-*.json")):
        if path.stat().st_size > 65536:
            raise ValueError("oversized reference comparison receipt")
        encoded = path.read_bytes().removesuffix(b"\n")
        digest = sha256(encoded).hexdigest()
        if path.name != f"reference-pass-{digest}.json":
            raise ValueError(f"reference receipt digest mismatch: {path.name}")
        record = json.loads(encoded)
        if (
            not isinstance(record, dict)
            or record.get("schema") != "molt.conformance.reference-pass.v1"
            or record.get("boundary") != "lean_spec"
            or not isinstance(record.get("operation"), str) or not record["operation"]
            or not re.fullmatch(r"3\.(12|13|14|15)\.[0-9]+", str(record.get("version")))
            or type(record.get("case_count")) is not int or record["case_count"] < 1
            or any(not isinstance(record.get(k), str) or not _SHA256(record[k]) for k in (
                "model_executable_sha256", "oracle_executable_sha256", "inputs_sha256",
                "output_sha256",
            ))
            or not isinstance(record.get("sources"), dict) or not record["sources"]
        ):
            raise ValueError(f"invalid reference comparison receipt: {path.name}")
        if "executed_fixture" in record:
            fixture = record["executed_fixture"]
            if (not isinstance(fixture, str)
                    or reference_source_root(fixture) != Path("tests/differential")
                    or fixture not in record["sources"]):
                raise ValueError("invalid executed fixture in reference comparison receipt")
        if "fixture_observation_id" in record and (
            "executed_fixture" not in record
            or type(record["fixture_observation_id"]) is not str
            or not re.fullmatch(r"[a-z0-9][a-z0-9_.-]{0,127}", record["fixture_observation_id"])
        ):
            raise ValueError(f"invalid fixture observation projection: {path.name}")
        current = True
        for name, source_digest in record["sources"].items():
            source = root / name
            allowed_root = reference_source_root(name)
            if (
                allowed_root is None
                or not source.resolve().is_relative_to(root / allowed_root)
                or not isinstance(source_digest, str) or not _SHA256(source_digest)
            ):
                raise ValueError(f"invalid reference comparison source: {name}")
            if not source.is_file() or sha256(source.read_bytes()).hexdigest() != source_digest:
                current = False
        yield {**record, "receipt_sha256": digest, "current_sources": current}


def associate_observations(records, spec, lanes, repo_root, reference_passes=()):
    """Left join the contract records; labels never decide admission."""
    if spec.get("schema") != 1:
        raise ValueError("unsupported observation worklist schema")
    by_path = {row["path"]: row for row in records}
    seen_ids = set()
    seen_paths = set()
    counts = Counter()
    reference_by_operation = defaultdict(list)
    for evidence in reference_passes:
        if evidence["current_sources"]:
            reference_by_operation[evidence["operation"]].append(evidence)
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
            projection_required = observation.get("reference_projection", False)
            if type(projection_required) is not bool:
                raise ValueError(f"invalid projection declaration: {identity}")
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
            references = []
            if state == "modeled_reference" and (operation := observation.get("reference_operation")):
                for evidence in reference_by_operation[operation]:
                    sources = evidence["sources"]
                    if not all(ref in sources for ref in refs):
                        continue
                    executed = evidence.get("executed_fixture")
                    if executed is not None and executed != path:
                        continue
                    projection = evidence.get("fixture_observation_id")
                    if projection_required and projection is None:
                        continue
                    if projection is not None and projection != identity:
                        continue
                    source_scope = ("exact_fixture_projection" if projection is not None
                                    else "exact_fixture" if executed == path else "model_only")
                    references.append({
                        **{k: evidence[k] for k in (
                            "receipt_sha256", "version", "case_count",
                            "model_executable_sha256", "oracle_executable_sha256",
                        )},
                        "source_scope": source_scope,
                    })
            record.setdefault("observations", []).append({
                **observation,
                "expected_fixture_sha256": fixture["sha256"],
                "source_association": state,
                "proof_receipt": None,
                "cpython_receipts": references,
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


_DISPATCH_START = "    match operation with"
_DISPATCH_FALLBACK = '    | _ => throw "operation is not covered by this spec"'
_DISPATCH_ARM = re.compile(r'^    \| "([a-z0-9_.]+)" =>(?: .*)?$')


def operation_catalog(source: str) -> tuple[str, ...]:
    """Read the exact, deliberately restricted declaration style of Main.lean."""
    lines = source.splitlines()
    if lines.count(_DISPATCH_START) != 1 or lines.count(_DISPATCH_FALLBACK) != 1:
        raise ValueError("unrecognized python_spec operation dispatch")
    lo, hi = lines.index(_DISPATCH_START), lines.index(_DISPATCH_FALLBACK)
    operations = []
    for text in lines[lo + 1 : hi]:
        if arm := _DISPATCH_ARM.fullmatch(text):
            operations.append(arm[1])
        elif text.strip() and not text.startswith("      "):
            raise ValueError("unrecognized python_spec operation arm")
    if not operations or len(operations) != len(set(operations)):
        raise ValueError("missing or duplicate python_spec operations")
    return tuple(sorted(operations))


def plan_operation_links(records, coordinates, registered_operations):
    """Index declared paths to possible next work, never infer supported behavior."""
    operations = dict.fromkeys(registered_operations)
    fresh = defaultdict(list)
    stale = defaultdict(list)
    invalid = []
    by_coordinate = {
        row["id"]: {
            "expected_cpython": row["target"]["reference_python"],
            "programs_by_link": Counter(),
            "expected_failure_programs_by_link": Counter(),
            "programs_with_current_exact_oracle_reference": 0,
            "programs_with_current_exact_fixture_reference": 0,
            "programs_with_current_fixture_projection_reference": 0,
        }
        for row in coordinates
    }
    for record in records:
        if record["role"] != "program" or record["scope"] != "cpython_equivalence":
            continue
        observations = record["observations"]
        exact_versions, fixture_versions, projection_versions = set(), set(), set()
        current = False
        stale_only = False
        for observation in observations:
            operation = observation.get("reference_operation")
            if operation is None:
                continue
            item = {"path": record["path"], "id": observation["id"], "operation": operation}
            if operation not in operations or not observation.get("model") or not observation.get("checker"):
                invalid.append(item)
                continue
            state = observation["source_association"]
            if state == "fixture_changed":
                stale[operation].append(item)
                stale_only = True
                continue
            if state == "modeled_reference":
                fresh[operation].append(item)
                current = True
                receipts = observation["cpython_receipts"]
                exact_versions.update(receipt["version"] for receipt in receipts)
                fixture_versions.update(receipt["version"] for receipt in receipts
                                        if receipt.get("source_scope") == "exact_fixture")
                projection_versions.update(receipt["version"] for receipt in receipts
                                           if receipt.get("source_scope") == "exact_fixture_projection")
        state = ("current_declared_link" if current else "stale_declared_link" if stale_only
                 else "observation_without_current_operation" if observations else "no_observation")
        failures = set(record["expected_failure_coordinates"])
        for identity in record["applicable_coordinates"]:
            cell = by_coordinate[identity]
            cell["programs_by_link"][state] += 1
            if identity in failures:
                cell["expected_failure_programs_by_link"][state] += 1
            if cell["expected_cpython"] in exact_versions:
                cell["programs_with_current_exact_oracle_reference"] += 1
            if cell["expected_cpython"] in fixture_versions:
                cell["programs_with_current_exact_fixture_reference"] += 1
            if cell["expected_cpython"] in projection_versions:
                cell["programs_with_current_fixture_projection_reference"] += 1
    states = {
        "with_current_fixture_link": sorted(fresh),
        "with_only_stale_fixture_links": sorted(set(stale) - set(fresh)),
        "without_fixture_link": sorted(set(operations) - set(fresh) - set(stale)),
    }
    return {
        "evidence": "planning_only_not_full_surface_coverage",
        "registered_operations_by_fixture_link": states,
        "current_links": {op: sorted(rows, key=lambda row: (row["path"], row["id"]))
                          for op, rows in sorted(fresh.items())},
        "stale_links": {op: sorted(rows, key=lambda row: (row["path"], row["id"]))
                        for op, rows in sorted(stale.items())},
        "unresolvable_links": sorted(invalid, key=lambda row: (row["path"], row["id"])),
        "coordinates": by_coordinate,
    }


def project(reference_evidence_dir: Path | None = None) -> dict:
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
    reference_passes = () if reference_evidence_dir is None else tuple(
        read_reference_passes(reference_evidence_dir, ROOT)
    )
    coverage = associate_observations(records, spec, {
        "core": core, "stdlib": stdlib, "pyperformance": pyperformance,
    }, ROOT, reference_passes)
    dispatcher = ROOT / "formal/lean/MoltPython/Spec/Main.lean"
    dispatcher_raw = dispatcher.read_bytes()
    operation_links = plan_operation_links(
        records, coordinates, operation_catalog(dispatcher_raw.decode("utf-8")),
    )
    operation_links["dispatcher_sha256"] = sha256(dispatcher_raw).hexdigest()
    if dispatcher.read_bytes() != dispatcher_raw:
        raise ValueError("python_spec dispatch changed during inventory projection")
    coverage["registered_operations_by_fixture_link"] = {
        key: len(value)
        for key, value in operation_links["registered_operations_by_fixture_link"].items()
    }
    coverage["unresolvable_operation_links"] = len(operation_links["unresolvable_links"])
    validation.verify_unchanged()
    if reference_evidence_dir is not None:
        current = sum(x["current_sources"] for x in reference_passes)
        coverage["reference_pass_files_by_source_binding"] = {
            "current": current, "stale": len(reference_passes) - current,
        }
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
        "operation_link_worklist": operation_links,
        "sources": sorted(records, key=lambda row: row["path"]),
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", action="store_true", help="include all exact sources and coordinates")
    parser.add_argument("--reference-evidence-dir", type=Path,
                        help="attach locally checked reference comparison receipts (not product runs)")
    args = parser.parse_args()
    inventory = project(args.reference_evidence_dir)
    print(json.dumps(inventory if args.json else inventory["summary"], sort_keys=True))


if __name__ == "__main__":
    main()
