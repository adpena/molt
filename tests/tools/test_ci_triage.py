"""CI triage reads the failure shapes our CI jobs actually print.

Each fixture is a log written in the exact form one runner job emits, with a
known set of failures; the parser must return that set and nothing from the
passing or expected-panic noise around it.
"""

from __future__ import annotations

import hashlib
import errno
import io
import json
from pathlib import Path
import sys
import zipfile

import pytest

from tools import ci_triage
from tools import ci_proof_evidence


STAMP = "2026-10-14T13:16:01.8687323Z "

PYTEST_XDIST_LOG = "\n".join(
    STAMP + line
    for line in [
        "\x1b[32m[gw0] [ 12%] PASSED tests/tools/test_queue.py::test_ok\x1b[0m",
        "[gw1] [ 88%] FAILED tests/tools/test_queue.py::test_receipt[0-False] ",
        "= Molt immediate pytest failure [gw1]: tests/tools/test_queue.py::test_receipt[0-False] (call) =",
        "    def test_receipt():",
        ">       assert rc == 0",
        "E       assert 2 == 0",
        "E       second line is ignored",
        "FAILED tests/tools/test_other.py::test_named - AssertionError: wrong shape",
        "FAILED tests/tools/test_other.py::test_named - AssertionError: wrong shape",
        "proof-plan: failed portability.queue.windows: command failed",
    ]
)

LIBTEST_LOG = "\n".join(
    STAMP + line
    for line in [
        # An expected panic in a passing #[should_panic] test is noise.
        "thread 'tir::tests::rejects_bad_shape' (26829) panicked at src/lower.rs:79:9:",
        "unregistered op",
        "test tir::tests::rejects_bad_shape - should panic ... ok",
        "thread 'call::tests::kwdefaults_need_binder' (35238) panicked at src/ic_tests.rs:534:9:",
        "non-empty __kwdefaults__ => binder",
        "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
        "test call::tests::kwdefaults_need_binder ... FAILED",
        "",
        "failures:",
        "",
        "failures:",
        "    call::tests::kwdefaults_need_binder",
        "",
        "test result: FAILED. 830 passed; 1 failed; 2 ignored",
        "error: test failed, to rerun pass `-p molt-runtime --lib`",
        "error: 1 target failed:",
        "runtime-gate: child parallel failed with exit code 1",
        "  1 failing test(s):",
        "    http_bridge::tests::header_owner",
        "  driver stderr (last 17 lines):",
        "proof-plan: failed rust.test.default-truth: command failed",
    ]
)

CARGO_DENY_LOG = "\n".join(
    STAMP + line
    for line in [
        "error[vulnerability]: `Debug` impls for client session values expose TLS secrets",
        "    ┌─ Cargo.lock:400:1",
        "error[vulnerability]: `Debug` impls for client session values expose TLS secrets",
        "error[E0308]: mismatched types",
        "proof-plan: failed security.rust.deny: command failed",
    ]
)


def test_pytest_failures_keep_one_entry_and_the_first_assertion() -> None:
    report = ci_triage.parse_job_log("Windows", PYTEST_XDIST_LOG)

    assert report.tests == {
        "tests/tools/test_queue.py::test_receipt[0-False]": "assert 2 == 0",
        "tests/tools/test_other.py::test_named": "AssertionError: wrong shape",
    }
    assert report.proof_commands == ["portability.queue.windows: command failed"]
    assert report.errors == []


def test_libtest_failures_take_their_own_panic_and_skip_expected_panics() -> None:
    report = ci_triage.parse_job_log("Rust", LIBTEST_LOG)

    assert report.tests == {
        "call::tests::kwdefaults_need_binder": (
            "src/ic_tests.rs:534:9 non-empty __kwdefaults__ => binder"
        ),
        "http_bridge::tests::header_owner": "",
    }
    assert report.proof_commands == ["rust.test.default-truth: command failed"]
    # Summary lines that only restate a test failure are not errors.
    assert report.errors == []


def test_cargo_errors_are_unique_and_keep_their_code() -> None:
    report = ci_triage.parse_job_log("Security", CARGO_DENY_LOG)

    assert report.errors == [
        "error[vulnerability]: `Debug` impls for client session values expose TLS secrets",
        "error[E0308]: mismatched types",
    ]
    assert report.tests == {}


