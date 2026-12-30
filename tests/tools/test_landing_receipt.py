"""Landing receipts and the pre-push hook that requires them (HF-701).

The hook tests install the shipped `.githooks/pre-push` into a real temporary
repository and push to a real bare remote, so the refusal is Git's own.
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import sys
from pathlib import Path

import pytest

import tools.install_git_hooks as ig
from tests.process_guard_common import run_guarded_test_process
from tools import landing_receipt as lr
from tools.molt_dev_try_run import TryRunClock

REPO_ROOT = Path(__file__).resolve().parents[2]
PRE_PUSH = next(h for h in ig.HOOKS if h.name == "pre-push" and not h.retired)


def _git(repo: Path, *args: str, check: bool = True):
    return run_guarded_test_process(
        ["git", "-C", str(repo), *args],
        check=check,
        capture_output=True,
        text=True,
    )


def _out(repo: Path, *args: str) -> str:
    return _git(repo, *args).stdout.strip()


@pytest.fixture
def pushed(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """A checkout with the real hook installed, its remote, and main's base."""
    if os.name == "nt" or shutil.which("uv") is None:
        pytest.skip("the shipped hook launcher needs POSIX sh and uv")
    remote = tmp_path / "remote.git"
    run_guarded_test_process(["git", "init", "--bare", "-q", str(remote)], check=True)
    repo = tmp_path / "repo"
    repo.mkdir()
    run_guarded_test_process(["git", "init", "-q", "-b", "main", str(repo)], check=True)
    for key, value in (("user.name", "Molt Dev"), ("user.email", "dev@molt.test")):
        _git(repo, "config", key, value)
    (repo / ".githooks").mkdir()
    for name in ("pre-push", "molt-hook-launch.sh"):
        shutil.copy(REPO_ROOT / ".githooks" / name, repo / ".githooks" / name)
    # The checker binds the checkout its real path names, so link the live one
    # instead of listing the files it needs.
    (repo / "tools").symlink_to(REPO_ROOT / "tools", target_is_directory=True)
    # The repository is its own common checkout; its environment is this one.
    (repo / ".venv" / "bin").mkdir(parents=True)
    (repo / ".venv" / "bin" / "python").symlink_to(Path(sys.executable))
    (repo / ".gitignore").write_text(".venv/\n", encoding="utf-8")
    _git(repo, "add", ".")
    _git(repo, "commit", "-qm", "base")
    _git(repo, "remote", "add", "origin", str(remote))
    # The base reaches main before the hook exists.
    _git(repo, "push", "-q", "origin", "HEAD:refs/heads/main")
    monkeypatch.setattr(ig, "HOOKS_SOURCE_DIR", repo / ".githooks")
    assert (
        ig.install(
            check=False,
            uninstall=False,
            repo_root=repo,
            hooks=(PRE_PUSH,),
            merge_drivers=(),
        )
        == 0
    )
    base = _out(repo, "rev-parse", "HEAD")
    (repo / "work.txt").write_text("work\n", encoding="utf-8")
    _git(repo, "add", "work.txt")
    _git(repo, "commit", "-qm", "work")
    return repo, remote, base


def _receipt(repo: Path, *, base: str, commit: str) -> Path:
    tree = _out(repo, "rev-parse", f"{commit}^{{tree}}")
    receipt = lr.build_receipt(
        mode="fast",
        base=base,
        tree=tree,
        tested_commit=commit,
        controller="candidate",
        started_at="2026-11-04T00:00:00+00:00",
        gates=[],
    )
    return lr.write_receipt(repo / ".git", receipt)


