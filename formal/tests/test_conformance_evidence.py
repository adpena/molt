"""Exercise the process, wire format and behavioral signature separately."""

from contextlib import redirect_stderr
from hashlib import sha256
from io import StringIO
import json
import os
from pathlib import Path
import subprocess
import sys
from types import SimpleNamespace
import tempfile
import unittest
import venv
from unittest.mock import patch

from conformance_evidence import (
    BinaryWitness,
    CapturedWitness,
    read_reply,
    read_sccp_reply,
    record_reference_pass,
    require_equal,
)


class SccpEvidenceTests(unittest.TestCase):
    def test_process_and_protocol_receipts(self):
        for source, kind, observed_key in (
            (
                "sys.stderr.write('x' * 4096); sys.exit(9)",
                "execution_error",
                "returncode",
            ),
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
                with (
                    patch.dict(
                        os.environ, {"MOLT_CONFORMANCE_EVIDENCE_DIR": str(receipts)}
                    ),
                    redirect_stderr(captured),
                    self.assertRaisesRegex(AssertionError, kind),
                ):
                    read_sccp_reply(
                        stub, [(7, 3)], timeout=0.5 if "sleep" in source else 5
                    )
                [receipt] = receipts.glob("rust_sccp-*.json")
                record = json.loads(receipt.read_text())
                self.assertEqual(record["kind"], kind)
                self.assertEqual(record["boundary"], "rust_sccp")
                self.assertEqual(
                    record["case"]["request_sha256"], sha256(b"[[7,3]]").hexdigest()
                )
                self.assertEqual(
                    record["candidate_sha256"], sha256(stub.read_bytes()).hexdigest()
                )
                self.assertIn("MOLT_CONFORMANCE_DIVERGENCE ", captured.getvalue())
                if observed_key:
                    self.assertIn(observed_key, record["observed"])
                if observed_key == "returncode":
                    self.assertEqual(
                        record["observed"]["stderr"],
                        {"prefix": "x" * 512, "bytes": 4096},
                    )

    def test_valid_wrong_value_is_behavior_mismatch(self):
        with tempfile.TemporaryDirectory() as tmp:
            stub = Path(tmp) / "stub"
            stub.write_text(f"#!{sys.executable}\nprint('[[3,0]]')\n")
            stub.chmod(0o700)
            [got] = read_sccp_reply(stub, [(7, 3)])
            captured = StringIO()
            with (
                patch.dict(os.environ, {"MOLT_CONFORMANCE_EVIDENCE_DIR": ""}),
                redirect_stderr(captured),
                self.assertRaisesRegex(AssertionError, "behavior_mismatch"),
            ):
                require_equal(
                    stub,
                    "int.divmod",
                    (7, 3),
                    [2, 1],
                    got,
                    boundary="rust_sccp",
                    index=0,
                )
            self.assertIn('"kind": "behavior_mismatch"', captured.getvalue())


class ObservedValueTypeTests(unittest.TestCase):
    def test_boolean_integer_float_and_signed_zero_do_not_alias(self):
        pairs = ((True, 1), (0, False), (1, 1.0), (-0.0, 0.0))
        for index, (left, right) in enumerate(pairs):
            with (
                self.subTest(left=left, right=right),
                tempfile.TemporaryDirectory() as tmp,
                patch.dict(os.environ, {"MOLT_CONFORMANCE_EVIDENCE_DIR": tmp}),
                redirect_stderr(StringIO()),
            ):
                with self.assertRaisesRegex(
                    AssertionError, f"behavior_mismatch at case {index}"
                ):
                    require_equal(
                        sys.executable,
                        "wire.value",
                        {"index": index},
                        {"result": [[left]]},
                        {"result": [[right]]},
                        index=index,
                    )
                [receipt] = Path(tmp).glob("lean_spec-*.json")
                record = json.loads(receipt.read_text())
                for side, value in (("expected", left), ("observed", right)):
                    self.assertEqual(
                        json.dumps(record[side]["result"][0][0]), json.dumps(value)
                    )

    def test_container_equivalence_ignores_key_insertion_order_but_keeps_list_order(
        self,
    ):
        left = {"value": [True, 1, -0.0], "status": None}
        right = {"status": None, "value": [True, 1, -0.0]}
        require_equal(sys.executable, "wire.value", "positive", left, right)
        right["value"].reverse()
        with (
            patch.dict(os.environ, {"MOLT_CONFORMANCE_EVIDENCE_DIR": ""}),
            redirect_stderr(StringIO()),
            self.assertRaises(AssertionError),
        ):
            require_equal(sys.executable, "wire.value", "list-order", left, right)

    def test_captured_witness_executes_snapshot_not_current_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            fixture = Path(tmp) / "fixture.py"
            source = b"value = supplied + 1\n"
            fixture.write_bytes(source)
            captured = CapturedWitness.read(fixture)
            fixture.write_text("raise AssertionError('wrong bytes')", encoding="utf-8")
            scope = captured.namespace({"supplied": 41})
            self.assertEqual(scope["value"], 42)
            self.assertEqual(scope["__file__"], str(fixture.resolve()))
            self.assertEqual(captured.digest, sha256(source).hexdigest())

    def test_reference_pass_cannot_rebind_a_previously_executed_fixture(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "tests/differential/basic/example.py"
            source.parent.mkdir(parents=True)
            executed = b"print(1)\n"
            source.write_bytes(executed)
            snapshot = sha256(source.read_bytes()).hexdigest()
            source.write_bytes(b"print(2)\n")
            receipts = root / "evidence"
            module = root / "formal/tests/conformance_evidence.py"
            with (
                patch.dict(
                    os.environ, {"MOLT_CONFORMANCE_EVIDENCE_DIR": str(receipts)}
                ),
                patch("conformance_evidence.__file__", str(module)),
            ):
                with self.assertRaisesRegex(
                    ValueError, "executed fixture bytes differ"
                ):
                    record_reference_pass(
                        sys.executable,
                        "wire.value",
                        ["input"],
                        [1],
                        [1],
                        [source],
                        executed_fixture=source,
                        executed_fixture_sha256=snapshot,
                    )
                self.assertFalse(receipts.exists())
                source.write_bytes(executed)
                record_reference_pass(
                    sys.executable,
                    "wire.value",
                    ["input"],
                    [1],
                    [1],
                    [source],
                    executed_fixture=source,
                    executed_fixture_sha256=snapshot,
                )
            [receipt] = receipts.glob("reference-pass-*.json")
            row = json.loads(receipt.read_bytes())
            self.assertEqual(
                row["executed_fixture"], "tests/differential/basic/example.py"
            )
            self.assertEqual(row["sources"][row["executed_fixture"]], snapshot)

    def test_reference_pass_binds_the_index_actually_validated(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "formal/python_spec_observations.toml"
            source.parent.mkdir()
            source.write_text("edition = 1\n", encoding="utf-8")
            pinned = CapturedWitness.read(source)
            receipts = root / "evidence"
            module = root / "formal/tests/conformance_evidence.py"
            with (
                patch.dict(
                    os.environ, {"MOLT_CONFORMANCE_EVIDENCE_DIR": str(receipts)}
                ),
                patch("conformance_evidence.__file__", str(module)),
            ):
                source.write_text("edition = 2\n", encoding="utf-8")
                with self.assertRaisesRegex(
                    ValueError, "captured reference input changed"
                ):
                    record_reference_pass(
                        sys.executable,
                        "wire.value",
                        [1],
                        [1],
                        [1],
                        [source],
                        validated_sources=(pinned,),
                    )
                self.assertFalse(receipts.exists())
                source.write_bytes(pinned.source)
                record_reference_pass(
                    sys.executable,
                    "wire.value",
                    [1],
                    [1],
                    [1],
                    [source],
                    validated_sources=(pinned,),
                )
            (receipt,) = receipts.glob("reference-pass-*.json")
            self.assertEqual(
                json.loads(receipt.read_bytes())["sources"],
                {"formal/python_spec_observations.toml": pinned.digest},
            )

    def test_binary_digest_refreshes_after_same_size_replacement(self):
        from conformance_evidence import binary_digest

        with tempfile.TemporaryDirectory() as tmp:
            candidate = Path(tmp) / "candidate"
            candidate.write_bytes(b"one")
            original = binary_digest(candidate)
            candidate.write_bytes(b"two")
            self.assertEqual(binary_digest(candidate), sha256(b"two").hexdigest())
            self.assertNotEqual(original, binary_digest(candidate))

    @unittest.skipUnless(os.name == "posix", "POSIX script execution")
    def test_binary_witness_rejects_replacement_during_actual_execution(self):
        with tempfile.TemporaryDirectory() as tmp:
            candidate = Path(tmp) / "candidate"
            candidate.write_text(
                "#!/bin/sh\n"
                'printf "synthetic successful result\\n"\n'
                'printf "#!/bin/sh\\nexit 0\\n" > "$0.next"\n'
                'mv "$0.next" "$0"\n',
                encoding="utf-8",
            )
            candidate.chmod(0o700)
            witness = BinaryWitness.read(candidate)
            with self.assertRaisesRegex(ValueError, "replay executable changed"):
                witness.run([], capture_output=True, check=True, timeout=5)

    @unittest.skipUnless(os.name == "posix", "POSIX symlinked venv")
    def test_witness_keeps_symlinked_virtual_environment(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "probe"
            venv.EnvBuilder(symlinks=True, with_pip=False).create(root)
            executable = root / "bin" / "python"
            self.assertTrue(executable.is_symlink())
            witness = BinaryWitness.read(executable)
            args = ["-I", "-c", "import sys; print(sys.executable); print(sys.prefix)"]
            direct = subprocess.run(
                [executable, *args], capture_output=True, check=True, timeout=5
            )
            actual = witness.run(args, capture_output=True, check=True, timeout=5)
            self.assertEqual(actual.stdout, direct.stdout)
            self.assertEqual(
                actual.stdout.decode().splitlines(), [str(executable), str(root)]
            )
            executable.unlink()
            executable.symlink_to(root / "missing")
            with self.assertRaisesRegex(ValueError, "replay executable disappeared"):
                witness.run(args, capture_output=True, check=True, timeout=5)

    def test_reference_pass_rejects_replacement_after_comparison(self):
        source = Path(__file__).resolve()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            candidate = root / "candidate"
            candidate.write_bytes(b"one")
            witness = BinaryWitness.read(candidate)
            oracle = BinaryWitness.read(sys.executable)
            receipts = root / "receipts"
            with patch.dict(
                os.environ, {"MOLT_CONFORMANCE_EVIDENCE_DIR": str(receipts)}
            ):
                with self.assertRaisesRegex(ValueError, "witnesses do not match"):
                    record_reference_pass(
                        candidate,
                        "wire.value",
                        [1],
                        [1],
                        [1],
                        [source],
                        executable_witnesses=(oracle, witness),
                    )
                candidate.write_bytes(b"two")
                with self.assertRaisesRegex(ValueError, "replay executable changed"):
                    record_reference_pass(
                        candidate,
                        "wire.value",
                        [1],
                        [1],
                        [1],
                        [source],
                        executable_witnesses=(witness, oracle),
                    )
            self.assertFalse(receipts.exists())

    def test_lean_reply_rejects_ambiguous_repeated_keys(self):
        accepted = b'{"version":1,"outputs":[{"outcome":{"selected":"a"},"effects":["truth:a"]}]}'
        result = SimpleNamespace(returncode=0, stdout=accepted)
        self.assertEqual(
            read_reply(sys.executable, "shape.trace", result, 1),
            [{"outcome": {"selected": "a"}, "effects": ["truth:a"]}],
        )
        for malformed in (
            accepted.replace(b'"selected":"a"', b'"selected":"b","selected":"a"'),
            accepted.replace(b'"version":1', b'"version":2,"version":1'),
        ):
            with (
                self.subTest(malformed=malformed),
                redirect_stderr(StringIO()),
                patch.dict(os.environ, {"MOLT_CONFORMANCE_EVIDENCE_DIR": ""}),
                self.assertRaisesRegex(AssertionError, "protocol_error"),
            ):
                result = SimpleNamespace(returncode=0, stdout=malformed)
                read_reply(sys.executable, "shape.trace", result, 1)

    def test_reference_pass_is_never_written_for_different_wire_outputs(self):
        script = Path(__file__).resolve()
        with tempfile.TemporaryDirectory() as tmp:
            with patch.dict(os.environ, {"MOLT_CONFORMANCE_EVIDENCE_DIR": tmp}):
                with self.assertRaisesRegex(ValueError, "identical typed outputs"):
                    record_reference_pass(
                        sys.executable, "wire.value", ["input"], [True], [1], [script]
                    )
                self.assertEqual(list(Path(tmp).iterdir()), [])
                record_reference_pass(
                    sys.executable, "wire.value", ["input"], [True], [True], [script]
                )
            [receipt] = Path(tmp).glob("reference-pass-*.json")
            record = json.loads(receipt.read_bytes())
            self.assertEqual(record["boundary"], "lean_spec")
            self.assertEqual(record["schema"], "molt.conformance.reference-pass.v1")
            self.assertEqual(record["case_count"], 1)
            self.assertEqual(
                record["sources"]["formal/tests/" + script.name],
                sha256(script.read_bytes()).hexdigest(),
            )
            self.assertTrue(
                receipt.name.endswith(
                    sha256(receipt.read_bytes()[:-1]).hexdigest() + ".json"
                )
            )


if __name__ == "__main__":
    unittest.main()
