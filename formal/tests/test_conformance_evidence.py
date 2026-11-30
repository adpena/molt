"""Exercise the process, wire format and behavioral signature separately."""

from contextlib import redirect_stderr
from hashlib import sha256
from io import StringIO
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

from conformance_evidence import read_sccp_reply, require_equal


class SccpEvidenceTests(unittest.TestCase):
    def test_process_and_protocol_receipts(self):
        for source, kind, observed_key in (
            ("sys.stderr.write('x' * 4096); sys.exit(9)", "execution_error", "returncode"),
            ("sys.stdout.buffer.write(b'\\xff')", "protocol_error", "stdout"),
            ("print('[]')", "protocol_error", None),
            ("print('[[0,0],[1,1]]')", "protocol_error", None),
            ("print('[[true,0]]')", "protocol_error", "stdout"),
            ("import time; time.sleep(60)", "execution_error", "timeout"),
        ):
            with self.subTest(source=source), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                stub = root / "stub"
                stub.write_text(f"#!{sys.executable}\nimport sys\n{source}\n")
                stub.chmod(0o700)
                receipts = root / "evidence"
                captured = StringIO()
                with (patch.dict(os.environ, {"MOLT_CONFORMANCE_EVIDENCE_DIR": str(receipts)}),
                      redirect_stderr(captured), self.assertRaisesRegex(AssertionError, kind)):
                    read_sccp_reply(stub, [(7, 3)], timeout=0.5 if "sleep" in source else 5)
                [receipt] = receipts.glob("rust_sccp-*.json")
                record = json.loads(receipt.read_text())
                self.assertEqual(record["kind"], kind)
                self.assertEqual(record["boundary"], "rust_sccp")
                self.assertEqual(record["case"]["request_sha256"], sha256(b"[[7,3]]").hexdigest())
                self.assertEqual(record["candidate_sha256"], sha256(stub.read_bytes()).hexdigest())
                self.assertIn("MOLT_CONFORMANCE_DIVERGENCE ", captured.getvalue())
                if observed_key:
                    self.assertIn(observed_key, record["observed"])
                if observed_key == "returncode":
                    self.assertEqual(record["observed"]["stderr"], {"prefix": "x" * 512, "bytes": 4096})

    def test_valid_wrong_value_is_behavior_mismatch(self):
        with tempfile.TemporaryDirectory() as tmp:
            stub = Path(tmp) / "stub"
            stub.write_text(f"#!{sys.executable}\nprint('[[3,0]]')\n")
            stub.chmod(0o700)
            [got] = read_sccp_reply(stub, [(7, 3)])
            captured = StringIO()
            with (patch.dict(os.environ, {"MOLT_CONFORMANCE_EVIDENCE_DIR": ""}),
                  redirect_stderr(captured), self.assertRaisesRegex(AssertionError, "behavior_mismatch")):
                require_equal(stub, "int.divmod", (7, 3), [2, 1], got, boundary="rust_sccp", index=0)
            self.assertIn('"kind": "behavior_mismatch"', captured.getvalue())


if __name__ == "__main__":
    unittest.main()
