"""Checks for the observation join, not a second compatibility inventory."""
from hashlib import sha256
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from python_spec_inventory import (
    associate_observations, operation_catalog, plan_operation_links, project,
    read_reference_passes,
)


class ObservationJoinTests(unittest.TestCase):
    def setUp(self):
        self.temp = TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        (self.root / "formal").mkdir()
        for path in ("model.lean", "checker.py"):
            (self.root / "formal" / path).touch()
        self.records = [
            {"path": "a.py", "source_sha256": "one", "role": "program",
             "scope": "cpython_equivalence", "applicable_coordinates": ["native", "wasm"]},
            {"path": "b.py", "source_sha256": "two", "role": "program",
             "scope": "cpython_equivalence", "applicable_coordinates": ["wasm"]},
        ]
        self.spec = {"schema": 1, "fixtures": [{
            "path": "a.py", "sha256": "one", "observations": [
                {"id": "one", "model": "formal/model.lean", "checker": "formal/checker.py"},
                {"id": "two"},
            ],
        }]}

    def test_current_worklist_projects_against_verified_subset(self):
        report = project()
        self.assertTrue(report["coordinates"])
        self.assertGreater(report["summary"]["cpython_equivalence_programs"], 0)
        self.assertGreater(report["summary"]["observations_by_source_association"]
                           .get("modeled_reference", 0), 0)

    def test_dispatcher_catalog_requires_unique_unambiguous_arms(self):
        arm = '    | "shape.trace" => pure []'
        for body in (arm + "\n" + arm, '    | first | second => pure []', ''):
            with self.assertRaises(ValueError):
                operation_catalog('    match operation with\n' + body
                                  + '\n    | _ => throw "operation is not covered by this spec"')
        source = ('    match operation with\n' + arm
                  + '\n    | "x.y" => do\n      pure []'
                  + '\n    | _ => throw "operation is not covered by this spec"')
        self.assertEqual(operation_catalog(source), ("shape.trace", "x.y"))

    def test_coordinate_links_leave_expected_failures_and_stale_or_unmapped_rows_visible(self):
        note = {
            "id": "one", "reference_operation": "shape.trace", "model": "formal/model.lean",
            "checker": "formal/checker.py", "source_association": "modeled_reference",
            "cpython_receipts": [{"version": "3.15.2"}],
        }
        self.records[0].update(observations=[note], expected_failure_coordinates=["wasm"])
        self.records[1].update(observations=[], expected_failure_coordinates=[])
        self.records.append({
            "path": "c.py", "role": "program", "scope": "cpython_equivalence",
            "applicable_coordinates": ["native"], "expected_failure_coordinates": [],
            "observations": [{**note, "id": "stale", "reference_operation": "shape.old",
                              "source_association": "fixture_changed"},
                             {**note, "id": "unknown", "reference_operation": "typo"}],
        })
        cells = [
            {"id": "native", "target": {"reference_python": "3.15.2"}},
            {"id": "wasm", "target": {"reference_python": "3.14.10"}},
        ]
        plan = plan_operation_links(self.records, cells, ("shape.trace", "shape.old", "unlinked"))
        self.assertEqual(plan["registered_operations_by_fixture_link"], {
            "with_current_fixture_link": ["shape.trace"],
            "with_only_stale_fixture_links": ["shape.old"],
            "without_fixture_link": ["unlinked"],
        })
        self.assertEqual(plan["unresolvable_links"][0]["id"], "unknown")
        native, wasm = (plan["coordinates"][identity] for identity in ("native", "wasm"))
        self.assertEqual(native["programs_with_current_exact_oracle_reference"], 1)
        self.assertEqual(wasm["programs_with_current_exact_oracle_reference"], 0)
        self.assertEqual(wasm["expected_failure_programs_by_link"], {"current_declared_link": 1})
        self.assertEqual(wasm["programs_by_link"]["no_observation"], 1)
        self.assertEqual(native["programs_by_link"]["stale_declared_link"], 1)

    def test_keeps_unclassified_and_partial_rows(self):
        report = associate_observations(self.records, self.spec, {"core": {"b.py"}}, self.root)
        self.assertEqual(report["unclassified_equivalence_programs"], 1)
        self.assertEqual(self.records[1]["coverage_index_lanes"], ["core"])
        self.assertEqual(self.records[1]["observations"], [])
        self.assertEqual(self.records[0]["applicable_coordinates"], ["native", "wasm"])
        rows = self.records[0]["observations"]
        self.assertEqual([row["source_association"] for row in rows], ["modeled_reference", "open"])
        for row in rows:
            self.assertEqual(row["product_receipts"], [])
            self.assertEqual(row["cpython_receipts"], [])
            self.assertIsNone(row["proof_receipt"])

    def test_fixture_change_cannot_inherit_the_source_association(self):
        self.records[0]["source_sha256"] = "new"
        report = associate_observations(self.records, self.spec, {}, self.root)
        self.assertEqual(report["observations_by_source_association"], {"fixture_changed": 2})

    def test_unknown_fixture_and_duplicate_id_fail(self):
        self.spec["fixtures"][0]["path"] = "unknown.py"
        with self.assertRaisesRegex(ValueError, "observation fixture"):
            associate_observations(self.records, self.spec, {}, self.root)
        self.spec["fixtures"][0]["path"] = "a.py"
        self.spec["fixtures"][0]["observations"][1]["id"] = "one"
        with self.assertRaisesRegex(ValueError, "observation ID"):
            associate_observations(self.records, self.spec, {}, self.root)


    def make_receipt(self, **changes):
        directory = self.root / "receipt"
        directory.mkdir(exist_ok=True)
        fields = (
            "model_executable_sha256", "oracle_executable_sha256", "inputs_sha256", "output_sha256"
        )
        record = {
            "schema": "molt.conformance.reference-pass.v1",
            "boundary": "lean_spec",
            "operation": "shape.trace",
            "version": "3.15.2",
            "case_count": 2,
            **dict.fromkeys(fields, "a" * 64),
            "sources": {
                name: sha256((self.root / name).read_bytes()).hexdigest()
                for name in ("formal/model.lean", "formal/checker.py")
            },
            **changes,
        }
        data = json.dumps(record, sort_keys=True).encode()
        receipt = directory / f"reference-pass-{sha256(data).hexdigest()}.json"
        receipt.write_bytes(data + b"\n")
        return receipt

    def test_differential_witness_is_checked_and_stays_inside_scope(self):
        name = "tests/differential/basic/witness.py"
        witness = self.root / name
        witness.parent.mkdir(parents=True)
        witness.write_bytes(b"pass\n")
        receipt = self.make_receipt(sources={name: sha256(witness.read_bytes()).hexdigest()})
        self.assertTrue(next(read_reference_passes(receipt.parent, self.root))["current_sources"])
        witness.write_bytes(b"print(1)\n")
        self.assertFalse(next(read_reference_passes(receipt.parent, self.root))["current_sources"])
        witness.unlink()
        witness.symlink_to(self.root / "formal/model.lean")
        with self.assertRaisesRegex(ValueError, "invalid reference comparison source"):
            next(read_reference_passes(receipt.parent, self.root))

    def test_reference_keeps_a_named_boundary_and_withdraws_on_source_edit(self):
        self.spec["fixtures"][0]["observations"][0]["reference_operation"] = "shape.trace"
        receipt = self.make_receipt()
        def read():
            return list(read_reference_passes(receipt.parent, self.root))

        evidence = read()
        self.assertTrue(evidence[0]["current_sources"])
        associate_observations(self.records, self.spec, {}, self.root, evidence)
        modeled, unopened = self.records[0]["observations"]
        self.assertEqual(modeled["cpython_receipts"][0]["version"], "3.15.2")
        self.assertEqual(modeled["cpython_receipts"][0]["source_scope"], "model_only")
        self.assertEqual(modeled["product_receipts"], [])
        self.assertIsNone(modeled["proof_receipt"])
        self.assertEqual(unopened["cpython_receipts"], [])
        self.records[0].pop("observations")
        self.records[0]["source_sha256"] = "changed"
        associate_observations(self.records, self.spec, {}, self.root, evidence)
        self.assertEqual(self.records[0]["observations"][0]["cpython_receipts"], [])
        self.records[0].pop("observations")
        self.records[0]["source_sha256"] = "one"
        (self.root / "formal/checker.py").write_text("new source")
        current = read()
        self.assertFalse(current[0]["current_sources"])
        associate_observations(self.records, self.spec, {}, self.root, current)
        self.assertEqual(self.records[0]["observations"][0]["cpython_receipts"], [])

    def test_receipt_bound_to_one_fixture_does_not_cover_another_fixture(self):
        left, right = ("tests/differential/basic/a.py", "tests/differential/basic/b.py")
        for i, path in enumerate((left, right)):
            target = self.root / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(f"print({i})\n", encoding="utf-8")
            self.records[i].update(path=path, source_sha256=sha256(target.read_bytes()).hexdigest())
        fixture = self.spec["fixtures"][0]
        fixture.update(path=left, sha256=self.records[0]["source_sha256"])
        fixture["observations"][0]["reference_operation"] = "shape.trace"
        self.spec["fixtures"].append({
            "path": right, "sha256": self.records[1]["source_sha256"],
            "observations": [{**fixture["observations"][0], "id": "other"}],
        })
        named = ("formal/model.lean", "formal/checker.py", left, right)
        sources = {path: sha256((self.root / path).read_bytes()).hexdigest() for path in named}
        receipt = self.make_receipt(sources=sources, executed_fixture=left)
        # The second differential input is a helper, not a witness. An older
        # receipt with the same inputs has no explicit role for either file.
        self.make_receipt(sources=sources)
        evidence = list(read_reference_passes(receipt.parent, self.root))
        associate_observations(self.records, self.spec, {}, self.root, evidence)
        left_receipts, right_receipts = (r["observations"][0]["cpython_receipts"]
                                        for r in self.records)
        self.assertCountEqual([r["source_scope"] for r in left_receipts],
                              ["exact_fixture", "model_only"])
        self.assertEqual([r["source_scope"] for r in right_receipts], ["model_only"])
        for row in self.records:
            row["expected_failure_coordinates"] = []
        coordinates = [{"id": name, "target": {"reference_python": version}}
                       for name, version in (("native", "3.15.2"), ("wasm", "3.14.10"))]
        counts = plan_operation_links(self.records, coordinates, ("shape.trace",))["coordinates"]
        self.assertEqual(counts["native"]["programs_with_current_exact_fixture_reference"], 1)
        self.assertEqual(counts["wasm"]["programs_with_current_exact_fixture_reference"], 0)

    def test_projection_binds_only_the_named_observation_and_not_whole_fixture(self):
        path = "tests/differential/basic/witness.py"
        fixture = self.root / path
        fixture.parent.mkdir(parents=True)
        fixture.write_bytes(b"pass\n")
        digest = sha256(fixture.read_bytes()).hexdigest()
        self.records[0].update(path=path, source_sha256=digest, expected_failure_coordinates=[])
        self.records[1]["expected_failure_coordinates"] = []
        self.spec["fixtures"][0].update(path=path, sha256=digest)
        link = self.spec["fixtures"][0]["observations"][0]
        link.update(reference_operation="shape.trace", reference_projection=True)
        sibling = self.spec["fixtures"][0]["observations"][1]
        sibling.update({**link, "id": "two"})
        sources = {name: sha256((self.root / name).read_bytes()).hexdigest()
                   for name in ("formal/model.lean", "formal/checker.py", path)}
        receipt = self.make_receipt(sources=sources, executed_fixture=path,
                                    fixture_observation_id="one")
        self.make_receipt(sources=sources, executed_fixture=path)
        evidence = list(read_reference_passes(receipt.parent, self.root))
        associate_observations(self.records, self.spec, {}, self.root, evidence)
        one, two = self.records[0]["observations"]
        self.assertEqual(one["cpython_receipts"][0]["source_scope"], "exact_fixture_projection")
        self.assertEqual(two["cpython_receipts"], [])
        coordinates = [{"id": name, "target": {"reference_python": version}}
                       for name, version in (("native", "3.15.2"), ("wasm", "3.14.10"))]
        counts = plan_operation_links(self.records, coordinates, ("shape.trace",))["coordinates"]
        self.assertEqual(counts["native"]["programs_with_current_fixture_projection_reference"], 1)
        self.assertEqual(counts["native"]["programs_with_current_exact_fixture_reference"], 0)
        self.assertEqual(counts["wasm"]["programs_with_current_fixture_projection_reference"], 0)

    def test_projection_cannot_omit_executed_fixture(self):
        receipt = self.make_receipt(fixture_observation_id="one")
        with self.assertRaisesRegex(ValueError, "invalid fixture observation projection"):
            list(read_reference_passes(receipt.parent, self.root))

    def test_executed_fixture_must_be_a_digest_bound_differential_source(self):
        for path in ("formal/model.lean", "tests/differential/basic/missing.py", None):
            with self.subTest(path=path):
                receipt = self.make_receipt(executed_fixture=path)
                with self.assertRaisesRegex(ValueError, "invalid executed fixture"):
                    list(read_reference_passes(receipt.parent, self.root))
                receipt.unlink()

    def test_reference_rejects_tampering_outside_paths_and_wrong_boundary(self):
        receipt = self.make_receipt()
        receipt.write_bytes(receipt.read_bytes() + b" ")
        with self.assertRaisesRegex(ValueError, "digest mismatch"):
            list(read_reference_passes(receipt.parent, self.root))
        receipt.unlink()
        receipt = self.make_receipt(sources={"formal/../outside": "a" * 64})
        with self.assertRaisesRegex(ValueError, "invalid reference comparison source"):
            list(read_reference_passes(receipt.parent, self.root))
        receipt.unlink()
        receipt = self.make_receipt(boundary="wasm")
        with self.assertRaisesRegex(ValueError, "invalid reference comparison receipt"):
            list(read_reference_passes(receipt.parent, self.root))


if __name__ == "__main__":
    unittest.main()