LEDGER = """
## Open: CI, harness and release engineering

| ID | Finding | Evidence | Next step |
|----|---------|----------|-----------|
| HF-169 | Windows `test_receipt` failed on every train. | x | y |
| HF-12 | The runtime gate failed `kwdefaults_need_binder`. | x | y |

## Fixed after the handoff

| ID | Finding | Evidence | Fix |
|----|---------|----------|-----|
| HF-F1 | `test_named` once failed. | x | y |
"""


def test_failures_are_new_unless_main_fails_them_in_the_same_job() -> None:
    windows = ci_triage.parse_job_log("Windows", PYTEST_XDIST_LOG)
    rust = ci_triage.parse_job_log("Rust", LIBTEST_LOG)
    main_windows = ci_triage.parse_job_log(
        "Windows",
        STAMP + "[gw2] [ 88%] FAILED tests/tools/test_queue.py::test_receipt[0-False] ",
    )
    # The same test failing under another job name is not the same failure.
    main_other = ci_triage.parse_job_log(
        "Linux", STAMP + "FAILED tests/tools/test_other.py::test_named - boom"
    )
    items = ci_triage.classify(
        [windows, rust],
        [main_windows, main_other],
        ci_triage.open_ledger_rows(LEDGER),
    )
    by_key = {item.key: item for item in items}

    assert by_key["tests/tools/test_queue.py::test_receipt[0-False]"].new is False
    assert by_key["tests/tools/test_other.py::test_named"].new is True
    assert by_key["call::tests::kwdefaults_need_binder"].new is True
    # Owners come from open rows only; a fixed row names no owner.
    assert by_key["tests/tools/test_queue.py::test_receipt[0-False]"].owners == [
        "HF-169"
    ]
    assert by_key["call::tests::kwdefaults_need_binder"].owners == ["HF-12"]
    assert by_key["tests/tools/test_other.py::test_named"].owners == []


def test_without_a_baseline_nothing_is_new_and_the_report_stays_compact() -> None:
    rust = ci_triage.parse_job_log("Rust", LIBTEST_LOG)
    items = ci_triage.classify([rust], None, [])
    assert {item.new for item in items} == {None}

    text = ci_triage.render(
        {"databaseId": 1, "headBranch": "verify/train-32", "headSha": "69870524f00"},
        items,
        ["WASM Validation / wasm-build"],
    )
    assert text.splitlines() == [
        "run 1 verify/train-32 69870524f",
        "  still running: WASM Validation / wasm-build",
        "[Rust]",
        "  proof: rust.test.default-truth: command failed",
        "  test: call::tests::kwdefaults_need_binder -- "
        "src/ic_tests.rs:534:9 non-empty __kwdefaults__ => binder",
        "  test: http_bridge::tests::header_owner",
    ]


def _ci_run(**changes: object) -> dict:
    return {
        "databaseId": 41,
        "headSha": "a" * 40,
        "headBranch": "main",
        "status": "completed",
        "conclusion": "success",
        "attempt": 1,
        "event": "push",
        "jobs": [],
        **changes,
    }


def _artifact(identity: int, name: str, payload: bytes = b"") -> dict:
    return {
        "id": identity,
        "name": name,
        "expired": False,
        "digest": "sha256:" + hashlib.sha256(payload).hexdigest(),
        "workflow_run": {"id": 41, "head_sha": "a" * 40},
    }


def _zip(payload: dict[str, bytes]) -> bytes:
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        for name, content in payload.items():
            archive.writestr(name, content)
    return stream.getvalue()


def test_ci_artifacts_keep_pagination_and_ignore_diagnostics() -> None:
    selection = _artifact(1, "proof-selection-1")
    receipts = [_artifact(2, "proof-receipt-linux"), _artifact(3, "proof-receipt-mac")]
    actual = ci_proof_evidence._selected_artifacts(
        [
            {"artifacts": [selection, receipts[0]]},
            {"artifacts": [receipts[1], {"name": "proof-diagnostics-linux"}]},
        ],
        _ci_run(),
    )
    selected, evidence = actual
    assert selected.inventory == selection
    assert tuple(item.inventory for item in evidence) == tuple(receipts)
    assert [item.id for item in (selected, *evidence)] == [1, 2, 3]


