"""Checks for the observation join, not a second compatibility inventory."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from python_spec_inventory import associate_observations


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


if __name__ == "__main__":
    unittest.main()
