from __future__ import annotations

import json
import os
from copy import deepcopy
from pathlib import Path

import pytest

from tests import runtime_descendant_test_support as support
from tools import runtime_descendant_receipts as descendants

LIB_OWNERS = [support.TRAP, support.COLD]
TRACE_OWNERS = [support.TRACE_CALLARGS, support.TRACE_BIND_IC, support.TRACE_BIND_META]


def lib_receipt(tmp_path: Path, owners=LIB_OWNERS, **options):
    if any(owner in support.RESOURCE_OWNERS for owner in owners):
        image = support.make_image(
            tmp_path, "resource_enforcement-0123456789abcdef.exe"
        )
        records = support.family_records(image, owners)
        children = [f"{owner}_child" for owner in owners]
        receipt = support.resource_receipt(
            tmp_path / "receipts",
            image,
            [*owners, *children],
            records,
            statuses={child: "ignored" for child in children},
            **options,
        )
        return receipt, records
    image = support.make_image(tmp_path)
    tests = ["ordinary::parallel_case", support.TRAP_CHILD, *owners]
    records = support.family_records(image, owners)
    receipt = support.binary_receipt(
        tmp_path / "receipts", image, tests, records, **options
    )
    return receipt, records


def verify(receipt, **options):
    return descendants.verify_receipt(receipt, **options)