@pytest.mark.parametrize(
    "defect",
    [
        "wrong-run",
        "wrong-source",
        "expired",
        "missing-digest",
        "duplicate-id",
        "duplicate-name",
        "prior-selection-attempt",
        "missing-selection",
    ],
)
def test_ci_artifact_custody_refuses_incomplete_or_ambiguous_evidence(
    defect: str,
) -> None:
    selection = _artifact(1, "proof-selection-1")
    receipt = _artifact(2, "proof-receipt-linux")
    artifacts = [selection, receipt]
    if defect == "wrong-run":
        receipt["workflow_run"]["id"] = 42
    elif defect == "wrong-source":
        receipt["workflow_run"]["head_sha"] = "b" * 40
    elif defect == "expired":
        receipt["expired"] = True
    elif defect == "missing-digest":
        del receipt["digest"]
    elif defect == "duplicate-id":
        artifacts.append(_artifact(2, "proof-receipt-other"))
    elif defect == "duplicate-name":
        artifacts.append(_artifact(3, "proof-receipt-linux"))
    elif defect == "prior-selection-attempt":
        selection["name"] = "proof-selection-0"
    else:
        artifacts.pop(0)
    with pytest.raises(ValueError):
        ci_proof_evidence._selected_artifacts([{"artifacts": artifacts}], _ci_run())


@pytest.mark.parametrize(
    ("status", "conclusion", "expected"),
    [
        ("in_progress", None, "pending"),
        ("completed", "failure", "failed"),
        ("completed", "cancelled", "failed"),
        ("completed", "skipped", "failed"),
    ],
)
def test_ci_verification_never_retrieves_failed_or_pending_run(
    status: str,
    conclusion: str | None,
    expected: str,
) -> None:
    result = ci_proof_evidence.verify_run(
        _ci_run(status=status, conclusion=conclusion),
        repo_root=Path("unused"),
        commands=None,
        read_run=lambda _: pytest.fail("unexpected observation"),
    )
    assert result.status == expected
    assert result.evidence_dir is None


@pytest.mark.parametrize(
    ("status", "conclusion", "expected"),
    [
        ("in_progress", None, 3),
        ("completed", "failure", 1),
        ("completed", "cancelled", 1),
        ("completed", "success", 0),
    ],
)
def test_triage_exit_status_reports_run_outcome_even_without_new_failures(
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture,
    status: str,
    conclusion: str | None,
    expected: int,
) -> None:
    monkeypatch.setattr(
        ci_triage, "_run", lambda _: _ci_run(status=status, conclusion=conclusion)
    )
    monkeypatch.setattr(ci_triage, "_failed_reports", lambda _: ([], []))
    assert ci_triage.main(["41", "--compare", "none", "--json"]) == expected
    payload = json.loads(capsys.readouterr().out)
    assert payload["run"]["status"] == status
    assert payload["run"]["conclusion"] == conclusion
    assert payload["verification"] is None


