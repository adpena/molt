"""Checks for the observation join, not a second compatibility inventory."""
from hashlib import sha256
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from python_spec_inventory import associate_observations, project, read_reference_passes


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