def test_repeated_retention_verifies_existing_payload_without_staging(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import file_publication
    from tools.proof_queue_pkg import custody_cas

    source = tmp_path / "observed"
    source.write_bytes(b"executed program")
    root = tmp_path / "run"
    first = descendants.retain_file(source, root)

    def unexpected_clone(source: Path, destination: Path) -> None:
        pytest.fail(f"restaged already-retained bytes from {source} to {destination}")

    monkeypatch.setattr(file_publication, "clone_file", unexpected_clone)
    assert descendants.retain_file(source, root) == first
    retained = descendants.retained_file(first, root=root)
    assert retained.read_bytes() == b"executed program"
    original_mode = retained.stat().st_mode
    retained.chmod(0o644)
    retained.write_bytes(b"modified program")
    retained.chmod(original_mode)
    with pytest.raises(ValueError, match="digest changed"):
        descendants.retain_file(source, root)
    assert custody_cas.parse_file_ref(first).path == str(retained)


def test_repeated_retention_rechecks_the_source_after_cache_admission(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tools.proof_queue_pkg import custody_cas

    source = tmp_path / "observed"
    source.write_bytes(b"original program")
    root = tmp_path / "run"
    descendants.retain_file(source, root)
    verify = custody_cas.verify_file_ref

    def mutate_after_verification(
        record: dict[str, object], *, expected_root: Path
    ) -> None:
        verify(record, expected_root=expected_root)
        source.write_bytes(b"replacement program")

    monkeypatch.setattr(custody_cas, "verify_file_ref", mutate_after_verification)
    with pytest.raises(ValueError, match="proof custody source changed"):
        descendants.retain_file(source, root)


def test_validator_roster_matches_the_owning_rust_call_sites() -> None:
    roster = {
        (owner, mode): (
            spec.role,
            [
                "--exact",
                spec.child,
                *(["--ignored"] if spec.ignored else []),
                *support.SERIAL,
            ],
            spec.modes[mode].exit_code,
            spec.modes[mode].completes,
        )
        for owner, spec in descendants.OWNERS.items()
        for mode in spec.modes
    }
    assert roster == {
        key: (value["role"], value["args"], value["exit_code"], value["completes"])
        for key, value in support.CONTRACT.items()
    }


@pytest.mark.parametrize(
    ("owners", "children"),
    [
        (LIB_OWNERS, 2),
        ([support.EXIT], 2),
        (TRACE_OWNERS, 3),
        (support.RESOURCE_OWNERS, 4),
        ([support.TRANSACTION], 9),
        ([support.LIFECYCLE], 5),
        ([support.DISCOVERY], 1),
        ([support.ISOLATE_OWNER], 3),
        ([support.THREAD_ADMISSION], 21),
        ([support.ABI_MALFORMED_HOOKS], 1),
        ([support.ABI_MISSING_TEXT], 1),
        ([support.IO_CUSTODY], 8),
        ([support.FOREIGN_CUSTODY], 1),
        ([support.ROOT_CUSTODY], 7),
        ([support.EXIT_CUSTODY], 1),
    ],
    ids=[
        "parallel-trap-cold",
        "isolated-exit-both-leases",
        "trace-image",
        "resource-startup",
        "terminal-transaction",
        "lifecycle-ffi",
        "discovery-diagnostic",
        "isolated-heap-retirement",
        "native-thread-admission",
        "abi-malformed-first-hooks",
        "abi-missing-text-allocators",
        "io-return-custody",
        "foreign-return-custody",
        "root-foreign-custody",
        "exit-compiled-custody",
    ],
)
def test_completed_owners_with_bound_children_verify(tmp_path, owners, children):
    receipt, _ = lib_receipt(tmp_path, owners)
    assert verify(receipt, receipt_root=tmp_path / "receipts") == {
        "status": "verified",
        "children": children,
        "coordinate_authority": "unavailable",
    }


def test_unrelated_binary_is_not_engaged_even_without_evidence(tmp_path):
    image = support.make_image(tmp_path, "unrelated-0123456789abcdef.exe")
    receipt = support.binary_receipt(tmp_path / "receipts", image, ["ordinary"], [])
    assert verify(receipt) is None
    fake = {
        "test_results": [{"identity": "ordinary", "status": "pass"}],
        "executions": [{"argv": ["missing"], "stdout_evidence": None}],
    }
    assert verify(fake) is None


@pytest.mark.parametrize("owner, mode", list(support.CONTRACT))
def test_every_mandatory_child_is_derived_from_completed_owner_rows(
    tmp_path, owner, mode
):
    owners = [owner]
    resource = owner in support.RESOURCE_OWNERS
    image = (
        support.make_image(tmp_path, "resource_enforcement-0123456789abcdef.exe")
        if resource
        else support.make_image(tmp_path)
    )
    records = support.family_records(image, owners)
    removed = next(row for row in records if row["mode"] == mode)
    records.remove(removed)
    receipt = (support.resource_receipt if resource else support.binary_receipt)(
        tmp_path / "receipts", image, ["ordinary", *owners], records
    )
    with pytest.raises(descendants.DescendantEvidenceError, match="missing mandatory"):
        verify(receipt)
    assert (removed["parent_test"], removed["mode"]) in support.CONTRACT


def test_absent_prefixes_cannot_bypass_the_completed_owner_roster(tmp_path):
    receipt, _ = lib_receipt(tmp_path)
    support.republish(receipt, "stderr", "")
    with pytest.raises(descendants.DescendantEvidenceError, match="missing mandatory"):
        verify(receipt)


def test_forged_saved_rows_are_rederived_from_the_full_parent_capture(tmp_path):
    receipt, _ = lib_receipt(tmp_path)
    support.republish(receipt, "stderr", "")
    receipt["test_results"] = [
        {"identity": "ordinary::parallel_case", "status": "pass"}
    ]
    receipt["runtime_descendants"] = {"status": "verified", "children": 2}
    with pytest.raises(descendants.DescendantEvidenceError, match="disagree"):
        verify(receipt)


def test_failed_owner_needs_no_child_but_cannot_hide_a_passing_one(tmp_path):
    image = support.make_image(tmp_path)
    records = support.family_records(image, [support.COLD])
    tests = ["ordinary", *LIB_OWNERS]
    statuses = {support.TRAP: "fail"}
    receipt = support.binary_receipt(
        tmp_path / "receipts", image, tests, records, statuses=statuses
    )
    assert verify(receipt)["children"] == 1
    support.republish(receipt, "stderr", "")
    with pytest.raises(descendants.DescendantEvidenceError, match="wasm_abi_exports"):
        verify(receipt)


def test_child_of_an_ignored_or_unrun_owner_is_foreign(tmp_path):
    image = support.make_image(tmp_path)
    records = support.family_records(image, [support.EXIT, support.COLD])
    receipt = support.binary_receipt(
        tmp_path / "receipts", image, ["ordinary", support.COLD], records
    )
    with pytest.raises(
        descendants.DescendantEvidenceError, match="without a completed owner"
    ):
        verify(receipt)


@pytest.mark.parametrize(
    ("change", "message"),
    [
        ("duplicate", "duplicate runtime descendant"),
        ("source", "source identity differs"),
        ("unadmitted_source", "source identity is not admitted"),
        ("image_path", "foreign image"),
        ("image_hash", "foreign image"),
        ("argv_extra", "exact argv"),
        ("argv_image", "exact argv"),
        ("missing_serial", "exact argv"),
        ("parent", "without a completed owner"),
        ("mode", "without a completed owner"),
        ("role", "exact argv"),
        ("child", "exact argv"),
        ("coordinate", "coordinate authority"),
        ("schema", "schema"),
        ("extra_field", "schema"),
        ("missing_field", "schema"),
        ("exit_code", "termination"),
        ("bool_exit", "termination"),
        ("stream_outside_custody", "test-image custody"),
        ("stream_wrong_name", "test-image custody"),
        ("stream_hash", "stream changed"),
        ("stream_size", "stream changed"),
        ("stream_label", "not a descendant capture"),
        ("two_owners", "two owners"),
    ],
)
def test_foreign_or_mutated_child_record_is_rejected(tmp_path, change, message):
    receipt, records = lib_receipt(tmp_path)
    cold = next(row for row in records if row["parent_test"] == support.COLD)
    trap = next(row for row in records if row["parent_test"] == support.TRAP)
    image = Path(cold["executable"])
    if change == "duplicate":
        records.append(deepcopy(cold))
    elif change == "source":
        cold["source_identity"] = {**support.SOURCE, "head": "foreign"}
    elif change == "unadmitted_source":
        receipt["source_identity"] = None
        for row in records:
            row["source_identity"] = None
    elif change == "image_path":
        foreign = image.with_name("other-0123456789abcdef.exe")
        foreign.write_bytes(image.read_bytes())
        cold["executable"] = str(foreign)
    elif change == "image_hash":
        cold["executable_sha256"] = "0" * 64
    elif change == "argv_extra":
        cold["argv"].append("--include-ignored")
    elif change == "argv_image":
        cold["argv"][0] = str(image.with_name("other.exe"))
    elif change == "missing_serial":
        cold["argv"].remove("--test-threads=1")
    elif change == "parent":
        cold["parent_test"] = "wasm_abi_exports::tests::other"
    elif change == "mode":
        cold["mode"] = "warm"
    elif change == "role":
        cold["role"] = "pending-success-trap"
    elif change == "child":
        cold["child_test"] = support.TRAP_CHILD
    elif change == "coordinate":
        cold["coordinate_authority"] = {"python": "3.14"}
    elif change == "schema":
        cold["schema"] = "molt.runtime-descendant.v0"
    elif change == "extra_field":
        cold["python_minor"] = "3.13"
    elif change == "missing_field":
        del cold["termination"]
    elif change == "exit_code":
        cold["termination"] = {"kind": "exit", "code": 101}
    elif change == "bool_exit":
        cold["termination"] = {"kind": "exit", "code": False}
    elif change == "stream_outside_custody":
        outside = support.publish(tmp_path / "outside" / "stdout.log", "x")
        cold["stdout"] = outside
    elif change == "stream_wrong_name":
        path = Path(cold["stdout"]["path"])
        renamed = path.with_name("stderr.log.bak")
        renamed.write_bytes(path.read_bytes())
        cold["stdout"]["path"] = str(renamed)
    elif change == "stream_hash":
        cold["stdout"]["sha256"] = "0" * 64
    elif change == "stream_size":
        cold["stdout"]["bytes"] += 1
    elif change == "stream_label":
        (Path(cold["stdout"]["path"]).parent / "artifact-label.txt").write_text(
            "other", encoding="utf-8"
        )
    elif change == "two_owners":
        cold["stderr"] = deepcopy(trap["stderr"])
    support.republish(receipt, "stderr", support.records_text(records))
    with pytest.raises(descendants.DescendantEvidenceError, match=message):
        verify(receipt)


def test_both_shutdown_modes_need_their_own_retained_streams(tmp_path):
    image = support.make_image(tmp_path)
    no_lease, lease = support.family_records(image, [support.EXIT])
    # Supply both literal proof markers so this control reaches the independent
    # shared-stream-owner check rather than failing mode binding first.
    stdout_path = Path(no_lease["stdout"]["path"])
    no_lease["stdout"] = support.publish(
        stdout_path,
        stdout_path.read_text(encoding="utf-8")
        + "shutdown callbacks verified before process exit: lease\n",
    )
    lease["stdout"] = deepcopy(no_lease["stdout"])
    lease["stderr"] = deepcopy(no_lease["stderr"])
    receipt = support.binary_receipt(
        tmp_path / "receipts", image, [support.EXIT], [no_lease, lease]
    )
    with pytest.raises(descendants.DescendantEvidenceError, match="share one owner"):
        verify(receipt)


@pytest.mark.parametrize(
    ("owner", "stream", "text", "message"),
    [
        (
            support.EXIT,
            "stdout",
            f"\nrunning 1 test\ntest {support.EXIT} ... ",
            "lacks",
        ),
        (support.TRAP, "stderr", "thread panicked\n", "lacks"),
        (support.TRACE_BIND_IC, "stderr", "[molt callargs] new\n", "lacks"),
        (
            support.COLD,
            "stdout",
            f"\nrunning 1 test\ntest {support.COLD} ... ",
            "one-test",
        ),
        (
            support.COLD,
            "stdout",
            support.CONTRACT[(support.COLD, "cold")]["stdout"]
            .replace("1 passed; 0 failed", "0 passed; 1 failed")
            .replace("... ok", "... FAILED")
            .replace("result: ok", "result: FAILED"),
            "one-test",
        ),
        (
            support.TRAP,
            "stdout",
            "\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; finished in 0.00s\n",
            "selected test",
        ),
        (
            support.EXIT,
            "stdout",
            support.CONTRACT[(support.COLD, "cold")]["stdout"].replace(
                support.COLD, support.EXIT
            )
            + "shutdown callbacks verified before process exit\n",
            "selected test",
        ),
    ],
    ids=[
        "exit-without-callback-completion",
        "trap-without-intentional-trap",
        "trace-without-its-own-log",
        "cold-without-summary",
        "cold-failed",
        "trap-filtered-nothing",
        "exit-returned-to-libtest",
    ],
)
def test_child_semantics_come_from_its_own_retained_streams(
    tmp_path, owner, stream, text, message
):
    image = support.make_image(tmp_path)
    records = support.family_records(image, [owner])
    for record in records:
        published = support.publish(Path(record[stream]["path"]), text)
        record[stream] = published
    receipt = support.binary_receipt(
        tmp_path / "receipts", image, ["ordinary", owner], records
    )
    with pytest.raises(descendants.DescendantEvidenceError, match=message):
        verify(receipt)


@pytest.mark.parametrize("minor", ["3.12", "3.13", "3.14", "3.15"])
def test_requested_python_minor_fails_closed_without_minor_authority(tmp_path, minor):
    receipt, _ = lib_receipt(tmp_path)
    with pytest.raises(descendants.DescendantEvidenceError, match="minor authority"):
        verify(receipt, required_minor=minor)
    image = support.make_image(tmp_path / "unrelated", "unrelated-0123456789abcdef.exe")
    unrelated = support.binary_receipt(
        tmp_path / "unrelated-receipts", image, ["x"], []
    )
    with pytest.raises(descendants.DescendantEvidenceError, match="minor authority"):
        verify(unrelated, required_minor=minor)


@pytest.mark.parametrize(
    ("termination", "admitted"),
    [
        ({"kind": "signal", "signal": 6}, {"posix"}),
        ({"kind": "windows-exception", "code": 0xC0000409}, {"nt"}),
        ({"kind": "exit", "code": -1073740791}, set()),
        ({"kind": "exit", "code": 0xC0000409}, set()),
        ({"kind": "exit", "code": 101}, set()),
        ({"kind": "exit", "code": 134}, set()),
        ({"kind": "signal", "signal": 11}, set()),
        ({"kind": "windows-exception", "code": 0xC0000005}, set()),
    ],
)
def test_abort_termination_stays_typed_per_platform(tmp_path, termination, admitted):
    receipt, records = lib_receipt(tmp_path)
    trap = next(row for row in records if row["parent_test"] == support.TRAP)
    trap["termination"] = termination
    support.republish(receipt, "stderr", support.records_text(records))
    for platform in ("posix", "nt"):
        if platform in admitted:
            assert verify(receipt, platform=platform)["children"] == 2
        else:
            with pytest.raises(
                descendants.DescendantEvidenceError, match="termination"
            ):
                verify(receipt, platform=platform)


@pytest.mark.parametrize(
    ("change", "message"),
    [
        ("parent_stdout_bytes", "stdout capture changed"),
        ("parent_stderr_bytes", "stderr capture changed"),
        ("descendant_bytes", "custody file"),
        ("incomplete_success", "complete re-derived"),
        ("foreign_loader_root", "loader's custody root"),
        ("capture_outside_custody", "escaped receipt custody"),
        ("record_on_stdout", "canonical stderr"),
        ("image_changed", "custody file"),
        ("baseline_image", "did not run the receipt image"),
    ],
)
def test_promotion_reopens_raw_parent_and_descendant_evidence(
    tmp_path, change, message
):
    receipt, records = lib_receipt(tmp_path)
    execution = receipt["executions"][0]
    stdout = Path(execution["stdout_evidence"])
    root = tmp_path / "receipts"
    if change == "parent_stdout_bytes":
        stdout.write_bytes(stdout.read_bytes() + b"mutation\n")
    elif change == "parent_stderr_bytes":
        path = Path(execution["stderr_evidence"])
        path.write_bytes(path.read_bytes() + b"mutation\n")
    elif change == "descendant_bytes":
        support.corrupt_retained_file(receipt, Path(records[0]["stderr"]["path"]))
    elif change == "incomplete_success":
        text = stdout.read_text(encoding="utf-8").split("test result:")[0]
        support.republish(receipt, "stdout", text)
    elif change == "foreign_loader_root":
        root = tmp_path / "other-receipts"
    elif change == "capture_outside_custody":
        moved = tmp_path / "elsewhere" / stdout.name
        moved.parent.mkdir()
        moved.write_bytes(stdout.read_bytes())
        execution["stdout_evidence"] = str(moved)
    elif change == "record_on_stdout":
        support.republish(
            receipt,
            "stdout",
            stdout.read_text(encoding="utf-8") + support.records_text(records[:1]),
        )
    elif change == "image_changed":
        image = Path(receipt["executable_resolved"])
        support.corrupt_retained_file(receipt, image)
    elif change == "baseline_image":
        execution["argv"][0] = str(tmp_path / "other.exe")
    with pytest.raises(descendants.DescendantEvidenceError, match=message):
        verify(receipt, receipt_root=root)


def test_complete_captures_beyond_the_receipt_tail_are_read(tmp_path):
    receipt, records = lib_receipt(tmp_path)
    tests = [row["identity"] for row in receipt["test_results"]]
    noise = "".join(f"noise line {index:05d} {'x' * 64}\n" for index in range(2_000))
    support.republish(receipt, "stdout", noise + support.transcript(tests))
    support.republish(receipt, "stderr", noise + support.records_text(records) + noise)
    assert Path(receipt["executions"][0]["stderr_evidence"]).stat().st_size > 16_384 * 8
    assert verify(receipt)["children"] == 2


def test_malformed_record_line_is_rejected_not_skipped(tmp_path):
    receipt, records = lib_receipt(tmp_path)
    text = support.records_text(records) + f"{support.PREFIX}{{not json\n"
    support.republish(receipt, "stderr", text)
    with pytest.raises(descendants.DescendantEvidenceError, match="malformed"):
        verify(receipt)
    duplicate_key = json.dumps(records[0])[:-1] + ', "mode": "cold"}'
    support.republish(receipt, "stderr", f"{support.PREFIX}{duplicate_key}\n")
    with pytest.raises(descendants.DescendantEvidenceError, match="malformed"):
        verify(receipt)


def test_receipt_outcome_reports_failure_without_raising(tmp_path):
    receipt, _ = lib_receipt(tmp_path)
    support.republish(receipt, "stderr", "")
    outcome = descendants.receipt_outcome(receipt)
    assert outcome is not None
    assert outcome["status"] == "failed"
    assert "missing mandatory" in outcome["error"]
    assert outcome["coordinate_authority"] == "unavailable"


@pytest.mark.skipif(os.name != "nt", reason="Windows verbatim path spelling")
def test_windows_verbatim_producer_paths_bind_the_same_image(tmp_path):
    receipt, records = lib_receipt(tmp_path)
    for record in records:
        record["executable"] = "\\\\?\\" + record["executable"]
        record["stdout"]["path"] = "\\\\?\\" + record["stdout"]["path"]
        record["stderr"]["path"] = "\\\\?\\" + record["stderr"]["path"]
    support.republish(receipt, "stderr", support.records_text(records))
    assert verify(receipt)["children"] == 2


@pytest.mark.parametrize(
    ("mode", "termination"),
    [
        ("init", {"kind": "exit", "code": 1}),
        ("shutdown", {"kind": "exit", "code": 1}),
        ("exit", {"kind": "exit", "code": 0}),
        ("exit", {"kind": "exit", "code": True}),
        ("exit", {"kind": "exit", "code": 1.0}),
        ("exit", {"kind": "signal", "signal": 6}),
        ("exit", {"kind": "windows-exception", "code": 0xC0000409}),
    ],
)
def test_lifecycle_modes_require_exact_typed_termination(tmp_path, mode, termination):
    receipt, records = lib_receipt(tmp_path, owners=[support.LIFECYCLE])
    next(row for row in records if row["mode"] == mode)["termination"] = termination
    support.republish(receipt, "stderr", support.records_text(records))
    with pytest.raises(descendants.DescendantEvidenceError, match="termination"):
        verify(receipt)


@pytest.mark.parametrize("mode", ["init", "shutdown", "exit"])
def test_lifecycle_modes_keep_their_actual_completion_contract(tmp_path, mode):
    receipt, records = lib_receipt(tmp_path, owners=[support.LIFECYCLE])
    row = next(record for record in records if record["mode"] == mode)
    prefix = f"\nrunning 1 test\ntest {support.LIFECYCLE} ... "
    text = prefix if mode != "exit" else support.transcript([support.LIFECYCLE])
    row["stdout"] = support.publish(Path(row["stdout"]["path"]), text)
    support.republish(receipt, "stderr", support.records_text(records))
    with pytest.raises(
        descendants.DescendantEvidenceError,
        match="one-test completion|before terminating inside it",
    ):
        verify(receipt)


@pytest.mark.parametrize(
    ("owner", "left", "right", "stream"),
    [
        (support.TRANSACTION, "prior", "cleanup", "stdout"),
        (support.TRANSACTION, "ordinary", "ordinary-return", "stdout"),
        (support.LIFECYCLE, "init", "shutdown", "stderr"),
        (support.EXIT, "no-lease", "lease", "stdout"),
        (support.ISOLATE_OWNER, "failed", "thread-state", "stdout"),
        (support.THREAD_ADMISSION, "delayed-isolate", "delayed-shared", "stdout"),
        (
            support.THREAD_ADMISSION,
            "spawn-failure-shared",
            "spawn-failure-bytes",
            "stdout",
        ),
        (
            support.THREAD_ADMISSION,
            "shared-payload-panic",
            "shared-cleanup-panic",
            "stdout",
        ),
        (
            support.THREAD_ADMISSION,
            "shared-cleanup-panic",
            "process-service-timeout",
            "stdout",
        ),
    ],
)
def test_same_child_modes_cannot_exchange_valid_retained_output(
    tmp_path, owner, left, right, stream
):
    image = support.make_image(tmp_path)
    records = support.family_records(image, [owner])
    by_mode = {record["mode"]: record for record in records}
    # Keep both genuine streams, their hashes, owners, complete roster, exact
    # child argv and equal termination. Only the claimed mode is exchanged.
    by_mode[left]["mode"], by_mode[right]["mode"] = right, left
    receipt = support.binary_receipt(tmp_path / "receipts", image, [owner], records)
    with pytest.raises(
        descendants.DescendantEvidenceError, match=f"descendant {stream} lacks"
    ):
        verify(receipt)


def test_mode_specific_proof_matches_each_literal_child_contract():
    expected = {
        (support.TRANSACTION, mode): (
            (f"transaction outcome and custody verified: {mode}\n",),
            (
                "molt runtime lifecycle failed: native owners survived the last callback drain before class retirement\n",
            )
            if mode in {"ordinary", "ordinary-return"}
            else (
                "molt runtime lifecycle failed: injected shutdown drain C extension cleanup panic\n",
            )
            if mode not in {"body-only", "healthy"}
            else (),
        )
        for mode in (
            "prior",
            "cleanup",
            "both",
            "cold-both",
            "body-only",
            "ordinary",
            "ordinary-return",
            "reentry",
            "healthy",
        )
    }
    expected.update(
        {
            (support.ABI_MALFORMED_HOOKS, "malformed-first-install"): (
                ("malformed-first-install-refused\n",),
                (),
            ),
            (support.ABI_MISSING_TEXT, "missing-text-allocators"): (
                ("missing-text-allocators-refused\n",),
                (),
            ),
            (support.EXIT, "no-lease"): (
                ("shutdown callbacks verified before process exit: no-lease\n",),
                (),
            ),
            (support.EXIT, "lease"): (
                ("shutdown callbacks verified before process exit: lease\n",),
                (),
            ),
            (support.LIFECYCLE, "init"): (
                (),
                (
                    "molt runtime lifecycle failed: injected unpublished runtime init panic\n",
                ),
            ),
            (support.LIFECYCLE, "shutdown"): (
                (),
                (
                    "molt runtime lifecycle failed: injected shutdown drain C extension cleanup panic\n",
                ),
            ),
            (support.LIFECYCLE, "exit"): (
                (),
                (
                    "molt runtime lifecycle failed: injected shutdown drain C extension cleanup panic\n",
                ),
            ),
            (support.LIFECYCLE, "shutdown-thread-state"): (
                ("lifecycle thread-state retention verified: shutdown-thread-state\n",),
                (
                    "molt runtime lifecycle failed: injected thread-state finalizer panic\n",
                ),
            ),
            (support.LIFECYCLE, "exit-thread-state"): (
                ("lifecycle thread-state failure armed: exit-thread-state\n",),
                (
                    "molt runtime lifecycle failed: injected thread-state finalizer panic\n",
                ),
            ),
        }
    )
    expected[(support.DISCOVERY, "render-and-drain")] = (
        ("discovery diagnostic final drain verified\n",),
        (
            "[molt-cpython-abi] PyErr_Print: discovery exception custody\n",
            "[molt-cpython-abi] PyErr_Print: \\ud800\n",
            '===MOLT_DISCOVERY_EXC: pending exception value = "discovery exception custody"\n',
            "===MOLT_DISCOVERY_EXC: no pending exception on NULL return",
        ),
    )
    # Literal Rust child contracts from concurrency/isolates.rs. Keep this
    # independent of the validator's Outcome construction and fixture streams.
    for mode in ("successful", "failed", "thread-state"):
        expected[(support.ISOLATE_OWNER, mode)] = (
            (f"isolate owner lifetime verified: {mode}\n",),
            (
                "MOLT_ISOLATE_TEARDOWN_PANIC: retaining failed isolate at",
                "molt runtime shutdown refused: 1 active execution lease(s) remain live\n",
            )
            if mode != "successful"
            else (),
        )
    for mode in (
        "delayed-isolate",
        "delayed-shared",
        "cancel-before-start",
        "spawn-failure-shared",
        "spawn-failure-bytes",
        "spawn-failure-isolate",
        "nested-shared",
        "shared-call-identity",
        "shared-payload-panic",
        "shared-cleanup-panic",
        "joined-service-inflight",
        "joined-service-admitted",
        "joined-service-primary",
        "joined-service-isolate",
        "joined-service-partial-start",
    ):
        expected[(support.THREAD_ADMISSION, mode)] = (
            (f"native thread lifetime verified: {mode}\n",),
            (),
        )
    for mode in ("joined-service-failed-join", "joined-service-cleanup-panic"):
        expected[(support.THREAD_ADMISSION, mode)] = (
            (f"native thread lifetime verified: {mode}\n",),
            (
                "molt runtime lifecycle failed: runtime teardown refused: joined service workers failed; origin retained\n",
            ),
        )
    expected.update(
        {
            (support.THREAD_ADMISSION, "joined-service-foreign-c"): (
                ("native thread lifetime verified: joined-service-foreign-c\n",),
                (
                    "runtime teardown refused: foreign retained PyThreadState owners remain live",
                ),
            ),
            (support.THREAD_ADMISSION, "process-service-timeout"): (
                ("native thread lifetime verified: process-service-timeout\n",),
                (
                    "molt runtime lifecycle failed: runtime teardown refused: process workers remain live or failed; origin retained\n",
                ),
            ),
            (support.THREAD_ADMISSION, "joined-service-exit"): (
                (),
                (
                    "molt runtime process exit refused: joined service callback cannot retire its own runtime\n",
                ),
            ),
            (support.THREAD_ADMISSION, "exit-with-pending-isolate"): (
                (),
                (
                    "molt runtime process exit refused: 1 active execution lease(s) remain live\n",
                ),
            ),
            # These owners use their separate panic/trace policies; they have
            # no mode-specific stdout_markers or stderr_markers requirements.
            (support.TRAP, "stale-exception"): ((), ()),
            (support.COLD, "cold"): ((), ()),
            (support.TRACE_CALLARGS, "trace_callargs_child"): ((), ()),
            (support.TRACE_BIND_IC, "trace_call_bind_ic_child"): ((), ()),
            (support.TRACE_BIND_META, "trace_function_bind_meta_child"): ((), ()),
        }
    )
    expected.update(
        {(owner, f"{owner}_child"): ((), ()) for owner in support.RESOURCE_OWNERS}
    )
    for transport in ("stream", "websocket"):
        for operation in ("send", "recv"):
            expected[(support.IO_CUSTODY, f"{transport}:{operation}:restore")] = (
                (),
                (
                    "native IO callback restored\n",
                    "native IO callback public return reached\n",
                    "native IO callback owners retired\n",
                ),
            )
            expected[(support.IO_CUSTODY, f"{transport}:{operation}:detached")] = (
                (),
                ("foreign callback returned with invalid execution custody",),
            )
    expected[(support.FOREIGN_CUSTODY, "missing-restore")] = ((), ())
    for mode in (
        "pyinit",
        "module-traverse",
        "module-clear",
        "module-free",
        "heap-export",
        "heap-release",
        "heap-invalid-view-release",
    ):
        expected[(support.ROOT_CUSTODY, mode)] = ((), ())
    expected[(support.EXIT_CUSTODY, "compiled-callback")] = (
        ("process-exit compiled callback completed\n",),
        (),
    )
    assert set(expected) == set(support.CONTRACT)
    assert set(expected) == {
        (owner, mode)
        for owner, spec in descendants.OWNERS.items()
        for mode in spec.modes
    }
    for (owner, mode), contract in support.CONTRACT.items():
        stdout, stderr = expected[(owner, mode)]
        actual = descendants.OWNERS[owner].modes[mode]
        assert (actual.stdout_markers, actual.stderr_markers) == (stdout, stderr)
        assert all(marker in contract["stdout"] for marker in stdout)
        assert all(marker in contract["stderr"] for marker in stderr)


def test_transaction_mode_prefix_is_not_complete_mode_evidence(tmp_path):
    image = support.make_image(tmp_path)
    records = support.family_records(image, [support.TRANSACTION])
    ordinary = next(row for row in records if row["mode"] == "ordinary")
    ordinary["stdout"] = support.publish(
        Path(ordinary["stdout"]["path"]),
        support.CONTRACT[(support.TRANSACTION, "ordinary-return")]["stdout"],
    )
    receipt = support.binary_receipt(
        tmp_path / "receipts", image, [support.TRANSACTION], records
    )
    with pytest.raises(descendants.DescendantEvidenceError, match="stdout lacks"):
        verify(receipt)


@pytest.mark.parametrize(
    ("stream", "missing"),
    [
        ("stderr", "[molt-cpython-abi] PyErr_Print: discovery exception custody\n"),
        ("stderr", "[molt-cpython-abi] PyErr_Print: \\ud800\n"),
        (
            "stderr",
            '===MOLT_DISCOVERY_EXC: pending exception value = "discovery exception custody"\n',
        ),
        ("stderr", "===MOLT_DISCOVERY_EXC: no pending exception on NULL return\n"),
        ("stdout", "discovery diagnostic final drain verified\n"),
    ],
)
def test_discovery_completion_does_not_replace_original_diagnostic_evidence(
    tmp_path, stream, missing
):
    image = support.make_image(tmp_path, "molt_cext_discovery-0123456789abcdef.exe")
    records = support.family_records(image, [support.DISCOVERY])
    record = records[0]
    # Keep successful libtest completion, rebind the actual stream hash, and
    # remove only one independently required printer or final-drain observation.
    original = support.CONTRACT[(support.DISCOVERY, "render-and-drain")][stream]
    assert missing in original
    record[stream] = support.publish(
        Path(record[stream]["path"]), original.replace(missing, "")
    )
    receipt = support.binary_receipt(
        tmp_path / "receipts", image, [support.DISCOVERY], records
    )
    with pytest.raises(descendants.DescendantEvidenceError, match=f"{stream} lacks"):
        verify(receipt)


@pytest.mark.parametrize(
    ("mode", "wrong_cause"),
    [
        (
            "prior",
            "native owners survived the last callback drain before class retirement",
        ),
        (
            "cleanup",
            "native owners survived the last callback drain before class retirement",
        ),
        (
            "both",
            "native owners survived the last callback drain before class retirement",
        ),
        (
            "cold-both",
            "native owners survived the last callback drain before class retirement",
        ),
        (
            "reentry",
            "native owners survived the last callback drain before class retirement",
        ),
        ("ordinary", "injected shutdown drain C extension cleanup panic"),
        ("ordinary-return", "injected shutdown drain C extension cleanup panic"),
    ],
)
def test_transaction_rejects_resealed_wrong_primary_failure(
    tmp_path, mode, wrong_cause
):
    image = support.make_image(tmp_path)
    records = support.family_records(image, [support.TRANSACTION])
    selected = next(row for row in records if row["mode"] == mode)
    # Keep the exact image, mode marker, exit status, complete roster and valid
    # stream custody. An alternate real lifecycle failure is not this control.
    selected["stderr"] = support.publish(
        Path(selected["stderr"]["path"]),
        f"molt runtime lifecycle failed: {wrong_cause}\n",
    )
    receipt = support.binary_receipt(
        tmp_path / "receipts", image, [support.TRANSACTION], records
    )
    with pytest.raises(descendants.DescendantEvidenceError, match="stderr lacks"):
        verify(receipt)


@pytest.mark.parametrize("change", ["success", "abort", "completed", "missing-refusal"])
def test_pending_native_reservation_process_exit_must_refuse_before_completion(
    tmp_path, change
):
    receipt, records = lib_receipt(tmp_path, owners=[support.THREAD_ADMISSION])
    row = next(
        record for record in records if record["mode"] == "exit-with-pending-isolate"
    )
    if change == "success":
        row["termination"] = {"kind": "exit", "code": 0}
    elif change == "abort":
        row["termination"] = deepcopy(support.ABORT[os.name])
    elif change == "completed":
        row["stdout"] = support.publish(
            Path(row["stdout"]["path"]), support.transcript([support.THREAD_ADMISSION])
        )
    else:
        row["stderr"] = support.publish(Path(row["stderr"]["path"]), "")
    support.republish(receipt, "stderr", support.records_text(records))
    with pytest.raises(
        descendants.DescendantEvidenceError,
        match="termination|before terminating inside it|lacks",
    ):
        verify(receipt)


def test_process_service_timeout_requires_its_retained_owner_diagnostic(tmp_path):
    receipt, records = lib_receipt(tmp_path, owners=[support.THREAD_ADMISSION])
    row = next(
        record for record in records if record["mode"] == "process-service-timeout"
    )
    row["stderr"] = support.publish(
        Path(row["stderr"]["path"]), "unrelated worker timeout\n"
    )
    support.republish(receipt, "stderr", support.records_text(records))
    with pytest.raises(
        descendants.DescendantEvidenceError, match="descendant stderr lacks"
    ):
        verify(receipt)


@pytest.mark.parametrize(
    "mode",
    [
        "joined-service-failed-join",
        "joined-service-cleanup-panic",
        "joined-service-foreign-c",
        "joined-service-exit",
    ],
)
def test_joined_service_failure_requires_retained_owner_diagnostic(tmp_path, mode):
    receipt, records = lib_receipt(tmp_path, owners=[support.THREAD_ADMISSION])
    row = next(record for record in records if record["mode"] == mode)
    row["stderr"] = support.publish(
        Path(row["stderr"]["path"]), "unrelated worker failure\n"
    )
    support.republish(receipt, "stderr", support.records_text(records))
    with pytest.raises(
        descendants.DescendantEvidenceError, match="descendant stderr lacks"
    ):
        verify(receipt)


def test_native_thread_descendant_rejects_forwarded_nested_libtest_banner(tmp_path):
    receipt, records = lib_receipt(tmp_path, owners=[support.THREAD_ADMISSION])
    row = next(record for record in records if record["mode"] == "delayed-isolate")
    # Actual v9 shape: a successful nested inert process inherited the owning
    # child's stdout. Keep valid stream hashes, exit0, exact pass and marker;
    # none can disambiguate the second run banner into one libtest invocation.
    child = support.THREAD_ADMISSION
    row["stdout"] = support.publish(
        Path(row["stdout"]["path"]),
        "\nrunning 1 test\n"
        f"test {child} ... \n"
        "running 1 test\n"
        "native thread lifetime verified: delayed-isolate\n"
        "ok\n\n"
        "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; "
        "1764 filtered out; finished in 0.02s\n\n",
    )
    support.republish(receipt, "stderr", support.records_text(records))
    with pytest.raises(
        descendants.DescendantEvidenceError,
        match=r"\(delayed-isolate\): descendant lacks exact one-test completion; .*multiple-run-banners",
    ):
        verify(receipt)


def test_historical_receipt_survives_cargo_target_rebuild_and_removal(tmp_path):
    import shutil

    receipt, _records = lib_receipt(tmp_path)
    expected = verify(receipt)
    image = Path(receipt["executable_resolved"])
    image.write_bytes(b"next Cargo generation")
    assert verify(receipt) == expected
    shutil.rmtree(image.parent)
    assert verify(receipt) == expected


@pytest.mark.parametrize("mutation", ["missing", "foreign-root", "wrong-source"])
def test_retained_image_requires_explicit_run_and_source_binding(tmp_path, mutation):
    receipt, _records = lib_receipt(tmp_path)
    if mutation == "missing":
        del receipt["retained_files"]
    elif mutation == "foreign-root":
        receipt["retained_root"] = str(tmp_path / "foreign")
    else:
        row = receipt["retained_files"].pop(receipt["executable_resolved"])
        receipt["retained_files"][str(tmp_path / "foreign-image")] = row
    with pytest.raises(descendants.DescendantEvidenceError):
        verify(receipt)


@pytest.mark.parametrize("changed", ["image", "stream"])
def test_retention_refuses_changed_execution_inputs(tmp_path, changed):
    receipt, records = lib_receipt(tmp_path)
    path = Path(
        receipt["executable_resolved"]
        if changed == "image"
        else records[0]["stdout"]["path"]
    )
    path.write_bytes(b"changed after execution admission")
    with pytest.raises(descendants.DescendantEvidenceError, match="changed"):
        descendants.retain_receipt_files(receipt, root=tmp_path / "receipts")


@pytest.mark.parametrize(
    ("mutation", "message"),
    [
        ("missing-later-child", "missing mandatory"),
        ("swap-parent-records", "without a completed owner"),
        ("discovery-record", "discovery is not"),
        ("omit-execution-and-row", "omitted discovered"),
        ("duplicate-execution", "share a capture"),
        ("forged-row", "disagree"),
        ("wrong-exact-test", "exact discovered"),
        ("later-capture-change", "capture changed"),
        ("late-source-drift", "source identity differs"),
        ("late-image-drift", "foreign image"),
        ("discovery-only", "omitted discovered"),
        ("discovery-timeout", "discovery did not complete"),
    ],
)
def test_isolated_resource_evidence_is_bound_to_each_actual_parent(
    tmp_path, mutation, message
):
    receipt, records = lib_receipt(tmp_path, support.RESOURCE_OWNERS)
    last = len(support.RESOURCE_OWNERS)
    if mutation == "missing-later-child":
        support.republish(receipt, "stderr", "", execution_index=last)
    elif mutation == "swap-parent-records":
        support.republish(
            receipt, "stderr", support.records_text([records[-1]]), execution_index=1
        )
        support.republish(
            receipt, "stderr", support.records_text([records[0]]), execution_index=last
        )
    elif mutation == "discovery-record":
        support.republish(receipt, "stderr", support.records_text([records[-1]]))
    elif mutation == "omit-execution-and-row":
        receipt["executions"].pop()
        receipt["test_results"].pop()
    elif mutation == "duplicate-execution":
        receipt["executions"].append(deepcopy(receipt["executions"][-1]))
    elif mutation == "forged-row":
        receipt["test_results"][last - 1]["status"] = "ignored"
    elif mutation == "wrong-exact-test":
        receipt["executions"][last]["argv"][2] = support.RESOURCE_OWNERS[0]
    elif mutation == "later-capture-change":
        Path(receipt["executions"][last]["stderr_evidence"]).write_bytes(b"changed")
    elif mutation in {"late-source-drift", "late-image-drift"}:
        record = deepcopy(records[-1])
        if mutation == "late-source-drift":
            record["source_identity"] = {**support.SOURCE, "head": "other"}
        else:
            record["executable_sha256"] = "0" * 64
        support.republish(
            receipt, "stderr", support.records_text([record]), execution_index=last
        )
    elif mutation == "discovery-only":
        receipt["executions"] = receipt["executions"][:1]
        receipt["test_results"] = []
    else:
        receipt["executions"][0]["timed_out"] = True
    with pytest.raises(descendants.DescendantEvidenceError, match=message):
        verify(receipt)


def test_isolated_resource_retention_covers_later_children_after_original_cleanup(
    tmp_path,
):
    receipt, records = lib_receipt(tmp_path, support.RESOURCE_OWNERS)
    descendants.retain_receipt_files(receipt, root=tmp_path / "receipts")
    image = receipt["executable_resolved"]
    expected = {image}
    for record in records:
        for stream in ("stdout", "stderr"):
            path = Path(record[stream]["path"])
            expected.update((str(path), str(path.parent / "artifact-label.txt")))
    assert set(receipt["retained_files"]) == expected
    # The reader removed the stream directories handed to it.
    assert not any(Path(source).exists() for source in expected - {image})
    Path(image).unlink()
    assert verify(receipt)["children"] == 4
    support.corrupt_retained_file(receipt, Path(records[-1]["stdout"]["path"]))
    with pytest.raises(descendants.DescendantEvidenceError, match="custody file"):
        verify(receipt)


def test_isolated_resource_retention_rejects_mutated_later_parent_capture(tmp_path):
    receipt, _ = lib_receipt(tmp_path, support.RESOURCE_OWNERS)
    Path(receipt["executions"][4]["stderr_evidence"]).write_bytes(b"unbound")
    before = deepcopy(receipt["retained_files"])
    with pytest.raises(descendants.DescendantEvidenceError, match="capture changed"):
        descendants.retain_receipt_files(receipt, root=tmp_path / "receipts")
    assert receipt["retained_files"] == before


def test_failed_resource_owner_does_not_require_a_child_or_hide_passed_siblings(
    tmp_path,
):
    image = support.make_image(tmp_path, "resource_enforcement-0123456789abcdef.exe")
    first, second = support.RESOURCE_OWNERS[:2]
    records = support.family_records(image, [second])
    receipt = support.resource_receipt(
        tmp_path / "receipts",
        image,
        [first, second],
        records,
        statuses={first: "fail"},
    )
    assert verify(receipt)["children"] == 1
    support.republish(receipt, "stderr", "", execution_index=2)
    with pytest.raises(descendants.DescendantEvidenceError, match="missing mandatory"):
        verify(receipt)


def test_budget_exhaustion_preserves_completed_resource_descendants_without_proving_unrun_tests(
    tmp_path,
):
    image = support.make_image(tmp_path, "resource_enforcement-0123456789abcdef.exe")
    first, second = support.RESOURCE_OWNERS[:2]
    records = support.family_records(image, [first])
    receipt = support.resource_receipt(
        tmp_path / "receipts", image, [first, second], records
    )
    receipt["executions"] = receipt["executions"][:2]
    receipt["test_results"] = [{"identity": first, "status": "pass"}]
    receipt["status"] = "failed"
    receipt["returncode"] = 1
    receipt["result_accounting"]["complete"] = False
    receipt["diagnosis"] = {
        "kind": "resource-isolation-timeout",
        "failed_tests": [],
        "unexecuted_tests": [second],
    }
    assert verify(receipt)["children"] == 1
    # The same partial evidence must never become a successful full cohort.
    receipt["status"] = "success"
    with pytest.raises(descendants.DescendantEvidenceError, match="omitted discovered"):
        verify(receipt)