@pytest.mark.parametrize(
    "defect", [None, "bytes", "unsafe-member", "run-changed", "proof-failed"]
)
def test_ci_transport_uses_consumed_archive_and_canonical_verifier(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    defect: str | None,
) -> None:
    from tools import proof_plan, proof_plan_cli

    selected_zip = _zip({"selection.json": b'{"source_commit":"' + b"a" * 40 + b'"}'})
    receipt_zip = _zip(
        {"../outside": b"unsafe"}
        if defect == "unsafe-member"
        else {
            "proof.json": b"retained exact receipt bytes",
        }
    )
    artifacts = [
        _artifact(1, "proof-selection-1", selected_zip),
        _artifact(2, "proof-receipt-linux", receipt_zip),
    ]
    if defect == "bytes":
        artifacts[1]["digest"] = "sha256:" + "0" * 64
    monkeypatch.setattr(
        proof_plan, "_source_identity", lambda: {"commit": "a" * 40, "tree": "b" * 40}
    )
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    monkeypatch.setattr(proof_plan.ProofPlan, "load", staticmethod(lambda _: object()))
    monkeypatch.setattr(
        proof_plan_cli, "read_selection_file", lambda *args, **kwargs: None
    )
    monkeypatch.setattr(ci_proof_evidence, "scratch_dir", lambda *args: tmp_path)
    calls = []

    def verify(api, plan, selection, receipt_root, *, tier, github_context):
        assert selection.read_bytes() == b'{"source_commit":"' + b"a" * 40 + b'"}'
        assert (
            receipt_root / "2" / "proof.json"
        ).read_bytes() == b"retained exact receipt bytes"
        assert tier == "main"
        assert github_context == {"run_id": 41, "run_attempt": 1, "event_name": "push"}
        calls.append(selection)
        return ["required proof did not pass"] if defect == "proof-failed" else []

    monkeypatch.setattr(proof_plan_cli, "verify_selection_file", verify, raising=False)

    class Commands:
        def check_output(self, argv, **kwargs):
            assert argv[:5] == [
                "gh",
                "api",
                "--paginate",
                "--slurp",
                "repos/{owner}/{repo}/actions/runs/41/artifacts?per_page=100",
            ]
            return json.dumps([{"artifacts": artifacts}])

        def run(self, argv, **kwargs):
            assert argv[:2] == ["gh", "api"]
            assert kwargs["capture_output"] is True
            assert (
                kwargs["stderr_capture_path"].parent
                == kwargs["stdout_capture_path"].parent
            )
            assert kwargs["capture_tail_bytes"] == 64 * 1024
            assert kwargs["text"] is False
            identity = int(argv[-1].split("/")[-2])
            if defect is None and identity == 1:
                # Exercise the real guarded binary capture boundary. GitHub is
                # the substituted peer; launch/capture/closure remain real.
                from tools.command_execution import CommandExecutor

                return CommandExecutor.for_file(__file__, stem="MOLT_PYTEST").run(
                    [
                        sys.executable,
                        "-c",
                        "import sys; sys.stdout.buffer.write(bytes.fromhex("
                        + repr(selected_zip.hex())
                        + "))",
                    ],
                    **kwargs,
                )
            kwargs["stdout_capture_path"].write_bytes(
                {1: selected_zip, 2: receipt_zip}[identity]
            )

    result = ci_proof_evidence.verify_run(
        _ci_run(),
        repo_root=tmp_path,
        commands=Commands(),
        read_run=lambda _: _ci_run(attempt=2) if defect == "run-changed" else _ci_run(),
    )
    assert result.status == (
        "verified"
        if defect is None
        else "failed"
        if defect == "proof-failed"
        else "unavailable"
    )
    assert len(calls) == (0 if defect in {"bytes", "unsafe-member"} else 1)
    # Failure retains the original ZIPs and inventory; it does not retry or erase evidence.
    assert result.evidence_dir is not None
    assert (Path(result.evidence_dir) / "inventory.json").is_file()
    assert (Path(result.evidence_dir) / "2.zip").read_bytes() == receipt_zip


