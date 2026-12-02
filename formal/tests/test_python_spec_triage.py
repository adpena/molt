"""Triage is advisory and retains exact inputs, not a competing contract."""
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from python_spec_triage import triage


def fixture(root, rows):
    records = []
    for name, text, observations in rows:
        raw = text.encode()
        (root / name).write_bytes(raw)
        records.append({"path": name, "role": "program", "scope": "cpython_equivalence",
                        "observations": observations, "source_sha256": sha256(raw).hexdigest()})
    return {"schema": "molt.python-spec.inventory.v2", "sources": records,
            "summary": {"cpython_equivalence_programs": len(records)}}


class TriageTests(unittest.TestCase):
    def test_clues_are_advisory_even_if_builtin_spelling_is_shadowed(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            inventory = fixture(root, [
                ("a.py", "list = f\nlist(x)\ntry:\n f()\nexcept* E:\n pass\n", []),
                ("b.py", "class C:\n def __index__(self): return 0\n", [{"id": "existing"}]),
                ("c.py", "1  # class, list()\n", []),
                ("invalid.py", "def]\n", []),
            ])
            original = repr(inventory)
            d = triage(inventory, root)
            self.assertEqual(d["evidence"], "heuristic_triage_only")
            self.assertEqual(d["summary"]["status"], {"has_clue": 2, "no_clue": 1, "parse_gap": 1})
            self.assertEqual(d["programs"][0]["clues"]["builtin-name-spelling:list"], [2])
            self.assertEqual(d["programs"][0]["clues"]["syntax:except-star"], [3])
            self.assertFalse(d["programs"][0]["has_curated_observation"])
            self.assertEqual(d["programs"][1]["clues"]["protocol-spelling:__index__"], [2])
            self.assertTrue(d["programs"][1]["has_curated_observation"])
            self.assertEqual(repr(inventory), original)

    def test_does_not_scan_a_changed_source(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            inventory = fixture(root, [("a.py", "pass\n", [])])
            (root / "a.py").write_text("raise X\n")
            with self.assertRaisesRegex(ValueError, "source changed"):
                triage(inventory, root)

    def test_does_not_drop_an_equivalent_program(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            inventory = fixture(root, [("a.py", "pass\n", [])])
            inventory["summary"]["cpython_equivalence_programs"] = 2
            with self.assertRaisesRegex(ValueError, "exact equivalent program population"):
                triage(inventory, root)


if __name__ == "__main__":
    unittest.main()