def _remote_main(remote: Path) -> str:
    return run_guarded_test_process(
        ["git", "--git-dir", str(remote), "rev-parse", "refs/heads/main"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()


def test_main_push_without_a_receipt_is_refused(pushed) -> None:
    repo, remote, base = pushed
    result = _git(repo, "push", "origin", "HEAD:refs/heads/main", check=False)
    assert result.returncode != 0
    assert "no landing receipt for tree" in result.stderr
    assert "land --fast" in result.stderr
    assert _remote_main(remote) == base


def test_a_matching_receipt_admits_the_exact_commit(pushed) -> None:
    repo, remote, base = pushed
    head = _out(repo, "rev-parse", "HEAD")
    path = _receipt(repo, base=base, commit=head)
    # The pinned trunk writer selects commands without backend profiles.
    # Its exact push is authorized, but those gates cannot be replayed.
    record = json.loads(path.read_text(encoding="utf-8"))
    assert record["schema"] == "molt.landing-receipt.v1"
    record["gates"] = [{"command": "build"}]
    selection = (
        b'{"deferred_to_postsubmit": [], "gates": ["build"], "postsubmit_only": []}'
    )
    record["selection_sha256"] = hashlib.sha256(selection).hexdigest()
    path.write_text(json.dumps(record), encoding="utf-8")
    assert lr.read_receipt(repo / ".git", tree=record["tree"], base=base) is None
    _git(repo, "push", "-q", "origin", "HEAD:refs/heads/main")
    assert _remote_main(remote) == head


def test_red_push_checks_relation_against_both_failure_lists(
    pushed: tuple[Path, Path, str],
) -> None:
    repo, remote, base = pushed
    head = _out(repo, "rev-parse", "HEAD")
    path = _receipt(repo, base=base, commit=head)
    record = json.loads(path.read_text(encoding="utf-8"))
    record["status"] = "passed-on-red"
    red = record["red"] = {
        "verdict_commit": base,
        "base_failures": ["a", "b"],
        "candidate_failures": ["a", "b"],
        "change": "unchanged",
    }
    for invalid in (
        {"change": "reduced"},
        {"diagnostic_changes": "diagnostic changed"},
        {"candidate_failures": ["a"]},
        {"candidate_failures": ["a", "c"]},
        {"candidate_failures": ["a", "a"]},
    ):
        path.write_text(
            json.dumps({**record, "red": {**red, **invalid}}), encoding="utf-8"
        )
        assert _git(
            repo, "push", "origin", "HEAD:refs/heads/main", check=False
        ).returncode
        assert _remote_main(remote) == base
    # A changed diagnostic on an unchanged set is a note. It refuses nothing.
    red["diagnostic_changes"] = ["diagnostic changed"]
    path.write_text(json.dumps(record), encoding="utf-8")
    _git(repo, "push", "-q", "origin", "HEAD:refs/heads/main")
    assert _remote_main(remote) == head


def test_a_receipt_for_another_base_is_refused(pushed) -> None:
    repo, remote, base = pushed
    head = _out(repo, "rev-parse", "HEAD")
    _receipt(repo, base=head, commit=head)  # tested on a main that is not the remote's
    result = _git(repo, "push", "origin", "HEAD:refs/heads/main", check=False)
    assert result.returncode != 0
    assert f"on base {base}" in result.stderr
    assert _remote_main(remote) == base


def test_a_commit_the_receipt_does_not_list_is_refused(pushed) -> None:
    repo, remote, base = pushed
    tested = _out(repo, "rev-parse", "HEAD")
    _receipt(repo, base=base, commit=tested)
    # Same tree, another commit: the receipt must name the pushed commit.
    _git(repo, "commit", "--amend", "-qm", "work, reworded")
    result = _git(repo, "push", "origin", "HEAD:refs/heads/main", check=False)
    assert result.returncode != 0
    assert "does not list this commit" in result.stderr
    receipt = lr.read_receipt(
        repo / ".git", tree=_out(repo, "rev-parse", "HEAD^{tree}"), base=base
    )
    assert receipt is not None
    with lr.publication(repo / ".git", receipt, commit=_out(repo, "rev-parse", "HEAD")):
        _git(repo, "push", "-q", "origin", "HEAD:refs/heads/main")
    assert _remote_main(remote) == _out(repo, "rev-parse", "HEAD")


def test_a_landing_of_the_same_tree_waits_for_a_publication_to_end(
    pushed: tuple[Path, Path, str],
) -> None:
    """Equal trees on one base share a receipt path. Another landing's write
    between the publisher's receipt and its push made the hook refuse it."""
    from concurrent.futures import ThreadPoolExecutor

    from molt.custody_layout import landing_receipt_lock

    repo, _, base = pushed
    common = repo / ".git"
    published = _out(repo, "rev-parse", "HEAD")
    tree = _out(repo, "rev-parse", "HEAD^{tree}")
    other = _out(repo, "commit-tree", tree, "-p", base, "-m", "the same tree")
    path = _receipt(repo, base=base, commit=other)
    receipt = json.loads(path.read_bytes())
    update = [f"HEAD {published} refs/heads/main {base}"]
    assert lr.push_refusals(update, cwd=repo)
    with ThreadPoolExecutor(max_workers=3) as pool:
        with lr.publication(common, receipt, commit=published):
            writes = [
                pool.submit(_receipt, repo, base=base, commit=other),
                pool.submit(lr.withdraw, common, tree=tree, base=base),
            ]
            with pytest.raises(TimeoutError):
                writes[0].result(timeout=0.5)
            assert not writes[1].done()
            # A push that hangs stops no landing of another tree.
            another = next(
                name
                for name in (digit * 40 for digit in "0123456789abcdef")
                if landing_receipt_lock(common, tree=name, base=base)
                != landing_receipt_lock(common, tree=tree, base=base)
            )
            free = pool.submit(lr.write_receipt, common, {**receipt, "tree": another})
            assert free.result(timeout=60).is_file()
            assert not lr.push_refusals(update, cwd=repo)
        for write in writes:
            write.result(timeout=60)


def test_other_refs_and_tags_pass_and_a_mixed_push_is_refused(pushed) -> None:
    repo, remote, base = pushed
    _git(repo, "tag", "v-test")
    _git(repo, "push", "-q", "origin", "HEAD:refs/heads/lane/x", "refs/tags/v-test")
    result = _git(
        repo,
        "push",
        "origin",
        "HEAD:refs/heads/lane/y",
        "HEAD:refs/heads/main",
        check=False,
    )
    assert result.returncode != 0
    assert "no landing receipt" in result.stderr
    assert _remote_main(remote) == base
    listed = _out(repo, "ls-remote", "origin", "refs/heads/lane/y")
    assert listed == ""  # a refused pre-push stops the whole push


def test_deleting_main_is_refused(pushed) -> None:
    repo, remote, base = pushed
    result = _git(repo, "push", "origin", ":refs/heads/main", check=False)
    assert result.returncode != 0
    assert "refused deleting main" in result.stderr
    assert _remote_main(remote) == base


def test_push_refusals_reads_each_line(tmp_path: Path) -> None:
    lines = [
        "refs/heads/a 1111 refs/heads/a 2222\n",
        "malformed\n",
        f"refs/heads/main {'0' * 40} refs/heads/main {'1' * 40}\n",
        f"refs/heads/main {'1' * 40} refs/heads/main {'0' * 40}\n",
    ]
    refusals = lr.push_refusals(lines, cwd=tmp_path)
    assert refusals == [
        "malformed pre-push line: 'malformed'",
        "refused deleting main",
        f"refused creating main at {'1' * 40}: main must already exist",
    ]


def test_counts_come_from_libtest_and_pytest_summaries() -> None:
    cargo = (
        "     Running unittests src/lib.rs (target/x/deps/a-1)\n"
        "test result: ok. 12 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out; "
        "finished in 0.10s\n"
        "test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; "
        "finished in 0.01s\n"
    )
    assert lr.counts_from_output(cargo) == {"passed": 15, "failed": 0, "skipped": 2}
    pytest_q = "....s.\n5 passed, 1 skipped, 3 warnings in 4.20s\n"
    assert lr.counts_from_output(pytest_q) == {"passed": 5, "failed": 0, "skipped": 1}
    framed = "===== 7 passed, 1 xfailed in 1.00s =====\n"
    assert lr.counts_from_output(framed) == {"passed": 7, "failed": 0, "skipped": 1}
    assert lr.counts_from_output("All checks passed!\n") is None


def test_receipts_are_keyed_by_tree_and_base_and_written_atomically(
    tmp_path: Path,
) -> None:
    tree, base, commit = "a" * 40, "b" * 40, "c" * 40
    receipt = lr.build_receipt(
        mode="queue",
        base=base,
        tree=tree,
        tested_commit=commit,
        controller=None,
        started_at="t",
        gates=[
            {
                "phase": "static",
                "command": "x",
                "seconds": 1.0,
                "counts": None,
                "log": None,
            }
        ],
    )
    path = lr.write_receipt(tmp_path, receipt)
    assert path == tmp_path / "molt" / "landing-receipts" / f"{tree}.{base}.json"
    assert json.loads(path.read_text(encoding="utf-8"))["commits"] == [commit]
    assert lr.read_receipt(tmp_path, tree=tree, base="d" * 40) is None
    assert [p.name for p in path.parent.iterdir()] == [path.name]
    with pytest.raises(ValueError):
        lr.receipt_path(tmp_path, tree="short", base=base)
    with pytest.raises(ValueError):
        lr.write_receipt(tmp_path, {**receipt, "status": "failed"})
    bad_tree = "f" * 40
    failed = lr.write_receipt(
        tmp_path, {**receipt, "tree": bad_tree, "status": "failed", "failures": ["x"]}
    )
    assert failed.name == f"{bad_tree}.{base}.failed.json"
    assert (
        lr.read_receipt(tmp_path, tree=bad_tree, base=base, allow_interrupted=True)
        is None
    )


def test_old_receipts_retire(tmp_path: Path) -> None:
    receipt = lr.build_receipt(
        mode="fast",
        base="b" * 40,
        tree="a" * 40,
        tested_commit="c" * 40,
        controller=None,
        started_at="t",
        gates=[],
    )
    old = lr.write_receipt(tmp_path, receipt)
    stale = old.stat().st_mtime - (lr.RETENTION_DAYS + 1) * 86400
    os.utime(old, (stale, stale))
    lr.write_receipt(tmp_path, {**receipt, "tree": "e" * 40})
    assert not old.exists()


def test_commit_message_is_projected_from_the_receipt_alone() -> None:
    receipt = lr.build_receipt(
        mode="fast",
        base="b" * 40,
        tree="a" * 40,
        tested_commit="c" * 40,
        controller="candidate",
        started_at="t",
        gates=[
            {
                "phase": "static",
                "command": "python -m ruff check .",
                "seconds": 1.0,
                "counts": None,
                "log": None,
            },
            {
                "phase": "try-run",
                "command": "python tools/check_changed_crate_tests.py --base "
                + "b" * 40,
                "seconds": 90.0,
                "counts": {"passed": 618, "failed": 0, "skipped": 4},
                "log": None,
            },
        ],
        deferred_to_postsubmit=[
            "cargo test --locked --profile release-fast -p molt-backend --lib"
        ],
    )
    message = lr.commit_message("Land the thing (HF-1)", receipt)
    assert message == (
        "Land the thing (HF-1)\n"
        "\n"
        "Landed by molt_dev.py land --fast: tree aaaaaaaaaaaa passed on base\n"
        "  bbbbbbbbbbbb (tested commit cccccccccccc).\n"
        "Static gates: 1 passed.\n"
        "Ran python tools/check_changed_crate_tests.py --base\n"
        "  bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb: 618 passed, 4 skipped.\n"
        "Deferred to postsubmit: cargo test --locked --profile release-fast -p\n"
        "  molt-backend --lib.\n"
        "Receipt: landing-receipts/" + "a" * 40 + "." + "b" * 40 + ".json\n"
    )
    with pytest.raises(ValueError):
        lr.commit_message("two\nlines", receipt)


def test_postsubmit_only_is_recorded_digested_and_counted_not_listed() -> None:
    # Owner 2026-11-06: presubmit runs importers; data readers are left to
    # postsubmit. The receipt names them, they change the selection digest,
    # and the commit message counts them without passing them.
    def receipt(left):
        return lr.build_receipt(
            mode="fast",
            base="b" * 40,
            tree="a" * 40,
            tested_commit="c" * 40,
            controller="candidate",
            started_at="t",
            gates=[
                {
                    "phase": "static",
                    "command": "python -m ruff check .",
                    "seconds": 1.0,
                    "counts": None,
                    "log": None,
                }
            ],
            postsubmit_only=left,
        )

    none, some = receipt(()), receipt(("tests/test_a.py", "tests/test_b.py::test_c"))
    assert none["postsubmit_only"] == []
    assert some["postsubmit_only"] == ["tests/test_a.py", "tests/test_b.py::test_c"]
    assert none["selection_sha256"] != some["selection_sha256"]
    message = lr.commit_message("Land a change", some)
    assert "Left to postsubmit: 2 data-reader test file(s)" in message
    assert "tests/test_a.py" not in message
    assert "Left to postsubmit" not in lr.commit_message("Land a change", none)


@pytest.mark.parametrize("reason", [lr.ApprovalReason.BUDGET, "no-shrink"])
def test_compiler_approval_is_one_exact_change_with_a_closed_pair(
    pushed: tuple[Path, Path, str], reason: str
) -> None:
    from tools.finding_status import LEDGER_PATH
    from tools.landing_verdicts import (
        Decision,
        FailureId,
        Outcome,
        Unit,
        _approved_comparison,
    )
    from tools.molt_dev_policy import FailureKind, GateConfig, red_test_gates

    repo, _, initial = pushed
    ledger = repo / LEDGER_PATH
    ledger.parent.mkdir(parents=True)
    ledger.write_text("## Open\n", encoding="utf-8")
    _git(repo, "add", str(LEDGER_PATH))
    _git(repo, "commit", "-qm", "no approval")
    empty = _out(repo, "rev-parse", "HEAD")
    (repo / "runtime").mkdir()
    (repo / "runtime/lib.rs").write_text("fn f() {}\n", encoding="utf-8")
    _git(repo, "add", "runtime/lib.rs")
    _git(repo, "commit", "-qm", "compiler fix")
    source = _out(repo, "rev-parse", "HEAD")
    with pytest.raises(ValueError):
        lr.OwnerApproval.read(repo, empty, source, "HF-123")
    defect, control = "tests/test_a.py::test_bad", "tests/test_a.py::test_good"
    tests = (defect, control)
    facts = dict(
        source=source,
        date="2026-12-21",
        quote="I approve this compiler fix",
        change="solve module bindings",
        reason=reason,
        defect=defect,
        tests=tests,
    )
    _git(repo, "checkout", "-q", "--detach", empty)
    ledger.write_text(
        "## Open\n| HF-123 | Solver | Owner forced landing (fundamental compiler fix) `"
        + json.dumps(facts)
        + "` |\n",
        encoding="utf-8",
    )
    _git(repo, "commit", "-qam", "approve")
    base = _out(repo, "rev-parse", "HEAD")
    _git(repo, "checkout", "-q", "--detach", source)
    _git(repo, "merge", "--no-ff", "-qm", "merge approval", base)
    head = _out(repo, "rev-parse", "HEAD")
    # A new row on this side cannot authorize itself.
    with pytest.raises(ValueError):
        lr.OwnerApproval.read(repo, empty, head, "HF-123")
    with pytest.raises(ValueError):
        lr.OwnerApproval.read(repo, base, initial, "HF-123")
    with pytest.raises(ValueError):
        lr.OwnerApproval.read(repo, head, head, "HF-123")
    if reason == "no-shrink":
        # A historical grant for equal failures cannot authorize a partial run.
        with pytest.raises(ValueError, match="no-shrink"):
            lr.OwnerApproval.read(repo, base, head, "HF-123")
        return
    grant = lr.OwnerApproval.read(repo, base, head, "HF-123")
    (gate,) = red_test_gates(
        tests, GateConfig.load(REPO_ROOT / "tools/proof_plan.toml")
    )

    def observation(*failed: str, cell: str = "x86") -> Unit:
        return Unit(
            gate,
            cell,
            frozenset(FailureId(FailureKind.TEST, n, cell, "error") for n in failed),
            frozenset(tests) - set(failed),
        )

    prior = [observation(defect)]
    host = "molt-gate"

    def evidence(commit: str, side: str) -> Path:
        path = (
            repo.parent / commit / host / "landing" / ("20261222T012345Z-" + side * 32)
        )
        path.mkdir(parents=True)
        return path

    left, right = evidence(base, "b"), evidence(head, "c")

    def compare(after: list[Unit]) -> Decision:
        return _approved_comparison(
            grant,
            prior,
            after,
            base=base,
            head=head,
            base_runs=[(left, host)],
            candidate_runs=[(right, host)],
        )

    assert compare([observation()]).outcome is Outcome.UNDECIDED
    for path, commit in ((left, base), (right, head)):
        (path / "receipt.json").write_text(
            json.dumps(
                {
                    "source_commit": commit,
                    "status": "failure" if commit == base else "success",
                    "deferred": [],
                }
            ),
            encoding="utf-8",
        )
    for after in (
        [],
        [observation(control)],
        [observation(cell="arm")],
        [observation(defect)],
    ):
        assert compare(after).outcome is not Outcome.LANDED
    decision = compare([observation()])
    assert decision.forced
    tree = _out(repo, "rev-parse", "HEAD^{tree}")
    common = repo / ".git"
    prior_record = lr.build_receipt(
        mode="fast",
        base=base,
        tree=tree,
        tested_commit=head,
        controller="pinned:controller",
        started_at="now",
        gates=[],
        status=lr.ReceiptStatus.FAILED,
        failures=["incomplete"],
    )

    def proof() -> str:
        return lr.refusal_proof(common, tree=tree, base=base, reason=grant.reason)

    for bad in (
        {},
        {"comparison_refusal": "undecided"},
        {"comparison_refusal": reason, "base": initial},
    ):
        lr.write_receipt(common, {**prior_record, **bad})
        with pytest.raises(ValueError):
            proof()
    prior_record["comparison_refusal"] = reason
    lr.write_receipt(common, prior_record)
    decision.forced["prior_receipt_sha256"] = proof()
    # A later try can end in its wait, fail, or refuse again on this merge.
    # None of them replaces the refusal that waits for the owner.
    for later in ({}, {"comparison_refusal": reason}):
        ended = {k: v for k, v in prior_record.items() if k != "comparison_refusal"}
        lr.write_receipt(common, {**ended, "failures": ["later try"], **later})
        assert proof() == decision.forced["prior_receipt_sha256"]
    receipt = lr.build_receipt(
        mode="fast",
        base=base,
        tree=tree,
        tested_commit=head,
        controller="pinned:controller",
        started_at="now",
        gates=[{"phase": "static", "command": "check"}],
        status=lr.ReceiptStatus.FORCED,
        forced={**decision.forced, "not_compared": ["cargo test"]},
        deferred_to_postsubmit=["cargo test"],
    )
    common = repo / ".git"
    path = lr.write_receipt(common, receipt)
    assert lr.read_receipt(common, tree=tree, base=base) == receipt
    assert "passed on base" not in lr.commit_message("compiler fix", receipt)
    forced = receipt["forced"]
    assert isinstance(forced, dict)
    for altered in (
        {**receipt, "status": "passed"},
        {**receipt, "forced": {**forced, "candidate_run": ""}},
        {k: v for k, v in receipt.items() if k != "forced"},
    ):
        path.write_text(json.dumps(altered), encoding="utf-8")
        assert lr.read_receipt(common, tree=tree, base=base) is None
    lr.write_receipt(common, receipt)
    _git(repo, "commit", "--allow-empty", "-qm", "landing")
    published = _out(repo, "rev-parse", "HEAD")
    with lr.publication(common, receipt, commit=published):
        pass
    update = [f"HEAD {published} refs/heads/main {base}"]
    assert not lr.push_refusals(update, cwd=repo)
    edited = json.loads(path.read_bytes())
    edited["forced"]["source"] = initial
    path.write_text(json.dumps(edited), encoding="utf-8")
    assert lr.push_refusals(update, cwd=repo)
    with lr.publication(common, receipt, commit=published):
        pass
    lr.receipt_path(common, tree=tree, base=base).with_suffix(
        ".refusal.json"
    ).write_text(
        json.dumps({**prior_record, "failures": ["different refusal"]}),
        encoding="utf-8",
    )
    assert lr.push_refusals(update, cwd=repo)


def test_each_split_gate_requires_its_own_replay_host(
    pushed: tuple[Path, Path, str], tmp_path: Path
) -> None:
    """Even equal execution cells cannot transfer a replay between hosts."""
    from tools import landing_verdicts as verdicts
    from tools.cross_run import ExecutionIdentity, HostOS
    from tools.molt_dev import Git
    from tools.molt_dev_policy import (
        GateConfig,
        LandingMode,
        PrecheckBudget,
        SelectedGate,
    )
    from tools.molt_dev_precheck import GateRun, PrecheckResult

    repo, _, base = pushed
    git = Git(repo)
    head = git.head_sha()
    fixed = SelectedGate(
        "echo fixed", ("cargo",), cells=("linux-x86_64-py312-queue-portability",)
    )
    mobile = SelectedGate("echo mobile", ("cargo",))
    config = GateConfig.load(REPO_ROOT / "tools/proof_plan.toml")
    hosts = (
        ExecutionIdentity(HostOS.LINUX, "x86_64", "3.12"),
        ExecutionIdentity(HostOS.LINUX, "aarch64", "3.12"),
    )
    assert config.farm_groups(hosts, [fixed, mobile]) == ((fixed,), (mobile,))
    outputs = []
    runs = []
    for gate, host in ((fixed, "gate"), (mobile, "guest")):
        for commit in (base, head):
            root = tmp_path / commit / host
            root.mkdir(parents=True)
            verdicts.record_unit(
                gate,
                1,
                root,
                repo=repo,
                output=root,
                commit=commit,
                passed=True,
                returncode=0,
                pytest=False,
                mode=LandingMode.PRESUBMIT,
            )
            if commit == base:
                runs.append(GateRun("try-run", root, (gate,), farm_host=host))
            else:
                outputs.append((root, host))

    def compare() -> verdicts.Decision:
        prior = PrecheckResult(
            (fixed, mobile),
            None,
            PrecheckBudget(seconds=60),
            tuple(runs),
            toolchain_root=tmp_path,
            clock=TryRunClock("try", 60),
        )
        return verdicts.compare_selection(
            git,
            base=base,
            head=head,
            programs=verdicts.DifferentialChanges.between(git, base, head),
            session_id="split",
            toolchain_root=tmp_path,
            gates=(fixed, mobile),
            failed=(),
            outputs=outputs,
            incomplete=False,
            advanced=lambda: False,
            clock=TryRunClock("comparison", 60),
            parallel_base=(prior,),
        )

    assert compare().outcome is verdicts.Outcome.LANDED
    outputs.reverse()
    assert compare().outcome is verdicts.Outcome.LANDED
    # A replay also runs a gate that its parts need on its own host. That run
    # is no observation of the other cell.
    paired = runs[0]
    runs[0] = GateRun(
        "try-run", paired.output_dir, (fixed, mobile), farm_host=paired.farm_host
    )
    assert compare().outcome is verdicts.Outcome.LANDED
    runs[0] = paired
    outputs[:] = [(outputs[0][0], "gate"), (outputs[1][0], "guest")]
    assert compare().detail.startswith("mismatched replay host: ")


def test_a_base_replay_carries_what_its_candidate_settled(tmp_path: Path) -> None:
    """Land71's base replayed 936 tests its candidate had passed: 245 s of 569 s.

    The replay carries the nodes the candidate settled, and its collection
    decides from them which nodes run. These are the nodes that must not settle.
    """
    from dataclasses import replace

    from tools import landing_verdicts as verdicts
    from tools.molt_dev_policy import FailureKind, SelectedGate

    gate = SelectedGate(
        ("python", "-m", "pytest", "tests/test_x.py"), ("python",), pytest=True
    )
    a, b, red = (f"tests/test_x.py::test_{name}" for name in ("a", "b", "red"))
    commit = "c" * 40

    def units(
        name: str, failed: list, passed: list[str], skipped: tuple[str, ...] = ()
    ) -> list[verdicts.Unit]:
        (tmp_path / name).mkdir()
        verdicts._write_unit(
            gate,
            tmp_path / name,
            "gate-001",
            commit,
            FailureKind.TEST,
            failed,
            passed,
            skipped=skipped,
        )
        return list(verdicts.recorded_units(tmp_path / name, commit))

    # The receipt records a repair only against a failure the base observed.
    skipped = "tests/test_x.py::test_skipped"
    green = units("green", [], [a, b, red], (skipped,))
    settled = verdicts.settled_nodes(green, gate, red={red})
    assert settled == {a, b}
    # The base compares its collection with all that the candidate reported,
    # skips and red tests too. A file the change adds does not exist on the base.
    known = verdicts.reported_nodes(green, gate)
    assert known == {a, b, red, skipped}
    assert not verdicts.reported_nodes(green, gate, added={"tests/test_x.py"})
    # A failed test stays open on the base. The passes beside it settle, and
    # the report names it: one that the base does not collect hides nothing.
    failing = units("failing", [(b, None)], [a])
    assert verdicts.settled_nodes(failing, gate) == {a}
    assert verdicts.reported_nodes(failing, gate) == {a, b}
    # A failure that names no test leaves the whole gate to the base.
    (stopped,) = failing
    unnamed = replace(
        stopped,
        failures=frozenset(
            replace(failure, kind=FailureKind.GATE) for failure in stopped.failures
        ),
    )
    assert not verdicts.settled_nodes([unnamed], gate)

    (part,) = verdicts._base_parts(gate, tmp_path, 4, settled=settled, known=known)
    (whole,) = verdicts._base_parts(gate, tmp_path, 4)
    # The lists travel with the replay and are no part of its identity.
    restored = SelectedGate.from_record(part.record())
    assert restored.settled == (a, b) and restored.known == tuple(sorted(known))
    assert part == whole and part.record() != whole.record()
    assert "settled" not in whole.record() and "known" not in whole.record()

    # Two candidate gates that share one replay settle nothing for it.
    other = SelectedGate(("python", "-m", "pytest", "tests"), ("python",), pytest=True)
    paired: dict[SelectedGate, SelectedGate] = {}
    verdicts._pair_replay(paired, part, gate)
    assert next(iter(paired)).settled == (a, b)
    verdicts._pair_replay(paired, part, other)
    ((shared, owner),) = paired.items()
    assert owner is other and not shared.settled and not shared.known

    # A replay that did not run still closes: no failure, no pass, same grant.
    # It reports the nodes it collected as not run.
    closed = tmp_path / "closed"
    closed.mkdir()
    verdicts.record_settled(part, closed, 3, commit, part.known)
    (unit,) = verdicts.recorded_units(closed, commit)
    assert unit.gate == part and not unit.failures and not unit.passed_tests
    assert unit.skipped_tests == known
    assert unit.pytest_grant == part.pytest_grant


def test_a_replay_that_carries_a_settled_list_still_refuses_a_lost_pass(
    pushed: tuple[Path, Path, str], tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The settled list decides what a base runs, never what its run proves.

    A base that passed a test the candidate did not pass, or only skipped,
    must still stop the landing. A base that closed without a run records no
    failure and no pass, and admits what a base with the same passes admits.
    """
    from tools import landing_verdicts as verdicts
    from tools.molt_dev import Git
    from tools.molt_dev_policy import FailureKind, SelectedGate
    from tools.molt_dev_precheck import GateRun, PrecheckBudget, PrecheckResult

    repo, _, base = pushed
    git = Git(repo)
    head = git.head_sha()
    gate = SelectedGate(
        ("python", "-m", "pytest", "tests/test_x.py"), ("python",), pytest=True
    )
    a, b = "tests/test_x.py::test_a", "tests/test_x.py::test_b"
    asked: list[frozenset[str]] = []
    # The retirement lookup collects the candidate's tests; here it finds no row.
    monkeypatch.setattr(
        verdicts,
        "absent_tests",
        lambda *_, missing_passes, **__: asked.append(missing_passes) or {},
    )

    def compare(
        name: str, base_passed: list[str] | None, skipped: tuple[str, ...] = ()
    ) -> verdicts.Decision:
        after = tmp_path / name / "after"
        after.mkdir(parents=True)
        verdicts._write_unit(
            gate, after, "gate-001", head, FailureKind.TEST, [], [a], skipped=skipped
        )
        reported = list(verdicts.recorded_units(after, head))
        settled = verdicts.settled_nodes(reported, gate)
        (part,) = verdicts._base_parts(
            gate,
            repo,
            1,
            settled=settled,
            known=verdicts.reported_nodes(reported, gate),
        )
        assert part.settled == (a,) and part.known == (a, *skipped)
        before = tmp_path / name / "before"
        before.mkdir()
        if base_passed is None:
            verdicts.record_settled(part, before, 1, base, part.settled)
        else:
            verdicts._write_unit(
                part,
                before,
                "gate-001",
                base,
                FailureKind.TEST,
                [],
                base_passed,
                skipped=sorted({a} - set(base_passed)),
            )
        prior = PrecheckResult(
            (part,),
            None,
            PrecheckBudget(seconds=60),
            (GateRun("try-run", before, (part,)),),
            toolchain_root=tmp_path,
            clock=TryRunClock("try", 60),
        )
        return verdicts.compare_selection(
            git,
            base=base,
            head=head,
            programs=verdicts.DifferentialChanges.between(git, base, head),
            session_id=name,
            toolchain_root=tmp_path,
            gates=[gate],
            failed=[],
            outputs=[(after, None)],
            incomplete=False,
            advanced=lambda: False,
            clock=TryRunClock("comparison", 60),
            parallel_base=(prior,),
        )

    assert compare("same", [a]).outcome is verdicts.Outcome.LANDED
    assert compare("closed", None).outcome is verdicts.Outcome.LANDED
    assert not any(asked)
    lost = compare("lost", [a, b])
    assert lost.outcome is verdicts.Outcome.UNDECIDED and b in lost.detail
    assert asked[-1] == {b}
    # The change turned the pass into a skip, and the base ran that test alone.
    hidden = compare("hidden", [b], (b,))
    assert hidden.outcome is verdicts.Outcome.UNDECIDED and b in hidden.detail
    assert asked[-1] == {b}


def test_a_file_of_an_unanswered_gate_must_keep_its_tests(
    pushed: tuple[Path, Path, str], tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """No host runs the file, and no later run compares a lost pass. A case
    deleted while the x86_64 host is off would leave main unseen."""
    from tools import landing_verdicts as verdicts
    from tools import molt_dev_policy
    from tools.molt_dev import Git
    from tools.molt_dev_policy import SelectedGate

    repo, _, _ = pushed
    git = Git(repo)
    path = "tests/test_x86.py"
    file = repo / path
    file.parent.mkdir(exist_ok=True)

    def commit(source: str) -> str:
        file.write_text(source, encoding="utf-8")
        _git(repo, "add", path)
        _git(repo, "commit", "-q", "-m", "tests")
        return git.head_sha()

    both = "def test_a(): pass\nclass TestB:\n    def test_b(self): pass\n"
    base = commit(both)
    replayed: list[str] = []
    monkeypatch.setattr(
        molt_dev_policy,
        "uncovered_red_failures",
        lambda failures, _gates: replayed.extend(f.name for f in failures) or [],
    )

    def replays(source: str) -> bool:
        replayed.clear()
        head = commit(source)
        verdicts.compare_selection(
            git,
            base=base,
            head=head,
            programs=verdicts.DifferentialChanges.between(git, base, head),
            session_id="unanswered",
            toolchain_root=tmp_path,
            gates=(),
            failed=(),
            outputs=(),
            incomplete=False,
            advanced=lambda: False,
            clock=TryRunClock("comparison", 60),
            unanswered=(
                SelectedGate(
                    ("python", "-m", "pytest", path), ("python",), try_run=True
                ),
            ),
        )
        return path in replayed

    assert not replays(both + "def test_c(): pass\n")
    assert replays("def test_a(): pass\nclass TestB:\n    pass\n")
    assert replays("def test_a(:\n")


def test_a_compiler_change_lands_only_with_an_admitting_review(
    pushed: tuple[Path, Path, str],
) -> None:
    """7cbf4b5180 reached submission with a name-keyed fast path no one had read."""
    repo, _remote, base = pushed
    common = repo / ".git"
    (repo / "runtime").mkdir(exist_ok=True)
    (repo / "runtime" / "pass.rs").write_text("fn keyed() {}\n", encoding="utf-8")
    _git(repo, "add", "runtime/pass.rs")
    _git(repo, "commit", "-q", "-m", "compiler change")
    head = _git(repo, "rev-parse", "HEAD").stdout.strip()
    with pytest.raises(ValueError, match="no independent review"):
        lr.require_review(common, base, head, cwd=repo)
    patch = lr.compiler_patch_id(base, head, cwd=repo)
    assert patch is not None
    with pytest.raises(ValueError, match="admit a landing"):
        lr.record_review(
            common, patch=patch, verdict="DO NOT LAND", reviewer="r", report="x"
        )
    lr.record_review(common, patch=patch, verdict="LAND", reviewer="r", report="read")
    assert lr.require_review(common, base, head, cwd=repo) == patch
    (repo / "runtime" / "pass.rs").write_text("fn other() {}\n", encoding="utf-8")
    _git(repo, "commit", "-q", "-am", "changed after review")
    with pytest.raises(ValueError, match="no independent review"):
        lr.require_review(
            common, base, _git(repo, "rev-parse", "HEAD").stdout.strip(), cwd=repo
        )
    (repo / "docs").mkdir(exist_ok=True)
    (repo / "docs" / "note.md").write_text("text\n", encoding="utf-8")
    _git(repo, "add", "docs/note.md")
    _git(repo, "commit", "-q", "-m", "prose")
    tip = _git(repo, "rev-parse", "HEAD").stdout.strip()
    assert (
        lr.require_review(
            common, _git(repo, "rev-parse", "HEAD~1").stdout.strip(), tip, cwd=repo
        )
        is None
    )


def test_the_frozen_python_front_end_takes_no_new_line(
    pushed: tuple[Path, Path, str],
) -> None:
    """4cc6035fb6 added three lines to python_binding_flow.py inside a Rust fix."""
    repo, _remote, base = pushed
    donor = repo / "src" / "molt" / "compiler_analysis"
    donor.mkdir(parents=True)
    (donor / "flow.py").write_text("a = 1\nb = 2\n", encoding="utf-8")
    _git(repo, "add", "src")
    _git(repo, "commit", "-q", "-m", "donor as frozen")
    frozen = _git(repo, "rev-parse", "HEAD").stdout.strip()
    (donor / "flow.py").write_text("a = 1\n", encoding="utf-8")
    _git(repo, "commit", "-q", "-am", "a line leaves")
    shrunk = _git(repo, "rev-parse", "HEAD").stdout.strip()
    lr.refuse_donor_growth(frozen, shrunk, cwd=repo)
    (donor / "flow.py").write_text("a = 1\nc = 3\n", encoding="utf-8")
    _git(repo, "commit", "-q", "-am", "a line enters")
    grown = _git(repo, "rev-parse", "HEAD").stdout.strip()
    with pytest.raises(ValueError, match="takes no new line"):
        lr.refuse_donor_growth(shrunk, grown, cwd=repo)
    # The queue path wrote receipts without this check. The push decides.
    _receipt(repo, base=frozen, commit=shrunk)
    assert not lr.push_refusals([f"HEAD {shrunk} refs/heads/main {frozen}"], cwd=repo)
    _receipt(repo, base=shrunk, commit=grown)
    (refusal,) = lr.push_refusals([f"HEAD {grown} refs/heads/main {shrunk}"], cwd=repo)
    assert "takes no new line" in refusal
    # b6a3aa9c66 regenerated _protocol.py with +1 -2. Main's generator manifest
    # names a generated file. Its spelling does not.
    plain = repo.parent / "plain"
    front = plain / "src" / "molt" / "frontend"
    front.mkdir(parents=True)
    run_guarded_test_process(
        ["git", "init", "-q", "-b", "main", str(plain)], check=True
    )
    for key, value in (("user.name", "Molt Dev"), ("user.email", "dev@molt.test")):
        _git(plain, "config", key, value)
    (plain / "tools").mkdir()
    (plain / "tools" / "generator_manifest.toml").write_text(
        "[[generator]]\ncheck_mode = true\n"
        'outputs = ["src/molt/frontend/_protocol.py"]\n',
        encoding="utf-8",
    )
    for name in ("_protocol.py", "notes_generated.py"):
        (front / name).write_text("a = 1\n", encoding="utf-8")
    _git(plain, "add", ".")
    _git(plain, "commit", "-q", "-m", "listed")
    listed = _out(plain, "rev-parse", "HEAD")
    (front / "_protocol.py").write_text("a = 1\nb = 2\n", encoding="utf-8")
    _git(plain, "commit", "-q", "-am", "regenerated")
    regenerated = _out(plain, "rev-parse", "HEAD")
    lr.refuse_donor_growth(listed, regenerated, cwd=plain)
    (front / "notes_generated.py").write_text("a = 1\nb = 2\n", encoding="utf-8")
    _git(plain, "commit", "-q", "-am", "hand-written, named like a generated file")
    with pytest.raises(ValueError, match="notes_generated.py"):
        lr.refuse_donor_growth(regenerated, _out(plain, "rev-parse", "HEAD"), cwd=plain)


def test_a_closed_base_answers_no_lost_pass_of_another_gate(
    pushed: tuple[Path, Path, str], tmp_path: Path
) -> None:
    """A base that closed without a run reports the nodes it collected.

    A gain is a candidate pass that the base did not report, and one gain
    answers one lost pass of the same file. A closed base that reported
    nothing made every pass of its gate a gain: a change could delete a
    passing test under one command and land on the passes of another.
    """
    from tools import landing_verdicts as verdicts
    from tools.molt_dev import Git
    from tools.molt_dev_policy import FailureKind, SelectedGate

    repo, _, base = pushed
    git = Git(repo)
    head = git.head_sha()
    kept, lost = "tests/test_x.py::test_kept", "tests/test_x.py::test_lost"

    def gate(node: str) -> SelectedGate:
        return SelectedGate(("python", "-m", "pytest", node), ("python",), pytest=True)

    def unit(
        name: str, gate: SelectedGate, commit: str, passed: list[str]
    ) -> verdicts.Unit:
        (tmp_path / name).mkdir()
        verdicts._write_unit(
            gate, tmp_path / name, "gate-001", commit, FailureKind.TEST, [], passed
        )
        (found,) = verdicts.recorded_units(tmp_path / name, commit)
        return found

    ran = unit("ran", gate(lost), base, [lost])
    candidate = unit("candidate", gate(kept), head, [kept])

    def answers(closed: verdicts.Unit) -> list[verdicts.Answer]:
        return verdicts._answered_passes(
            git,
            base,
            head,
            [(ran, [], [lost]), (closed, [candidate], [])],
            [candidate],
            {lost: verdicts.RetirementRefusal.NO_ROW},
        )

    (part,) = verdicts._base_parts(
        gate(kept), repo, 1, settled=frozenset({kept}), known=frozenset({kept})
    )
    (tmp_path / "closed").mkdir()
    verdicts.record_settled(part, tmp_path / "closed", 1, base, part.known)
    (closed,) = verdicts.recorded_units(tmp_path / "closed", base)
    assert closed.skipped_tests == {kept}
    assert not answers(closed)
    # The record this replaces: a closed base that reported nothing.
    (answer,) = answers(unit("empty", part, base, []))
    assert answer.lost == (lost,) and answer.gained == (kept,)