def test_ci_verification_refuses_wrong_checkout_before_download(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from tools import proof_plan

    monkeypatch.setattr(proof_plan, "_source_identity", lambda: {"commit": "b" * 40})
    result = ci_proof_evidence.verify_run(
        _ci_run(),
        repo_root=tmp_path,
        commands=None,
        read_run=lambda _: {},
    )
    assert result.status == "unavailable"
    assert "a" * 40 in result.errors[0]
    assert result.evidence_dir is None


def test_main_baseline_skips_the_selected_completed_run(
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture,
) -> None:
    def history(argv):
        assert argv[:3] == ["run", "list", "--branch"]
        return [
            {"databaseId": 42, "status": "in_progress"},
            {"databaseId": 41, "status": "completed"},
            {"databaseId": 40, "status": "completed"},
        ]

    observed = []

    def run(identity):
        observed.append(identity)
        return _ci_run(databaseId=identity, conclusion="failure")

    def reports(current):
        names = ["tests/x.py::known"]
        if current["databaseId"] == 41:
            names.append("tests/x.py::new")
        return [ci_triage.JobReport("unit", tests=dict.fromkeys(names, "failure"))], []

    monkeypatch.setattr(ci_triage, "_gh_json", history)
    monkeypatch.setattr(ci_triage, "_run", run)
    monkeypatch.setattr(ci_triage, "_failed_reports", reports)
    assert ci_triage.main(["41", "--json"]) == 1
    payload = json.loads(capsys.readouterr().out)
    assert observed == [41, 40]
    assert payload["baseline"]["databaseId"] == 40
    assert {item["key"]: item["new"] for item in payload["failures"]} == {
        "tests/x.py::known": False,
        "tests/x.py::new": True,
    }


# A pytest JUnit report in the exact shape `--junit-xml` writes: two refusals
# that differ only in a temporary path and an op index, a child traceback
# wrapped in pytest's AssertionError, a child stderr tail with no error word,
# a timeout, a plain assertion and one passing test.
JUNIT_XML = """<?xml version="1.0" encoding="utf-8"?>
<testsuites><testsuite name="pytest" tests="7" failures="6" errors="0">
<testcase classname="tests.rust.test_rust_target" name="test_abs" time="1">
<failure message="Failed: Compilation failed (exit 1): molt: Preparing build">E   Failed: Compilation failed (exit 1): molt: Preparing build
E   molt: Compiling Python
E   Error: Custom { kind: InvalidData, error: "rejected at /tmp/a1/x.rs op#5 `const`" }
E   Backend compilation failed (exit code 1).</failure></testcase>
<testcase classname="tests.rust.test_rust_target.TestLoops" name="test_while" time="1">
<failure message="Failed: Compilation failed (exit 1)">E   Failed: Compilation failed (exit 1)
E   Error: Custom { kind: InvalidData, error: "rejected at /tmp/b22/y.rs op#17 `const`" }
E   Backend compilation failed (exit code 1).</failure></testcase>
<testcase classname="tests.test_child" name="test_slots" time="1">
<failure message="AssertionError: Traceback (most recent call last):">E       AssertionError: Traceback (most recent call last):
E           File "/tmp/p/child.py", line 25, in &lt;module&gt;
E         TypeError: nonempty __slots__ not supported for subtype of 'int'
E
E       assert 1 == 0
E        +  where 1 = CompletedProcess(returncode=1, stderr='TypeError: x')</failure></testcase>
<testcase classname="tests.test_child" name="test_wasm" time="1">
<failure message="AssertionError: molt: Preparing build">E       AssertionError: molt: Preparing build
E         molt: Generating and linking output
E         wasm-tools 1.262.0 is required from attested toolchain custody
E       assert 2 == 0</failure></testcase>
<testcase classname="tests.cli.test_cli_smoke" name="test_run_json" time="301">
<failure message="Failed: Timeout &gt;300.0s">+++ Timeout +++</failure></testcase>
<testcase classname="tests.cli.test_cli_smoke" name="test_plain[a-1]" time="0">
<failure message="assert 2 is None">E       assert 2 is None</failure></testcase>
<testcase classname="tests.cli.test_cli_smoke" name="test_ok" time="0"/>
</testsuite></testsuites>
"""

JUNIT_LEDGER = """
## Open: CI, harness and release engineering

| ID | Finding | Evidence | Next step |
|----|---------|----------|-----------|
| HF-287 | `tests/rust/test_rust_target.py` fails every case. | x | y |
| HF-586 | Cold CLI sessions time out in `test_run_json`. | x | y |
"""


def test_junit_failures_name_the_child_cause_not_pytest_wrappers() -> None:
    report, total = ci_triage.parse_junit("junit.xml", JUNIT_XML)

    assert total == 7
    assert report.tests == {
        "tests/rust/test_rust_target.py::test_abs": (
            'Error: Custom { kind: InvalidData, error: "rejected at /tmp/a1/x.rs op#5 `const`" }'
        ),
        "tests/rust/test_rust_target.py::TestLoops::test_while": (
            'Error: Custom { kind: InvalidData, error: "rejected at /tmp/b22/y.rs op#17 `const`" }'
        ),
        "tests/test_child.py::test_slots": (
            "TypeError: nonempty __slots__ not supported for subtype of 'int'"
        ),
        "tests/test_child.py::test_wasm": (
            "wasm-tools 1.262.0 is required from attested toolchain custody"
        ),
        "tests/cli/test_cli_smoke.py::test_run_json": "Failed: Timeout >300.0s",
        "tests/cli/test_cli_smoke.py::test_plain[a-1]": "assert 2 is None",
    }


def test_junit_causes_group_across_paths_and_numbers_with_file_owners() -> None:
    report, _ = ci_triage.parse_junit("junit.xml", JUNIT_XML)
    rows = ci_triage.open_ledger_rows(JUNIT_LEDGER)
    items = ci_triage.classify([report], None, rows)
    causes = ci_triage.group_causes(
        items, rows, {"tests/rust/test_rust_target.py", "tests/test_child.py"}
    )

    by_cause = {cause.cause: cause for cause in causes}
    rust = by_cause[
        'Error: Custom { kind: InvalidData, error: "rejected at <path> op#N `const`" }'
    ]
    assert causes[0] is rust
    assert rust.tests == [
        "tests/rust/test_rust_target.py::TestLoops::test_while",
        "tests/rust/test_rust_target.py::test_abs",
    ]
    # The row names the file, not the tests.
    assert rust.owners == ["HF-287"]
    assert rust.files_without_proof_cell == 1
    assert by_cause["Failed: Timeout >Ns"].owners == ["HF-586"]
    assert by_cause["assert N is None"].files_without_proof_cell == 0
    assert len(causes) == 5

    text = ci_triage.render_causes("junit.xml", 7, causes)
    assert text.splitlines()[:4] == [
        "junit.xml: 6 failing of 7 tests, 5 causes",
        '  2 Error: Custom { kind: InvalidData, error: "rejected at <path> op#N `const`" } (HF-287)',
        "    files: tests/rust/test_rust_target.py; 1 without a proof cell",
        "    e.g. tests/rust/test_rust_target.py::TestLoops::test_while",
    ]


def test_junit_mode_refuses_run_selection_and_exits_on_failures(
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture,
    tmp_path: Path,
) -> None:
    report = tmp_path / "junit.xml"
    report.write_text(JUNIT_XML, encoding="utf-8")
    passing = tmp_path / "passing.xml"
    passing.write_text(
        '<testsuites><testsuite><testcase classname="tests.test_a" name="test_ok"/>'
        "</testsuite></testsuites>",
        encoding="utf-8",
    )
    monkeypatch.setattr(ci_triage, "expectation_owners", dict)
    with pytest.raises(SystemExit):
        ci_triage.main(["41", "--junit", str(report)])
    capsys.readouterr()

    assert ci_triage.main(["--junit", str(report), "--json"]) == 1
    payload = json.loads(capsys.readouterr().out)
    assert payload["total"] == 7
    assert sum(len(cause["tests"]) for cause in payload["causes"]) == 6
    assert ci_triage.main(["--junit", str(passing)]) == 0
    assert capsys.readouterr().out.startswith(f"{passing}: 0 failing of 1 tests")


@pytest.mark.parametrize(
    "number,closed,expected",
    [
        (errno.EAGAIN, True, True),
        (errno.ENOMEM, True, True),
        (errno.EAGAIN, False, False),
        (errno.ENOENT, True, False),
    ],
)
def test_infrastructure_retry_requires_no_child_and_closed_resource_failure(
    number, closed, expected
):
    from molt.process_spawn import ProcessLaunchError

    failure = ProcessLaunchError(["python", "-c", "pass"], OSError(number, "refused"))
    failure.cleanup_closed = closed
    record = {"status": "failure", "launch_failure": failure.json_payload()}
    classification = ci_triage.classify_infrastructure_failure(record)
    assert (
        classification is ci_triage.InfrastructureClassification.LAUNCH_RESOURCE
    ) is expected
    for mixed in (
        {"guard_outcome": {"child_returncode": 1}},
        {"child_returncode": 1},
        {"timed_out": True},
        {"cancelled_by_global_stop": True},
    ):
        assert (
            ci_triage.classify_infrastructure_failure({**record, **mixed})
            is ci_triage.InfrastructureClassification.NOT_RETRYABLE
        )
