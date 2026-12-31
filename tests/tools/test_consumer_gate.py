from __future__ import annotations

import json
import os
import sys
import tempfile
from pathlib import Path
from shlex import split

import pytest

from tests.process_guard_common import run_guarded_test_process
from tools import consumer_gate
from tools.test_dependency_graph import DirectReaders
from tools.molt_dev_policy import LandingMode, SelectedGate


_DISCOVERY_SELECTION_CONTROLS = (
    ("c787db9dc0^", "c787db9dc0", "tests/test_molt_discovery_parse_acceptance.py"),
    ("c787db9dc0^", "c787db9dc0", "tests/test_molt_discovery_syntax.py"),
)

# Typed-payload changes whose lib tests a name-filtered gate once selected.
_TYPED_PAYLOAD_SELECTION_CONTROLS = (
    ("e3687d2376^", "e3687d2376"),
    ("4723660d43^", "4723660d43"),
    ("9d057d19b7^", "9d057d19b7"),
    ("f1da76265d^", "f1da76265d"),
    ("b53d020d46^", "b53d020d46"),
    ("d02218510e^", "d02218510e"),
    ("bbac245c51^", "bbac245c51"),
)


@pytest.mark.parametrize(("base", "tip"), _TYPED_PAYLOAD_SELECTION_CONTROLS)
def test_typed_payload_changes_select_consumers(base: str, tip: str) -> None:
    from tools.molt_dev import Git
    from tools.molt_dev_policy import GateConfig, _plan_changes
    from tools.proof_plan import PLAN_PATH

    root = consumer_gate.ROOT
    if _git(root, "rev-parse", "--is-shallow-repository").strip() == "true":
        pytest.skip("historical selection controls require the landing history")
    changed = consumer_gate.changed_paths(root, tip, base=base)
    plan = root / PLAN_PATH
    policy = plan.read_text(encoding="utf-8")
    config = GateConfig.parse(policy, str(plan), root=root)
    plan_changes = (
        _plan_changes(Git(root), base, policy) if PLAN_PATH in changed else None
    )
    gates, _ = config.select(changed, plan_changes=plan_changes)
    # The whole lib of each reached crate runs before the commit.
    assert any(
        gate.commit and "tools/check_changed_crate_tests.py" in str(gate.command)
        for gate in gates
    )


_RECEIPT_SELECTION_CONTROLS = (
    (
        "064e1a4b84",
        "8e7b154e02",
        "tests/tools/test_encoding_gate.py::test_clean_tree_passes",
    ),
)


@pytest.fixture(autouse=True)
def _private_host_work_slot(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """A gate under test takes a slot of its own, not this host's (HF-623)."""
    from molt import host_capacity

    monkeypatch.setattr(
        host_capacity, "host_work_dir", lambda _repo: tmp_path / "host-work"
    )


def _git(root: Path, *args: str) -> str:
    return run_guarded_test_process(["git", "-C", str(root), *args], check=True).stdout


@pytest.mark.parametrize(("base", "tip", "test"), _DISCOVERY_SELECTION_CONTROLS)
def test_discovery_consumes_the_required_target_table(
    base: str, tip: str, test: str
) -> None:
    from tools.test_dependency_graph import cached_graph, git_blob_reader

    root = consumer_gate.ROOT
    if _git(root, "rev-parse", "--is-shallow-repository").strip() == "true":
        pytest.skip("historical selection controls require the landing history")
    changed = consumer_gate.changed_paths(root, tip, base=base)
    readers = cached_graph(root).direct_readers(
        changed, before=git_blob_reader(root, base)
    )
    assert test in readers.importers


def test_sealed_transport_edits_select_both_release_consumers() -> None:
    from tools.test_dependency_graph import cached_graph, git_blob_reader

    root = consumer_gate.ROOT
    graph = cached_graph(root)
    readers = graph.direct_readers(
        [
            "tools/release/consumer_replay.py",
            "tools/release/execution_root.py",
            "tools/release/verify_consumer.py",
        ],
        before=git_blob_reader(root, "9c36e17a0046c70d1396c476a157fbef8f4560d8"),
    )
    assert {
        "tests/tools/test_release_sealed_replay.py",
        "tests/tools/test_release_installed_distribution.py",
    } <= set(readers.importers)


@pytest.mark.parametrize(("base", "tip", "test"), _RECEIPT_SELECTION_CONTROLS)
def test_consumer_receipt_changes_run_the_encoding_control(
    base: str, tip: str, test: str
) -> None:
    from shlex import split

    from tools.molt_dev_policy import GateConfig

    root = consumer_gate.ROOT
    if _git(root, "rev-parse", "--is-shallow-repository").strip() == "true":
        pytest.skip("historical selection controls require the landing history")
    changed = consumer_gate.changed_paths(root, tip, base=base)
    gates, _ = GateConfig.load(root / "tools/proof_plan.toml").select(changed)
    assert any(
        gate.commit and isinstance(gate.command, str) and test in split(gate.command)
        for gate in gates
    )


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    root = tmp_path / "repo"
    (root / "tools").mkdir(parents=True)
    (root / "tests").mkdir()
    (root / "tools/generator_manifest.toml").write_text(
        '[[generator]]\ntool = "tools/gen.py"\noutputs = ["generated.txt"]\n',
        encoding="utf-8",
    )
    (root / "lib.py").write_text("VALUE = 1\n", encoding="utf-8")
    # The tests below write throwaway test bodies; the format check skips them.
    (root / "ruff.toml").write_text('extend-exclude = ["tests"]\n', encoding="utf-8")
    (root / "generated.txt").write_text("1\n", encoding="utf-8")
    (root / "tests/test_lib.py").write_text(
        "def test_value():\n    assert True\n", encoding="utf-8"
    )
    _git(root, "init", "-q")
    _git(root, "add", "-A")
    _git(
        root,
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.invalid",
        "commit",
        "-q",
        "--no-verify",
        "-m",
        "base",
    )
    return root


_RUST_STRUCTURAL_SELECTION_CONTROLS = (
    ("413fdad6b6^", "413fdad6b6", "handset_classifications"),
    ("d0e4a9cb12^", "d0e4a9cb12", "hand_classified_matches"),
)


@pytest.mark.parametrize(("base", "tip", "metric"), _RUST_STRUCTURAL_SELECTION_CONTROLS)
def test_changed_rust_structural_ratchet_selects_and_rejects_regressions(
    base: str, tip: str, metric: str, capsys: pytest.CaptureFixture[str]
) -> None:
    from tools import structural_audit
    from tools.molt_dev_policy import GateConfig

    root = consumer_gate.ROOT
    if _git(root, "rev-parse", "--is-shallow-repository").strip() == "true":
        pytest.skip("historical selection controls require the landing history")
    paths = consumer_gate.changed_paths(root, tip, base=base)
    gates, _ = GateConfig.load(root / "tools/proof_plan.toml").select(paths)
    assert any(
        gate.command
        == "python tools/structural_audit.py --check --base {integration_upstream_commit}"
        and gate.try_run
        for gate in gates
    )
    assert (
        structural_audit.main(["--check", "--base", base, "--tip", tip, "--json"]) == 1
    )
    output = json.loads(capsys.readouterr().out)
    assert metric in output["regressed_metrics"]
    assert output["path_scope"] and set(output["path_scope"]) <= set(paths)


@pytest.mark.parametrize(
    "path",
    [
        "tools/structural_audit_baseline.json",
        "runtime/molt-ir/src/call_binding.rs",
        "runtime/molt-ir/src/tir/ops.rs",
        "runtime/molt-ir/src/tir/verify.rs",
    ],
)
def test_full_structural_ratchet_keeps_its_presubmit_scope(path: str) -> None:
    from tools.molt_dev_policy import GateConfig

    root = consumer_gate.ROOT
    gates, _ = GateConfig.load(root / "tools/proof_plan.toml").select([path])
    assert any(
        gate.command == "python tools/structural_audit.py --check" and gate.try_run
        for gate in gates
    )


def test_named_run_refuses_empty_selection(
    repo: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    for path, why in (
        ("lib.py", "no uncommitted change"),
        ("lib.py other.py", "path does not exist"),
    ):
        assert consumer_gate.main(["run", "--root", str(repo), "--", path]) == 1
        assert why in capsys.readouterr().err


def test_worktree_snapshot_reads_the_symlink_blob(repo: Path) -> None:
    from tools.test_dependency_graph import RepositoryTree, build_graph

    link = "tests/test_link.py"
    (repo / link).symlink_to("../lib.py")
    _git(repo, "add", link)
    worktree = RepositoryTree.from_worktree(repo)
    _commit(repo, "linked Python test")
    commit = RepositoryTree.from_commit(repo, "HEAD")
    for tree in (worktree, commit):
        assert tree.read([link]) == {link: b"../lib.py"}
        with pytest.raises(ValueError, match="cannot prove linked Python sources"):
            build_graph(tree, cache=None)


def _graph(monkeypatch, importers: tuple[str, ...]) -> list[list[str]]:
    from tools import test_dependency_graph

    seen: list[list[str]] = []

    class Graph:
        inputs: dict[str, object] = {}  # No closure: keys take the root tree.
        tests: frozenset[str] = frozenset()  # No test owns the change outright.

        def direct_readers(
            self, changed: list[str], *, before: object = None
        ) -> DirectReaders:
            seen.append(list(changed))
            return DirectReaders(importers=importers, data_readers=())

    graph = Graph()
    monkeypatch.setattr(test_dependency_graph, "load_graph", lambda root: graph)
    monkeypatch.setattr(
        test_dependency_graph, "cached_graph", lambda root, *, commit: graph
    )
    return seen


@pytest.mark.parametrize("flag", ["--assume-unchanged", "--skip-worktree"])
def test_exact_receipt_checks_paths_hidden_by_the_live_index(
    repo: Path, flag: str
) -> None:
    tree = _git(repo, "rev-parse", "HEAD^{tree}").strip()
    assert consumer_gate.checkout_matches(repo, tree)
    _git(repo, "update-index", flag, "lib.py")
    (repo / "lib.py").write_text(
        "VALUE = 'changed outside the candidate'\n", encoding="utf-8"
    )
    assert not _git(repo, "diff", "--name-only").strip()
    assert not consumer_gate.checkout_matches(repo, tree)
    assert not _git(repo, "diff", "--name-only").strip()


def test_exact_receipt_checks_ctime_when_config_disables_it(repo: Path) -> None:
    tree = _git(repo, "rev-parse", "HEAD^{tree}").strip()
    _git(repo, "config", "core.trustctime", "false")
    _git(repo, "config", "core.checkStat", "minimal")
    path = repo / "lib.py"
    before = path.stat()
    path.write_bytes(b"VALUE = 2\n")
    os.utime(path, ns=(before.st_atime_ns, before.st_mtime_ns))
    assert not consumer_gate.checkout_matches(repo, tree)


@pytest.mark.parametrize("verbose", [False, True])
def test_run_writes_a_receipt_that_check_accepts_until_the_change_moves(
    repo: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    verbose: bool,
) -> None:
    seen = _graph(monkeypatch, ("tests/test_lib.py",))
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")

    assert consumer_gate.check(repo, ["lib.py"]) == 1
    assert "tools/consumer_gate.py run -- lib.py" in capsys.readouterr().err
    args = [
        "run",
        "--root",
        str(repo),
        "--pytest-arg=-p",
        "--pytest-arg=no:cacheprovider",
    ]
    if verbose:
        args.append("--verbose")
    assert consumer_gate.main([*args, "--", "lib.py"]) == 0
    output = capsys.readouterr().out
    assert (
        "1 importer file(s) now, 0 at landing, 0 data reader(s) at postsubmit" in output
    )
    assert ("  tests/test_lib.py\n" in output) == verbose
    receipt = consumer_gate.receipt_path(
        repo, consumer_gate.commit_tree(repo, ["lib.py"])
    )
    payload = json.loads(receipt.read_text(encoding="utf-8"))
    assert payload["importers"] == ["tests/test_lib.py"]
    assert "tests/test_lib.py" in payload["pytest_argv"]
    assert seen == [["lib.py"]]
    assert consumer_gate.check(repo, ["lib.py"]) == 0

    # A later edit is a different tree: the old receipt does not cover it.
    (repo / "lib.py").write_text("VALUE = 3\n", encoding="utf-8")
    assert consumer_gate.check(repo, ["lib.py"]) == 1


def test_a_failing_importer_test_records_its_catch_and_proves_nothing(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # tools/gate_yield.py counts what the gate caught before a commit; a
    # failure receipt must never pass the pre-commit check or prove a gate.
    _graph(monkeypatch, ("tests/test_lib.py",))
    (repo / "tests/test_lib.py").write_text(
        "def test_value():\n    assert False\n", encoding="utf-8"
    )
    paths = ["tests/test_lib.py"]
    assert consumer_gate.run(repo, paths, pytest_args=["-p", "no:cacheprovider"]) == 1
    tree = consumer_gate.commit_tree(repo, paths)
    receipt = json.loads(
        consumer_gate.receipt_path(repo, tree).read_text(encoding="utf-8")
    )
    assert receipt["status"] == "failure"
    assert receipt["failed_tests"] == ["tests/test_lib.py::test_value"]
    assert consumer_gate.check(repo, paths) == 1
    assert consumer_gate.proven_gates(repo, tree) is None


def test_an_unmarked_slow_importer_test_is_named_and_recorded(
    repo: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    # 2026-11-20: five unmarked tests at 127-466 s set a 969 s landing gate's
    # wall time. Presubmit skips `slow` tests, so a long one here is unmarked.
    _graph(monkeypatch, ("tests/test_lib.py",))
    (repo / "tests/test_lib.py").write_text(
        "import time\n\ndef test_value():\n    time.sleep(0.3)\n", encoding="utf-8"
    )
    monkeypatch.setattr(consumer_gate, "SLOW_TEST_S", 0.2)
    monkeypatch.setattr(consumer_gate, "SLOW_TEST_REFUSE_S", 30.0)
    paths = ["tests/test_lib.py"]
    assert consumer_gate.run(repo, paths, pytest_args=["-p", "no:cacheprovider"]) == 0
    assert "unmarked slow test" in capsys.readouterr().err
    receipt = json.loads(
        next(consumer_gate.receipt_path(repo, "x").parent.glob("*.json")).read_text(
            encoding="utf-8"
        )
    )
    assert [name for name, _seconds in receipt["slow_unmarked"]] == [
        "tests.test_lib::test_value"
    ]


def test_an_unmarked_test_past_the_refusal_limit_leaves_no_receipt(
    repo: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    _graph(monkeypatch, ("tests/test_lib.py",))
    (repo / "tests/test_lib.py").write_text(
        "import time\n\ndef test_value():\n    time.sleep(0.3)\n", encoding="utf-8"
    )
    monkeypatch.setattr(consumer_gate, "SLOW_TEST_S", 0.1)
    monkeypatch.setattr(consumer_gate, "SLOW_TEST_REFUSE_S", 0.2)
    paths = ["tests/test_lib.py"]
    assert consumer_gate.run(repo, paths, pytest_args=["-p", "no:cacheprovider"]) == 1
    assert "0 s or more again alone; no receipt" in capsys.readouterr().err
    assert consumer_gate.check(repo, paths) == 1
    monkeypatch.setattr(consumer_gate, "SLOW_RERUN_LIMIT", 0)
    assert consumer_gate.run(repo, paths, pytest_args=["-p", "no:cacheprovider"]) == 1
    diagnostic = capsys.readouterr().err
    assert "no isolated times measured" in diagnostic
    assert "again alone" not in diagnostic
    assert consumer_gate.check(repo, paths) == 1


def test_a_touched_test_slow_only_under_load_keeps_the_receipt(
    repo: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # 2026-11-30: two touched tests that take 7-33 s ran 150-165 s at load 17
    # on a contended disk and withheld the receipt of a change whose 2,216
    # tests passed. One run beside load is not a median; the rerun alone is.
    _graph(monkeypatch, ("tests/test_lib.py",))
    first = tmp_path / "first-run-done"
    (repo / "tests/test_lib.py").write_text(
        "import pathlib, time\n\n"
        "def test_value():\n"
        f"    marker = pathlib.Path({str(first)!r})\n"
        "    if not marker.exists():\n"
        "        marker.touch()\n"
        "        time.sleep(0.3)\n",
        encoding="utf-8",
    )
    monkeypatch.setattr(consumer_gate, "SLOW_TEST_S", 0.1)
    monkeypatch.setattr(consumer_gate, "SLOW_TEST_REFUSE_S", 0.2)
    paths = ["tests/test_lib.py"]
    assert consumer_gate.run(repo, paths, pytest_args=["-p", "no:cacheprovider"]) == 0
    captured = capsys.readouterr()
    assert (
        "slow only under load, fast alone: tests.test_lib::test_value" in captured.out
    )
    assert consumer_gate.check(repo, paths) == 0


def test_a_slow_importer_test_the_change_does_not_touch_keeps_the_receipt(
    repo: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    # 2026-11-21: ten untouched importer tests ran 120-163 s on a loaded host
    # and withheld the receipt of a change that passed all 3,039 of them.
    _graph(monkeypatch, ("tests/test_lib.py",))
    (repo / "tests/test_lib.py").write_text(
        "import time\n\ndef test_value():\n    time.sleep(0.3)\n", encoding="utf-8"
    )
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    monkeypatch.setattr(consumer_gate, "SLOW_TEST_S", 0.1)
    monkeypatch.setattr(consumer_gate, "SLOW_TEST_REFUSE_S", 0.2)
    paths = ["lib.py"]
    assert consumer_gate.run(repo, paths, pytest_args=["-p", "no:cacheprovider"]) == 0
    assert "unmarked slow test" in capsys.readouterr().err
    assert consumer_gate.check(repo, paths) == 0


def test_a_hung_importer_run_is_stopped_and_leaves_no_receipt(
    repo: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    # 2026-11-17: one hung importer run held its host slot for 37 minutes at
    # 0% CPU and every other lane's gate queued behind it. The run is bounded.
    import time

    _graph(monkeypatch, ("tests/test_lib.py",))
    (repo / "tests/test_lib.py").write_text(
        "import time\n\ndef test_value():\n    time.sleep(120)\n", encoding="utf-8"
    )
    monkeypatch.setattr(consumer_gate, "IMPORTER_RUN_TIMEOUT_S", 5)
    paths = ["tests/test_lib.py"]
    started = time.monotonic()
    assert consumer_gate.run(repo, paths, pytest_args=["-p", "no:cacheprovider"]) == 1
    assert time.monotonic() - started < 60
    assert "ran past 5 s and were stopped" in capsys.readouterr().err
    assert consumer_gate.check(repo, paths) == 1


def test_a_test_that_fails_under_load_and_passes_alone_is_rerun_and_recorded(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # 2026-11-13: three tests with wall-clock liveness deadlines failed beside
    # the suite's load and passed alone; each cost a full gate rerun. The gate
    # now reruns the failures alone once and records them, as the landing does.
    _graph(monkeypatch, ("tests/test_lib.py",))
    marker = repo / "first-run-done"
    (repo / "tests/test_lib.py").write_text(
        "from pathlib import Path\n\n"
        "class TestUnderLoad:\n"
        "    def test_value(self):\n"
        f"        marker = Path({str(marker)!r})\n"
        "        if not marker.exists():\n"
        "            marker.write_text('x')\n"
        "            raise AssertionError('deadline missed under load')\n",
        encoding="utf-8",
    )
    paths = ["tests/test_lib.py"]
    assert consumer_gate.run(repo, paths, pytest_args=["-p", "no:cacheprovider"]) == 0
    receipt = json.loads(
        consumer_gate.receipt_path(
            repo, consumer_gate.commit_tree(repo, paths)
        ).read_text(encoding="utf-8")
    )
    assert receipt["flaky_reruns"] == ["tests/test_lib.py::TestUnderLoad::test_value"]


def test_generator_outputs_alone_need_no_receipt(repo):
    (repo / "generated.txt").write_text("2\n", encoding="utf-8")
    assert consumer_gate.check(repo, ["generated.txt"]) == 0
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    assert consumer_gate.check(repo, ["generated.txt", "lib.py"]) == 1


def test_commit_tree_matches_what_a_pathspec_commit_records(repo):
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    (repo / "generated.txt").write_text("unstaged\n", encoding="utf-8")
    tree = consumer_gate.commit_tree(repo, ["lib.py"])
    _git(
        repo,
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.invalid",
        "commit",
        "-q",
        "--no-verify",
        "-m",
        "change",
        "--",
        "lib.py",
    )
    recorded = _git(repo, "rev-parse", "HEAD^{tree}").strip()
    assert tree == recorded


def _commit(repo: Path, message: str) -> None:
    _git(
        repo,
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.invalid",
        "commit",
        "-q",
        "--no-verify",
        "-am",
        message,
    )


def test_a_committed_deletion_names_a_path_the_tree_already_lacks(repo: Path) -> None:
    """2026-11-14: gating a rebased stack that deleted files raised in `git
    add` (the path is in neither the worktree nor HEAD); it changes nothing."""
    (repo / "lib.py").unlink()
    _commit(repo, "delete lib")

    tree = consumer_gate.commit_tree(repo, ["lib.py"])

    assert tree == _git(repo, "rev-parse", "HEAD^{tree}").strip()


def test_run_against_a_base_gates_a_committed_stack(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Measured from HEAD, committed work must be refused; a
    stack names the main it lands on and runs the tests its commits reach."""
    seen = _graph(monkeypatch, ("tests/test_lib.py",))
    main = _git(repo, "rev-parse", "HEAD").strip()
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    _commit(repo, "change lib")

    assert (
        consumer_gate.run(repo, ["lib.py"], pytest_args=["-p", "no:cacheprovider"]) == 1
    )
    assert seen == []
    assert (
        consumer_gate.run(
            repo, ["lib.py"], pytest_args=["-p", "no:cacheprovider"], base=main
        )
        == 0
    )
    assert seen[-1] == ["lib.py"]
    receipt = json.loads(
        consumer_gate.receipt_path(
            repo, consumer_gate.commit_tree(repo, ["lib.py"])
        ).read_text(encoding="utf-8")
    )
    assert receipt["base"] == main and receipt["importers"] == ["tests/test_lib.py"]

    record = repo / ".git" / "run.json"
    head = _git(repo, "rev-parse", "HEAD").strip()
    record.write_text(
        json.dumps(dict(checkout=str(repo), commit=head, base_commit=main)),
        encoding="utf-8",
    )
    monkeypatch.setenv("MOLT_FARM_RUN_RECORD", str(record))
    assert consumer_gate.run(repo, ["lib.py"], pytest_args=None, base=head) == 1
    assert (
        consumer_gate.run(repo, ["lib.py"], pytest_args=None, base="origin/main") == 1
    )
    assert consumer_gate._consumer_base(repo, "HEAD") == main
    assert consumer_gate._consumer_base(repo, main) == main


def test_a_failing_static_gate_blocks_the_receipt_before_any_test(repo, monkeypatch):
    # The plan is an input to test selection. Refuse an unreadable plan
    # before executing anything selected by it.
    from tools import molt_dev_controller

    seen = _graph(monkeypatch, ("tests/test_lib.py",))
    plan = "tools/proof_plan.toml"
    (repo / plan).write_text("invalid", encoding="utf-8")
    _git(repo, "update-ref", "refs/remotes/origin/main", "HEAD")
    monkeypatch.setattr(
        consumer_gate, "format_failures", lambda *_: pytest.fail("admitted bad plan")
    )
    monkeypatch.setattr(
        molt_dev_controller, "main_controller_plan_error", lambda *_: "invalid plan"
    )

    assert consumer_gate.run(repo, [plan], pytest_args=[]) == 1
    assert seen == []
    tree = consumer_gate.commit_tree(repo, [plan])
    receipt = json.loads(
        consumer_gate.receipt_path(repo, tree).read_text(encoding="utf-8")
    )
    assert receipt["failed_static_gates"] == ["invalid plan"]
    assert consumer_gate.check(repo, [plan]) == 1


def test_format_repair_precedes_selection_and_changes_the_receipt_tree(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    seen = _graph(monkeypatch, ("tests/test_lib.py",))
    paths = ["lib.py"]
    (repo / "lib.py").write_text("VALUE=2\n", encoding="utf-8")
    rejected = consumer_gate.commit_tree(repo, paths)
    with monkeypatch.context() as guard:
        guard.setattr(
            consumer_gate, "_selected", lambda *_: pytest.fail("selected before repair")
        )
        assert consumer_gate.run(repo, paths, pytest_args=[]) == 1
    assert not seen
    receipt = json.loads(consumer_gate.receipt_path(repo, rejected).read_bytes())
    assert receipt["status"] == "failure" and receipt["junit"] is None
    (command,) = receipt["failed_static_gates"]
    assert "ruff format --check" in command and command.endswith("lib.py")
    assert consumer_gate.check(repo, paths) == 1

    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    assert consumer_gate.run(repo, paths, pytest_args=[]) == 0
    assert seen == [paths]
    assert consumer_gate.check(repo, paths) == 0
    assert consumer_gate.passing_receipt(repo, rejected) is None


def test_a_passing_run_records_its_static_gates(repo, monkeypatch):
    _graph(monkeypatch, ())
    passing = 'python -c "pass"'
    monkeypatch.setattr(
        consumer_gate,
        "_selected",
        lambda *_: ((SelectedGate(passing, ("python",)),), None),
    )
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")

    assert consumer_gate.run(repo, ["lib.py"], pytest_args=[]) == 0
    tree = consumer_gate.commit_tree(repo, ["lib.py"])
    receipt = json.loads(
        consumer_gate.receipt_path(repo, tree).read_text(encoding="utf-8")
    )
    assert receipt["static_gates"] == [passing]


def test_a_tool_change_selects_the_repository_policy_gates(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The checks that cost landings 42-44 on 2026-11-07: the landing selects
    # them for any tool change, and now the gate runs them before commit.
    root = consumer_gate.ROOT
    # A tree that changes a tool whatever the working tree holds: the landing
    # checkout already contains every change, so commit_tree would equal HEAD.
    with tempfile.TemporaryDirectory() as scratch:
        env = dict(os.environ, GIT_INDEX_FILE=str(Path(scratch) / "index"))
        changed = (root / "tools/consumer_gate.py").read_bytes() + b"\n# probe\n"
        blob = (
            run_guarded_test_process(
                ["git", "-C", str(root), "hash-object", "-w", "--stdin"],
                input=changed,
                text=False,
                check=True,
            )
            .stdout.decode()
            .strip()
        )
        for argv in (
            ["read-tree", "HEAD"],
            ["update-index", "--cacheinfo", f"100644,{blob},tools/consumer_gate.py"],
        ):
            run_guarded_test_process(
                ["git", "-C", str(root), *argv], env=env, check=True
            )
        tree = run_guarded_test_process(
            ["git", "-C", str(root), "write-tree"], env=env, check=True
        ).stdout.strip()
    git = consumer_gate._git

    def read_tree(repo: Path, *args: str, env: dict[str, str] | None = None) -> str:
        assert args[0] != "commit-tree", "selection must leave no probe commit"
        return git(repo, *args, env=env)

    monkeypatch.setattr(consumer_gate, "_git", read_tree)
    selected = [
        gate for gate in consumer_gate._selected(root, tree, "HEAD")[0] if gate.static
    ]
    # Which policy checks a tool change selects is the landing policy's
    # contract (tests/test_committed_gate_policy.py); the gate's contract is
    # that it runs that non-empty static selection before any test.
    assert selected


def test_importers_carry_what_their_owners_need_from_the_whole_plan() -> None:
    # The real manifest: the WASM export-signature test consumes the runtime
    # pair that the compiler build wasm.build.shared-runtime makes from the
    # committed tree.
    from tools.consumer_gate import ROOT
    from tools.molt_dev_policy import GateConfig

    signature = "tests/test_wasm_runtime_call_signature_authority.py"
    split = "tests/test_wasm_split_runtime.py"
    fold = "tests/metamorphic/test_constant_fold_equiv.py"
    model = "tests/model_based/test_model_smoke.py"
    plain_path = "tests/tools/test_consumer_gate.py"
    browser = "tests/test_browser_asset_closure.py::test_asset_capture_enforces_size_before_reading"
    light = split + "::test_split_failure_retains_distinct_bytes_and_publication"
    targets = (
        signature,
        split,
        light,
        fold,
        model,
        plain_path,
        browser,
        "tests/test_gen_wasm_abi.py",
    )
    needs = consumer_gate.importer_needs(
        targets, GateConfig.load(ROOT / "tools" / "proof_plan.toml")
    )
    # Neither a node nor its siblings can lend one another an execution environment.
    browser_tools, plain = needs.groups([browser, plain_path])
    assert {"python", "node", "browser-acorn"} <= set(browser_tools)
    assert "browser-acorn" not in plain
    deps = needs.builds
    assert light not in deps and "node" in needs.toolchains[light]
    assert "wasm-ld" not in needs.toolchains[light]
    assert "native.integration.capability-manifest" in deps[fold]
    assert "nightly.verification-t3.compiler-prewarm" in deps[model]
    assert deps[signature] == ("wasm.build.shared-runtime",)
    assert set(deps[split]) == {
        "wasm.build.backend",
        "wasm.build.host",
        "wasm.build.shared-runtime",
        "wasm.build.split-runtime-release",
    }
    assert "tests/tools/test_consumer_gate.py" not in deps
    # repository.docs-tests orders after repository checks, which build nothing.
    assert "tests/test_gen_wasm_abi.py" not in deps


_UNICODE_SELECTION_CONTROLS = (
    (
        "c787db9dc0^",
        "c787db9dc0",
        "tests/differential/basic/unicode_surrogate_handling.py",
    ),
    (
        "c787db9dc0^",
        "c787db9dc0",
        "tests/fixtures/unicode_surrogate_docstring.py",
    ),
)


@pytest.mark.parametrize(("base", "tip", "case"), _UNICODE_SELECTION_CONTROLS)
def test_required_target_change_selects_unicode_differential(
    base: str, tip: str, case: str
) -> None:
    import shlex

    from tools.molt_dev import Git
    from tools.molt_dev_policy import select_landing_gates
    from tools.proof_plan import ProofPlan

    root = consumer_gate.ROOT
    if _git(root, "rev-parse", "--is-shallow-repository").strip() == "true":
        pytest.skip("historical selection controls require the landing history")
    upstream = _git(root, "rev-parse", base).strip()
    tree = consumer_gate.commit_tree(root, ["tools/proof_plan.toml"])
    changed = consumer_gate.changed_paths(root, tip, base=base)
    _, _, _, gates, _ = select_landing_gates(
        Git(root),
        root,
        tree,
        upstream,
        extra=[],
        trigger_paths=changed,
    )
    (command,) = (
        argv
        for gate in gates
        if isinstance(gate.command, str) and case in (argv := shlex.split(gate.command))
    )
    fixture = "tests/fixtures/unicode_surrogate_docstring.py"
    assert fixture in command
    assert command[command.index("--target") + 1] == "native,wasm"
    lane = ProofPlan.load(root / "tools/proof_plan.toml").named_lane(
        "r6.surrogate-docstring-witness.py312"
    )
    assert lane.differential_cases == (fixture,)
    assert lane.argv[lane.argv.index("--python-version") + 1] == "3.12"
    assert lane.argv[lane.argv.index("--target") + 1] == "native,wasm"


def test_the_default_importer_run_is_presubmits() -> None:
    """Without --pytest-arg the gate runs importers as presubmit does: in
    parallel, under their declared worker memory, and without `slow` tests,
    which postsubmit owns (AGENTS.md; tests/conftest.py --skip-slow). A
    serial run with slow tests took over an hour and failed on a test the
    landing never runs."""
    root = Path(consumer_gate.__file__).resolve().parents[1]
    from tools.molt_dev_policy import GateConfig

    argv = consumer_gate.presubmit_pytest_argv(
        ["tests/tools/test_consumer_gate.py"],
        GateConfig.load(root / "tools/proof_plan.toml"),
    )
    assert argv[0] == consumer_gate.sys.executable
    assert argv[1:3] == ["-m", "pytest"]
    assert argv[argv.index("-n") + 1] == "auto"
    assert "--skip-slow" in argv
    assert any(arg.startswith("--molt-worker-memory-gb=") for arg in argv)
    assert argv[-1] == "tests/tools/test_consumer_gate.py"


_WASM_SELECTION_CONTROLS = (
    (
        "733a2a500b^",
        "733a2a500b",
        "tests/test_wasm_linked_runner_node_flags.py::test_run_wasm_direct_bootstraps_split_runtime_before_main",
    ),
)

_WASM_SIGNATURE_SELECTION_CONTROLS = (
    (
        "c1b5e59f6b^",
        "c1b5e59f6b",
        "tests/test_wasm_runtime_call_signature_authority.py",
    ),
)


@pytest.mark.parametrize(("base", "tip", "test"), _WASM_SIGNATURE_SELECTION_CONTROLS)
def test_wasm_signature_reader_keeps_its_producer_when_the_reader_is_cheaper(
    base: str, tip: str, test: str
) -> None:
    from tools.molt_dev_gates import (
        _local_command,
        _shared_target_order,
        cost_order,
        gate_dependency_closure,
    )
    from tools.molt_dev_policy import GateConfig

    root = consumer_gate.ROOT
    if _git(root, "rev-parse", "--is-shallow-repository").strip() == "true":
        pytest.skip("historical selection controls require the landing history")
    changed = [
        path
        for path in consumer_gate.changed_paths(root, tip, base=base)
        if path.startswith("src/")
    ]
    plan = root / "tools/proof_plan.toml"
    config = GateConfig.parse(plan.read_text(encoding="utf-8"), str(plan), root=root)
    gates, _ = config.select(changed)
    readers, _ = consumer_gate.selected_reader_gates(
        root, gates, tuple(consumer_gate.importer_needs([test], config).builds)
    )
    (reader,) = [gate for gate, targets in readers.items() if test in targets]
    relevant = gate_dependency_closure(gates, (reader,), repo=root)
    ordered = cost_order(
        list(enumerate(relevant, start=1)), lambda gate: float(gate != reader)
    )
    commands = _shared_target_order(
        [_local_command(i, gate, "", repo=root) for i, gate in ordered]
    )
    (producer,) = [
        command
        for command in commands
        if "internal-runtime-wasm-build" in command.argv[-1]
    ]
    (comparison,) = [command for command in commands if command.gate == reader]
    assert producer.id in comparison.dependencies


@pytest.mark.parametrize(("base", "tip", "node"), _WASM_SELECTION_CONTROLS)
def test_cargo_layout_change_selects_split_runtime_bootstrap(
    base: str, tip: str, node: str
) -> None:
    from tools.molt_dev import Git
    from tools.molt_dev_policy import select_landing_gates

    root = consumer_gate.ROOT
    if _git(root, "rev-parse", "--is-shallow-repository").strip() == "true":
        pytest.skip("historical selection controls require the landing history")
    upstream = _git(root, "rev-parse", base).strip()
    tree = consumer_gate.commit_tree(root, ["tools/proof_plan.toml"])
    changed = [
        path
        for path in consumer_gate.changed_paths(root, tip, base=base)
        if path.startswith("src/")
    ]
    _, _, _, gates, _ = select_landing_gates(
        Git(root),
        root,
        tree,
        upstream,
        extra=[],
        trigger_paths=changed,
    )
    assert any(
        gate.try_run and gate.command == f"python -m pytest -q {node}" for gate in gates
    )


@pytest.mark.parametrize(
    "filters", [(), ("-k", "reads_source"), ("-m", "not slow"), ("--skip-slow",)]
)
def test_selected_data_reader_keeps_its_landing_command_and_producers(
    repo: Path, filters: tuple[str, ...]
) -> None:
    from tools.molt_dev_gates import gate_dependency_closure
    from tools.molt_dev_policy import with_backend_prebuild
    from tools.proof_plan import CargoTargetAccess
    from tools.test_dependency_graph import load_graph

    (repo / "pyproject.toml").write_text(
        "[tool.pytest.ini_options]\n"
        'addopts = "-p molt.pytest_memory_guard_config_plugin -p molt.pytest_capacity_plugin"\n',
        encoding="utf-8",
    )
    (repo / "source.rs").write_text("fn example() {}\n", encoding="utf-8")
    (repo / "tests/test_lib.py").write_text(
        "from pathlib import Path\n"
        "ROOT = Path(__file__).resolve().parents[1]\n"
        "def test_reads_source():\n"
        "    assert (ROOT / 'source.rs').read_text()\n",
        encoding="utf-8",
    )
    _commit_all(repo, "add source reader")
    readers = load_graph(repo).direct_readers(["source.rs"])
    assert readers == DirectReaders(importers=(), data_readers=("tests/test_lib.py",))

    producer = SelectedGate(("cargo", "build"), ("cargo",))
    test = SelectedGate(
        ("python", "-m", "pytest", *filters, "tests/test_lib.py"),
        ("python", "cargo"),
        pytest=True,
        cargo_target_access=CargoTargetAccess.SHARED,
    )
    unrelated = SelectedGate(("cargo", "check"), ("cargo",))
    gates = with_backend_prebuild([producer, test, unrelated])
    required, covered = consumer_gate.selected_reader_gates(
        repo, gates, readers.data_readers
    )

    assert tuple(required) == (test,)
    assert covered == (set() if filters else set(readers.data_readers))
    assert gate_dependency_closure(gates, required.keys(), repo=repo) == (
        gates[0],
        producer,
        test,
    )


_SELECTION_CONTROLS = (
    (
        "1565dedce2",
        "50673ad2a0",
        "tests/cli/test_runtime_source_closure.py::test_backend_source_paths_are_feature_aware",
        True,
        False,
    ),
    (
        "276e114cb1",
        "1d28b13c8f",
        "tests/tools/test_toolchain_env.py::test_llvm_projection_matches_what_ci_exports",
        True,
        False,
    ),
    ("c1d9a4b905", "910dc3acca", "tests/test_gen_native_callable_abi.py", False, False),
    (
        "8222069538",
        "6a529e6163",
        "tests/tools/test_perf_profile_selection.py::test_perfscore_uses_admitted_artifacts_for_explicit_lane",
        True,
        False,
    ),
    (
        "e63b3b6d67^",
        "e63b3b6d67",
        "tests/tools/test_proof_queue.py::test_real_minimal_cargo_link_has_one_selection_per_unit_and_compact_custody",
        True,
        False,
    ),
    (
        "cefbdd49e5^",
        "cefbdd49e5",
        "tests/tools/test_perf_scoreboard.py::test_stock_reference_wheel_is_bound_to_only_its_cpython_command",
        False,
        False,
    ),
    (
        "1b4c799b99^",
        "1b4c799b99",
        "tests/tools/test_proof_queue.py::test_r6_target_version_lanes_cover_every_supported_target_python",
        True,
        True,
    ),
)

_STATIC_SELECTION_CONTROLS = (
    (
        "27bb7dbc3f1^",
        "27bb7dbc3f1",
        LandingMode.PRESUBMIT,
        "python tools/check_typed_facts.py --changed --base {base}",
    ),
    (
        "3b2c0d1801",
        "905ea9e3b5",
        LandingMode.POSTSUBMIT,
        "python tools/check_typed_facts.py --changed --base {base}",
    ),
    (
        "75cb3ce2dc^",
        "75cb3ce2dc",
        LandingMode.POSTSUBMIT,
        "python tools/structural_audit.py --check",
    ),
)


@pytest.fixture(scope="module")
def selection_tree() -> tuple[Path, str]:
    root = consumer_gate.ROOT
    if _git(root, "rev-parse", "--is-shallow-repository").strip() == "true":
        pytest.skip("historical selection controls require the landing history")
    return root, consumer_gate.commit_tree(root, ["tools/proof_plan.toml"])


@pytest.mark.parametrize(
    ("base", "tip", "test", "exact_node", "plan_only"), _SELECTION_CONTROLS
)
def test_consumer_selects_checks_that_a_landing_exposed(
    selection_tree: tuple[Path, str],
    base: str,
    tip: str,
    test: str,
    exact_node: bool,
    plan_only: bool,
) -> None:
    from tools.molt_dev import Git
    from tools.molt_dev_policy import select_landing_gates
    from tools.proof_command_argv import pytest_arguments
    from tools.proof_plan import PLAN_PATH
    from tools.test_dependency_graph import cached_graph, git_blob_reader

    root, tree = selection_tree
    upstream = _git(root, "rev-parse", base).strip()
    # Exclude the witness itself and generated outputs from the historical diff.
    paths = consumer_gate.changed_paths(root, tip, base=base)
    if plan_only:
        changed = [path for path in paths if path == PLAN_PATH]
    else:
        changed = [
            path
            for path in paths
            if path != PLAN_PATH
            and not path.startswith(("tests/", "docs/", ".github/"))
        ]
    assert changed
    _, config, _, gates, _ = select_landing_gates(
        Git(root),
        root,
        tree,
        upstream,
        extra=[],
        trigger_paths=changed,
    )
    if not exact_node:
        readers = cached_graph(root, commit=tree).direct_readers(
            changed, before=git_blob_reader(root, upstream)
        )
        path = test.partition("::")[0]
        if (
            path in readers.importers
            and path not in consumer_gate.importer_needs([path], config).builds
        ):
            return
    for gate in gates:
        if not gate.commit:
            continue
        argv = (
            tuple(split(gate.command))
            if isinstance(gate.command, str)
            else gate.command
        )
        arguments = pytest_arguments(argv, root=root)
        if (
            arguments is not None
            and test in arguments
            and not {"--skip-slow", "-m", "-k"}.intersection(arguments)
        ):
            return
    pytest.fail(f"{base}..{tip} does not run {test} in the consumer gate")


@pytest.mark.parametrize(("base", "tip", "mode", "command"), _STATIC_SELECTION_CONTROLS)
def test_landing_selects_static_checks_that_a_verdict_exposed(
    selection_tree: tuple[Path, str],
    base: str,
    tip: str,
    mode: LandingMode,
    command: str,
) -> None:
    from tools.molt_dev import Git
    from tools.molt_dev_policy import select_landing_gates
    from tools.molt_dev_gates import display

    root, tree = selection_tree
    upstream = _git(root, "rev-parse", base).strip()
    changed = consumer_gate.changed_paths(root, tip, base=base)
    assert changed
    _, _, _, gates, _ = select_landing_gates(
        Git(root),
        root,
        tree,
        upstream,
        extra=[],
        trigger_paths=changed,
        mode=mode,
    )
    assert command.format(base=upstream) in {
        display(gate.command) for gate in gates if gate.static
    }


def test_node_gate_keeps_unselected_data_readers_in_the_receipt(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tools import test_dependency_graph

    test_file = "tests/test_lib.py"
    enclosing = test_file + "::test_value"
    admitted = enclosing + "[value]"
    outstanding = test_file + "::test_other"
    (repo / "pyproject.toml").write_text(
        "[tool.pytest.ini_options]\n"
        'addopts = "-p molt.pytest_memory_guard_config_plugin -p molt.pytest_capacity_plugin"\n',
        encoding="utf-8",
    )
    (repo / test_file).write_text(
        "import pytest\n"
        "@pytest.mark.parametrize('value', [True, False], ids=['value', 'other'])\n"
        "def test_value(value):\n    assert value\n"
        "def test_other():\n    raise AssertionError('postsubmit')\n",
        encoding="utf-8",
    )
    base = _git(repo, "rev-parse", "HEAD").strip()
    _commit_all(repo, "add a second data reader")
    gate = SelectedGate(
        ("python", "-m", "pytest", "-p", "no:cacheprovider", admitted),
        (),
        pytest=True,
    )
    required, covered = consumer_gate.selected_reader_gates(repo, [gate], [enclosing])
    assert required == {gate: (enclosing,)}
    assert covered == set()

    class Graph:
        tests: frozenset[str] = frozenset()

        def direct_readers(
            self, changed: list[str], *, before: object
        ) -> DirectReaders:
            return DirectReaders((), (test_file, enclosing, admitted, outstanding))

    graph = Graph()
    monkeypatch.setattr(test_dependency_graph, "load_graph", lambda root: graph)
    monkeypatch.setattr(
        test_dependency_graph, "cached_graph", lambda root, *, commit: graph
    )
    monkeypatch.setattr(
        consumer_gate, "_selected", lambda root, tree, base: ((gate,), None)
    )
    assert consumer_gate.run(repo, [test_file], base=base, pytest_args=None) == 0
    tree = _git(repo, "rev-parse", "HEAD^{tree}").strip()
    receipt = json.loads(
        consumer_gate.receipt_path(repo, tree).read_text(encoding="utf-8")
    )
    # The selected reader gate runs at landing, never before the commit.
    assert receipt["landing_readers"] == [test_file, enclosing, admitted]
    assert receipt["data_readers"] == [test_file, enclosing, outstanding]


def _pytest_gate(*args: str) -> SelectedGate:
    command = ("python", "-m", "pytest", "-q", "-n", "auto", *args)
    return SelectedGate(command=command, toolchains=(), pytest=True, try_run=True)


def _private_presubmit_run(monkeypatch: pytest.MonkeyPatch) -> None:
    """Run the fixture's complete file without the repository's host policy.

    The fixture repository has no backend, so its prebuild is a no-op. The
    real one built the release backend inside this file's 0.5 GB workers
    (2026-12-11: rustc at 1.4 GB stopped three landings).
    """
    from tools import molt_dev_policy

    monkeypatch.setattr(
        molt_dev_policy, "backend_prebuild_command", lambda: ("python", "-c", "pass")
    )
    monkeypatch.setattr(
        consumer_gate,
        "presubmit_pytest_argv",
        lambda tests, config: [
            consumer_gate.sys.executable,
            "-m",
            "pytest",
            "-q",
            "-p",
            "no:cacheprovider",
            *tests,
        ],
    )
    monkeypatch.setattr(
        consumer_gate, "_pytest_demand", lambda argv, files, *, root: None
    )


def test_a_receipt_proves_the_gates_it_ran_and_no_other(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _graph(monkeypatch, ("tests/test_lib.py",))
    passing = 'python -c "pass"'
    monkeypatch.setattr(
        consumer_gate,
        "_selected",
        lambda *_: ((SelectedGate(passing, ("python",)),), None),
    )
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    tree = consumer_gate.commit_tree(repo, ["lib.py"])
    assert consumer_gate.proven_gates(repo, tree) is None

    _private_presubmit_run(monkeypatch)
    assert consumer_gate.run(repo, ["lib.py"], pytest_args=None) == 0
    proven = consumer_gate.proven_gates(repo, tree)
    assert proven is not None
    # The receipt ran these: the static command, and the importer under
    # presubmit's --skip-slow (a -k selection only narrows the file).
    assert proven(SelectedGate(command=passing, toolchains=()))
    assert proven(_pytest_gate("--maxfail=1", "--skip-slow", "tests/test_lib.py"))
    assert proven(
        _pytest_gate("-k", "value", "--skip-slow", "tests/test_lib.py::test_value")
    )
    # It did not run these: another static command, a cohort that runs slow
    # tests, a file it never ran, or a directory of files.
    assert not proven(SelectedGate(command='python -c "1"', toolchains=()))
    assert not proven(_pytest_gate("tests/test_lib.py"))
    assert not proven(_pytest_gate("--skip-slow", "tests/test_lib.py", "tests/t.py"))
    assert not proven(_pytest_gate("--skip-slow", "tests"))
    path = consumer_gate.receipt_path(repo, tree)
    receipt = json.loads(path.read_text(encoding="utf-8"))
    del receipt["backend_profile"]
    path.write_text(json.dumps(receipt), encoding="utf-8")
    legacy = consumer_gate.proven_gates(repo, tree)
    assert legacy is not None and not legacy(
        _pytest_gate("--skip-slow", "tests/test_lib.py")
    )
    # A different tree has no receipt.
    (repo / "lib.py").write_text("VALUE = 3\n", encoding="utf-8")
    assert (
        consumer_gate.proven_gates(repo, consumer_gate.commit_tree(repo, ["lib.py"]))
        is None
    )


def test_a_scoped_or_legacy_receipt_cannot_prove_a_whole_importer_file(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _graph(monkeypatch, ("tests/test_lib.py",))
    passing = 'python -c "pass"'
    commit = 'python -c "assert True"'
    monkeypatch.setattr(
        consumer_gate,
        "_selected",
        lambda *_: (
            (
                SelectedGate(passing, ("python",)),
                SelectedGate(commit, ("python", "cargo"), commit=True),
            ),
            None,
        ),
    )
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    (repo / "tests/test_lib.py").write_text(
        "def test_selected():\n    assert True\n\n"
        "def test_unselected():\n    assert False, 'not exercised by -k'\n",
        encoding="utf-8",
    )
    assert (
        consumer_gate.run(
            repo, ["lib.py"], pytest_args=["-k", "selected and not unselected"]
        )
        == 0
    )
    tree = consumer_gate.commit_tree(repo, ["lib.py"])
    path = consumer_gate.receipt_path(repo, tree)
    receipt = json.loads(path.read_text(encoding="utf-8"))
    assert receipt["canonical_presubmit"] is False
    assert "-k" in receipt["pytest_argv"]
    for legacy in (False, True):
        if legacy:
            del receipt["canonical_presubmit"]
            path.write_text(json.dumps(receipt), encoding="utf-8")
        proven = consumer_gate.proven_gates(repo, tree)
        assert proven is not None
        assert proven(SelectedGate(command=passing, toolchains=()))
        assert not proven(
            SelectedGate(command=commit, toolchains=("cargo",), commit=True)
        )
        assert not proven(_pytest_gate("--skip-slow", "tests/test_lib.py"))
        assert not proven(
            _pytest_gate("--skip-slow", "tests/test_lib.py::test_unselected")
        )


def test_a_failing_commit_gate_still_runs_and_names_the_importers(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    seen = _graph(monkeypatch, ("tests/test_lib.py",))
    static = 'python -c "raise SystemExit(3)"'
    later = 'python -c "raise SystemExit(5)"'
    failing = 'python -c "import sys; sys.exit(4)"'
    monkeypatch.setattr(
        consumer_gate,
        "_selected",
        lambda *_: (
            (
                SelectedGate(static, ("python",)),
                SelectedGate(failing, ("python", "cargo"), commit=True),
                SelectedGate(later, ("python", "cargo"), commit=True),
            ),
            None,
        ),
    )
    (repo / "tests/test_lib.py").write_text(
        "def test_value():\n    assert False\n", encoding="utf-8"
    )
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    tree = consumer_gate.commit_tree(repo, ["lib.py"])

    assert consumer_gate.run(repo, ["lib.py"], pytest_args=[]) == 1
    assert seen == [["lib.py"]]
    receipt = json.loads(
        consumer_gate.receipt_path(repo, tree).read_text(encoding="utf-8")
    )
    assert receipt["status"] == "failure"
    assert receipt["failed_static_gates"] == [static]
    assert receipt["failed_commit_gates"] == [failing, later]
    assert receipt["failed_tests"] == ["tests/test_lib.py::test_value"]
    assert consumer_gate.proven_gates(repo, tree) is None


def test_a_failing_commit_gate_blocks_the_receipt_and_no_receipt_proves_one(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _graph(monkeypatch, ())
    failing = 'python -c "import sys; sys.exit(4)"'
    passing = 'python -c "pass"'
    commits = [failing]
    monkeypatch.setattr(
        consumer_gate,
        "_selected",
        lambda *_: (
            tuple(
                SelectedGate(command, ("python", "cargo"), commit=True)
                for command in commits
            ),
            None,
        ),
    )
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    tree = consumer_gate.commit_tree(repo, ["lib.py"])

    assert consumer_gate.run(repo, ["lib.py"], pytest_args=[]) == 1
    assert consumer_gate.proven_gates(repo, tree) is None
    commits[:] = [passing]
    assert consumer_gate.run(repo, ["lib.py"], pytest_args=[]) == 0
    receipt = json.loads(
        consumer_gate.receipt_path(repo, tree).read_text(encoding="utf-8")
    )
    assert receipt["status"] == "success"
    proven = consumer_gate.proven_gates(repo, tree)
    assert proven is not None
    cargo = ("python", "rustc", "cargo")
    # A commit gate proves itself by its gate key, never by the receipt.
    assert not proven(SelectedGate(command=passing, toolchains=cargo, commit=True))
    assert not proven(SelectedGate(command=passing, toolchains=cargo))


def test_a_runtime_change_selects_the_reached_lib_tests_before_commit() -> None:
    # HF-937: no molt-runtime lib test ran on any path to main. The plan's
    # `commit = true` rules make the consumer gate run the runtime gate, and
    # clippy before it, so a lint fails before the commit, not in `land`.
    # The whole lib tests of every reached crate run there too.
    root = consumer_gate.ROOT
    path = "runtime/molt-runtime/src/math_bridge.rs"
    with tempfile.TemporaryDirectory() as scratch:
        env = dict(os.environ, GIT_INDEX_FILE=str(Path(scratch) / "index"))
        changed = (root / path).read_bytes() + b"\n// probe\n"
        blob = (
            run_guarded_test_process(
                ["git", "-C", str(root), "hash-object", "-w", "--stdin"],
                input=changed,
                text=False,
                check=True,
            )
            .stdout.decode()
            .strip()
        )
        for argv in (
            ["read-tree", consumer_gate.commit_tree(root, ["tools/proof_plan.toml"])],
            ["update-index", "--cacheinfo", f"100644,{blob},{path}"],
        ):
            run_guarded_test_process(
                ["git", "-C", str(root), *argv], env=env, check=True
            )
        tree = run_guarded_test_process(
            ["git", "-C", str(root), "write-tree"], env=env, check=True
        ).stdout.strip()
    from tools.molt_dev_gates import display

    selected = [
        display(gate.command)
        for gate in consumer_gate._selected(root, tree, "HEAD")[0]
        if gate.commit and not gate.static
    ]
    assert any("tools/run_runtime_test_gate.py" in command for command in selected)
    assert any("tools/check_changed_clippy.py" in command for command in selected)
    assert any("tools/check_changed_crate_tests.py" in command for command in selected)


def test_the_batch_reuses_only_a_receipt_run_on_exactly_the_tree(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _graph(monkeypatch, ("tests/test_lib.py",))
    (repo / ".gitignore").write_text("__pycache__/\n", encoding="utf-8")
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    paths = [".gitignore", "lib.py"]
    gate = _pytest_gate("--skip-slow", "tests/test_lib.py")

    _private_presubmit_run(monkeypatch)
    assert consumer_gate.run(repo, paths, pytest_args=None) == 0
    tree = consumer_gate.commit_tree(repo, paths)
    exact = consumer_gate.proven_gates(repo, tree, exact=True)
    assert exact is not None and exact(gate)

    # The working tree can still be committed after a known main failure or
    # a successful isolated retry. Neither produces a passing cohort result.
    receipt_path = consumer_gate.receipt_path(repo, tree)
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    for field in ("preexisting_failures", "flaky_reruns"):
        receipt_path.write_text(
            json.dumps({**receipt, field: ["tests/test_lib.py::test_value"]}),
            encoding="utf-8",
        )
        exact = consumer_gate.proven_gates(repo, tree, exact=True)
        assert exact is not None and not exact(gate)
    receipt_path.write_text(json.dumps(receipt), encoding="utf-8")

    # An untracked file the tree lacks could have made the tests pass.
    (repo / "helper.py").write_text("X = 1\n", encoding="utf-8")
    assert consumer_gate.run(repo, paths, pytest_args=None) == 0
    assert consumer_gate.proven_gates(repo, tree, exact=True) is None


def test_a_test_failing_on_the_base_too_is_main_red_not_the_changes(
    repo: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # 2026-11-15: tests that failed on clean main blocked the receipt of every
    # change broad enough to select them, so nothing touching dx.py could be
    # committed. Chromium's "without patch" retry: a failure the base commit
    # reproduces is main's defect, recorded, and does not block the change.
    # The old ten-case limit discarded the entire failing shard.
    names = [f"test_value_{n}" for n in range(11)]
    (repo / "tests/test_lib.py").write_text(
        "".join(f"def {name}():\n    assert False, 'red on main'\n" for name in names),
        encoding="utf-8",
    )
    _commit(repo, "main is red")
    _graph(monkeypatch, ("tests/test_lib.py",))
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    paths = ["lib.py"]
    assert consumer_gate.run(repo, paths, pytest_args=["-p", "no:cacheprovider"]) == 0
    assert (
        capsys.readouterr()
        .out.splitlines()[-1]
        .startswith("consumer-gate: MAIN IS RED: 11 test(s) fail on ")
    )
    receipt = json.loads(
        consumer_gate.receipt_path(
            repo, consumer_gate.commit_tree(repo, paths)
        ).read_text(encoding="utf-8")
    )
    assert receipt["preexisting_failures"] == [
        f"tests/test_lib.py::{name}" for name in names
    ]
    assert receipt["flaky_reruns"] is None
    # The temporary base worktree is gone.
    assert len(_git(repo, "worktree", "list").splitlines()) == 1


def test_parent_checkout_recovers_only_after_the_last_guard_closes(
    repo: Path, tmp_path: Path
) -> None:
    import time

    from tools.driver_errors import DriverError
    from tools.landing_verdicts import parent_checkout
    from tools.molt_dev import Git

    git = Git(repo)
    base = git.head_sha()
    # Lose the controller without unwinding the Python context manager.
    lost = run_guarded_test_process(
        [
            sys.executable,
            "-B",
            "-c",
            "import os, sys\n"
            "from pathlib import Path\n"
            "from tools.molt_dev import Git\n"
            "from tools.landing_verdicts import parent_checkout\n"
            "with parent_checkout(Git(Path(sys.argv[1])), sys.argv[2]) as root:\n"
            "    print(root, flush=True)\n"
            "    os._exit(42)\n",
            str(repo),
            base,
        ],
        cwd=consumer_gate.ROOT,
        timeout=30,
    )
    assert lost.returncode == 42, lost.stderr
    root = Path(lost.stdout.strip().splitlines()[-1])
    assert set(git.worktree_paths()) == {repo.resolve(), root}
    # The guard belongs to the controller checkout, the reader to its base.
    ready = tmp_path / "reader"
    reader = consumer_gate._COMMANDS.start_guarded(
        [
            sys.executable,
            "-B",
            "-c",
            "import pathlib, sys, time\n"
            "pathlib.Path(sys.argv[1]).touch()\n"
            "time.sleep(90)\n",
            str(ready),
        ],
        cwd=root,
        timeout=60,
    )
    try:
        deadline = time.monotonic() + 20
        while not ready.exists() and time.monotonic() < deadline:
            time.sleep(0.02)
        assert ready.exists(), reader.evidence_path
        with pytest.raises(DriverError, match="base checkout still in use"):
            with parent_checkout(git, base):
                pytest.fail("reused a live reader's checkout")
        assert Git(root).head_sha() == base
    finally:
        reader.cancel_and_wait()
    dirty = root / "lib.py"
    original = dirty.read_bytes()
    dirty.write_bytes(b"VALUE = 'retained'\n")
    with pytest.raises(DriverError, match="clean selected source"):
        with parent_checkout(git, base):
            pytest.fail("removed dirty work while recovering the old checkout")
    assert dirty.read_bytes() == b"VALUE = 'retained'\n"
    dirty.write_bytes(original)
    with parent_checkout(git, base) as recovered:
        assert recovered == root
        with parent_checkout(git, base) as concurrent:
            assert concurrent != recovered
            assert Git(recovered).head_sha() == Git(concurrent).head_sha() == base
    assert git.worktree_paths() == (repo.resolve(),)


@pytest.mark.parametrize("state", ["adding", "removing"])
@pytest.mark.parametrize(
    "left", ["record", "unnamed", "registration", "no-git-file", "whole"]
)
def test_parent_checkout_finishes_what_a_killed_git_left(
    repo: Path, tmp_path: Path, state: str, left: str
) -> None:
    """A kill while Git made or removed a base checkout refused each later
    comparison in that slot until a person repaired it (2026-12-30)."""
    from molt.exact_json import write_exact
    from tools.landing_verdicts import parent_checkout
    from tools.molt_dev import Git
    from tools.molt_dev_queue import queue_paths

    git = Git(repo)
    base = git.head_sha()
    paths = queue_paths(repo)
    name = f"{paths.sandbox.name}-base-0"
    root = paths.sandbox.with_name(name)
    admin = paths.root.parents[1] / "worktrees" / name
    if left == "unnamed":
        admin.mkdir(parents=True)
    elif left != "record":
        root.parent.mkdir(parents=True, exist_ok=True)
        _git(repo, "worktree", "add", "-q", "--detach", str(root), base)
        if left == "registration":
            root.rename(tmp_path / "elsewhere")
        elif left == "no-git-file":
            (root / ".git").unlink()
    if left != "record" and state == "adding":
        (admin / "locked").write_text("initializing", encoding="utf-8")
    owner = paths.root / f"{name}.json"
    owner.parent.mkdir(parents=True, exist_ok=True)
    write_exact(owner, {state: str(root)})

    with parent_checkout(git, base) as recovered:
        assert recovered == root and Git(root).head_sha() == base
    assert git.worktree_paths() == (repo.resolve(),)
    assert not owner.exists() and not root.exists() and not admin.exists()


@pytest.mark.host("non_windows", "a child inherits the lock's open file")
def test_git_holds_the_base_slot_of_a_killed_comparison(
    repo: Path, tmp_path: Path
) -> None:
    """The next holder removes a half-made checkout, so it must not start
    while the dead comparison's Git still writes there."""
    import fcntl
    import time
    from concurrent.futures import ThreadPoolExecutor
    from types import SimpleNamespace
    from typing import cast

    from molt.file_locks import _FileLockHandle
    from tools.landing_verdicts import _change_worktrees
    from tools.molt_dev import Git

    started, finish = tmp_path / "started", tmp_path / "finish"
    hooks = Path(_git(repo, "rev-parse", "--absolute-git-dir").strip()) / "hooks"
    hooks.mkdir(exist_ok=True)
    hook = hooks / "post-checkout"
    hook.write_text(
        f"#!/bin/sh\ntouch '{started}'\n"
        f"while [ ! -e '{finish}' ]; do sleep 0.05; done\n",
        encoding="utf-8",
    )
    hook.chmod(0o755)
    lock = tmp_path / "slot.lock"
    held = lock.open("w+b", buffering=0)
    fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
    slot = cast(_FileLockHandle, SimpleNamespace(file=held))
    with ThreadPoolExecutor(max_workers=1) as pool, lock.open("rb") as successor:
        adding = pool.submit(
            _change_worktrees,
            Git(repo),
            slot,
            "add",
            "--detach",
            "--quiet",
            str(tmp_path / "base"),
            "HEAD",
        )
        try:
            deadline = time.monotonic() + 30
            while not started.exists():
                assert time.monotonic() < deadline, "Git ran no hook"
                time.sleep(0.02)
            held.close()  # What the kernel does for a killed comparison.
            with pytest.raises(BlockingIOError):
                fcntl.flock(successor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        finally:
            finish.touch()
        adding.result(timeout=30)
        fcntl.flock(successor, fcntl.LOCK_EX | fcntl.LOCK_NB)


def test_a_hung_base_rerun_is_stopped_and_proves_no_main_defect(
    repo: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    # 2026-11-18: the base rerun's backend daemon never exited and held the
    # host slot for 41 minutes; every other lane's gate queued behind it. The
    # rerun is bounded, and a hang on the base is not main's defect.
    import time

    (repo / "tests/test_lib.py").write_text(
        "import time\n\nimport lib\n\n\ndef test_value():\n"
        "    if lib.VALUE == 1:\n        time.sleep(120)\n    assert False\n",
        encoding="utf-8",
    )
    _commit(repo, "a test that hangs on the base")
    _graph(monkeypatch, ("tests/test_lib.py",))
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    monkeypatch.setattr(consumer_gate, "RERUN_TIMEOUT_S", 5)
    paths = ["lib.py"]
    started = time.monotonic()
    assert consumer_gate.run(repo, paths, pytest_args=["-p", "no:cacheprovider"]) == 1
    assert time.monotonic() - started < 60
    assert "base rerun ran past 5 s and was stopped" in capsys.readouterr().err
    assert consumer_gate.check(repo, paths) == 1
    assert len(_git(repo, "worktree", "list").splitlines()) == 1


def test_failed_node_ids_count_each_junit_node_once(tmp_path: Path) -> None:
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_lib.py").touch()
    report = tmp_path / "importers.xml"
    names = [f"test_value_{index}" for index in range(11)]
    cases = [
        f'<testcase classname="tests.test_lib" name="{name}"><failure/></testcase>'
        for name in names
    ]
    cases.insert(
        1,
        '<testcase classname="tests.test_lib" name="test_value_0"><error/></testcase>',
    )
    report.write_text("<testsuite>" + "".join(cases) + "</testsuite>", encoding="utf-8")

    assert consumer_gate._failed_node_ids(tmp_path, report) == [
        f"tests/test_lib.py::{name}" for name in names
    ]


def test_the_owners_bypass_runs_static_gates_and_own_tests_and_records_the_rest(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Owner direction 2026-11-15: velocity work lands directly, bypassing the
    # expensive importer suites; the receipt says so and names what it skipped.
    (repo / "tests/test_other.py").write_text(
        "def test_other():\n    assert False, 'an importer the bypass skips'\n",
        encoding="utf-8",
    )
    _commit_all(repo, "an importer that fails")
    _graph(monkeypatch, ("tests/test_lib.py", "tests/test_other.py"))
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    (repo / "tests/test_lib.py").write_text(
        "def test_value():\n    assert True\n\ndef test_new():\n    assert True\n",
        encoding="utf-8",
    )
    paths = ["lib.py", "tests/test_lib.py"]
    assert (
        consumer_gate.run(
            repo,
            paths,
            pytest_args=["-p", "no:cacheprovider"],
            bypass_importers="unblock landings",
        )
        == 0
    )
    receipt = json.loads(
        consumer_gate.receipt_path(
            repo, consumer_gate.commit_tree(repo, paths)
        ).read_text(encoding="utf-8")
    )
    assert receipt["bypass"] == "unblock landings"
    assert receipt["importers"] == ["tests/test_lib.py"]
    assert receipt["bypassed_importers"] == ["tests/test_other.py"]
    assert consumer_gate.check(repo, paths) == 0


def test_the_bypass_leaves_own_landing_built_tests_to_the_landing(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # 2026-11-29: a bypass ran a changed test_cli_smoke.py, whose proof command
    # needs a compiler build; it built backends cold under host load and timed
    # out. The landing builds those artifacts and runs such tests, as it does
    # for landing-built importers.
    (repo / "tests/test_built.py").write_text(
        "def test_built():\n    assert False, 'needs a landing-built artifact'\n",
        encoding="utf-8",
    )
    _commit_all(repo, "a landing-built test")
    _graph(monkeypatch, ("tests/test_lib.py",))
    monkeypatch.setattr(
        consumer_gate,
        "importer_needs",
        lambda root, config: consumer_gate.ImporterNeeds(
            {"tests/test_built.py": ("wasm.build.shared-runtime",)}, {}
        ),
    )
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    (repo / "tests/test_built.py").write_text(
        "def test_built():\n    assert False, 'still needs the artifact'\n",
        encoding="utf-8",
    )
    paths = ["lib.py", "tests/test_built.py"]
    assert (
        consumer_gate.run(
            repo,
            paths,
            pytest_args=["-p", "no:cacheprovider"],
            bypass_importers="unblock landings",
        )
        == 0
    )
    receipt = json.loads(
        consumer_gate.receipt_path(
            repo, consumer_gate.commit_tree(repo, paths)
        ).read_text(encoding="utf-8")
    )
    assert receipt["importers"] == []
    assert receipt["landing_built_importers"] == {
        "tests/test_built.py": ["wasm.build.shared-runtime"]
    }


def _commit_all(repo: Path, message: str) -> None:
    _git(repo, "add", "-A")
    _commit(repo, message)


def test_an_importer_run_asks_one_worker_per_file_at_its_declared_memory(
    tmp_path: Path,
) -> None:
    # The host grants shares by this demand (molt.host_capacity): a 13-file
    # gate no longer holds the whole development class.
    from molt import host_capacity

    root = Path(consumer_gate.__file__).resolve().parents[1]
    from tools.molt_dev_policy import GateConfig

    argv = consumer_gate.presubmit_pytest_argv(
        ["tests/tools/test_consumer_gate.py"] * 13,
        GateConfig.load(root / "tools/proof_plan.toml"),
    )
    demand = consumer_gate._pytest_demand(argv, 13, root=root)
    unit = next(
        float(word.split("=", 1)[1])
        for word in argv
        if word.startswith("--molt-worker-memory-gb=")
    )
    half = (host_capacity.cpu_count() + 1) // 2
    unit_bytes = int(unit * 1024**3)
    assert demand == host_capacity.Demand(max(13, half), unit_bytes, minimum_cpus=1)
    budget = host_capacity.HostBudget(cpus=6, memory_bytes=6 * unit_bytes)
    active = host_capacity.Lease(4, 4 * unit_bytes, None)
    lease = host_capacity.admit(budget, demand, [active])
    assert isinstance(lease, host_capacity.Lease)
    assert (lease.cpus, lease.memory_bytes) == (2, 2 * unit_bytes)
    # One file still asks for half the host: it may hold thousands of tests.
    assert consumer_gate._pytest_demand(argv, 1, root=root).cpus == half


@pytest.mark.parametrize("prebuild", [False, True])
def test_the_farm_runs_the_presubmit_importer_session_at_head(
    repo: Path, monkeypatch: pytest.MonkeyPatch, prebuild: bool
) -> None:
    """The farm runs the same presubmit command with its own interpreter, as
    one pytest gate at the checkout's HEAD; a farm failure is reported with
    the farm's JUnit report."""
    from tools import trunk_landing

    sent: list[tuple[str, list[SelectedGate], str]] = []
    logs = repo / "farm-logs"
    logs.mkdir()

    def remote(
        root: Path,
        head: str,
        gates: list[SelectedGate],
        *,
        config: object,
        purpose: trunk_landing.FarmPurpose,
    ) -> trunk_landing.RemoteRun:
        # Lane work, not a landing: it never takes the integration slot.
        assert purpose is trunk_landing.FarmPurpose.EXEC
        sent.append((head, gates, purpose))
        return trunk_landing.RemoteRun(
            [(1.0, "pytest")], logs, "pytest failed", passed=(0,) if prebuild else ()
        )

    monkeypatch.setattr(trunk_landing, "run_remote_keep_going", remote)
    monkeypatch.setattr(
        consumer_gate,
        "presubmit_pytest_argv",
        lambda tests, config: ["/mac/python", "-m", "pytest", "-q", *tests],
    )
    from tools import molt_dev_policy

    monkeypatch.setattr(molt_dev_policy.GateConfig, "load", lambda _path: object())
    run, reports, command = consumer_gate._run_importers_on_farm(
        repo, {("node", "python"): ("tests/test_x.py",)}, "farm-a", prebuild, None
    )
    head = consumer_gate._git(repo, "rev-parse", "HEAD^{commit}")
    assert run.failure and reports == [
        logs / ("gate-002.junit.xml" if prebuild else "gate-001.junit.xml")
    ]
    assert command[:3] == ["python", "-m", "pytest"] and "tests/test_x.py" in command
    ((sent_head, gates, host),) = sent
    assert (sent_head, host) == (head, "exec")
    if prebuild:
        assert gates[0].command == molt_dev_policy.backend_prebuild_command()
    assert len(gates) == 1 + int(prebuild)
    assert gates[-1].pytest and gates[-1].toolchains == ("node", "python")


@pytest.mark.parametrize("deferred", [False, True])
def test_farm_importers_require_proof_in_the_selected_cell(
    repo: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path, deferred: bool
) -> None:
    from tools import trunk_landing

    path = "tests/test_lib.py"
    node = f"{path}::test_value"
    (repo / path).write_text(
        "import pytest\n\ndef test_value():\n    pytest.skip('requires the farm')\n",
        encoding="utf-8",
    )
    _commit_all(repo, "importer only runs on the farm")
    report = tmp_path / "farm.junit.xml"
    report.write_text(
        '<testsuite><testcase classname="tests.test_lib" name="test_value">'
        f'<properties><property name="molt_nodeid" value="{node}"/></properties>'
        '<failure message="failed on Linux"/></testcase></testsuite>',
        encoding="utf-8",
    )
    _graph(monkeypatch, (path,))
    monkeypatch.setattr(consumer_gate, "_farm_host_for", lambda *_: "molt-linux")
    remote = (
        trunk_landing.RemoteRun([], tmp_path, None, deferred=(0, 1))
        if deferred
        else trunk_landing.RemoteRun([(1.0, "pytest")], tmp_path, "test failed")
    )
    monkeypatch.setattr(
        consumer_gate,
        "_run_importers_on_farm",
        lambda *_: (remote, [tmp_path / "absent.xml" if deferred else report], []),
    )

    result = consumer_gate.run(repo, [path], pytest_args=None, base="HEAD^")
    tree = consumer_gate.commit_tree(repo, [path])
    receipt = json.loads(
        consumer_gate.receipt_path(repo, tree).read_text(encoding="utf-8")
    )
    if deferred:
        assert result == 0
        assert receipt["owed_importers"] == [path]
        assert receipt["importers"] == []
        assert receipt["junit"] is None
        proven = consumer_gate.proven_gates(repo, tree, exact=True)
        assert proven is not None and not proven(_pytest_gate("--skip-slow", path))
    else:
        assert result == 1
        assert consumer_gate.passing_receipt(repo, tree) is None
        assert receipt["failed_tests"] == [node]


def test_local_partial_run_cannot_cache_a_full_importer_pass(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    first, other = "tests/test_lib.py", "tests/test_other.py"
    (repo / other).write_text("def test_other():\n    assert False\n", encoding="utf-8")
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    _graph(monkeypatch, (first, other))
    _private_presubmit_run(monkeypatch)
    paths = ["lib.py", other]
    tree = consumer_gate.commit_tree(repo, paths)
    group = consumer_gate.RefusedGroup(("macos",), (other,), "needs macOS")
    with monkeypatch.context() as partial:
        partial.setattr(
            consumer_gate,
            "admit_importer_groups",
            lambda *_: (
                consumer_gate.proof_child_environment(os.environ),
                (first,),
                (group,),
                {},
            ),
        )
        assert consumer_gate.run(repo, paths, pytest_args=None) == 0
    proven = consumer_gate.proven_gates(repo, tree, exact=True)
    assert proven is not None
    assert proven(_pytest_gate("--skip-slow", first))
    assert not proven(_pytest_gate("--skip-slow", other))
    assert not proven(_pytest_gate("--skip-slow", first, other))
    # Once both files are admitted the newly runnable failure must surface.
    assert consumer_gate.run(repo, paths, pytest_args=None) == 1


@pytest.mark.parametrize(
    ("flaky", "drift"), [(True, False), (False, False), (True, True)]
)
def test_only_the_independently_green_shard_is_reused(
    repo: Path,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    flaky: bool,
    drift: bool,
) -> None:
    from tools import molt_dev_policy
    from tools.proof_plan import PytestMemoryUnits

    first, second = "tests/test_lib.py", "tests/test_other.py"
    counts = tmp_path / "calls"
    for path, label in ((first, "a"), (second, "b")):
        (repo / path).write_text(
            "from pathlib import Path\n"
            "def test_value():\n"
            f"    calls = Path({str(counts)!r})\n"
            f"    with calls.open('a', encoding='utf-8') as out: out.write({label!r})\n"
            + (
                "    if calls.read_text(encoding='utf-8').count('a') == 2:\n"
                "        Path('lib.py').write_text('VALUE = 3', encoding='utf-8')\n"
                if path == first and drift
                else ""
            )
            + (
                f"    assert {flaky} and calls.read_text(encoding='utf-8').count('a') % 2 == 0\n"
                if path == first
                else ""
            ),
            encoding="utf-8",
        )
    (repo / ".gitignore").write_text("__pycache__/\n", encoding="utf-8")
    _commit_all(repo, "two importer shards")
    (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    _graph(monkeypatch, (first, second))
    _private_presubmit_run(monkeypatch)
    config = molt_dev_policy.GateConfig(PytestMemoryUnits((), root=repo), root=repo)
    monkeypatch.setattr(consumer_gate, "_selected", lambda *_: ((), config))
    monkeypatch.setattr(molt_dev_policy, "PYTEST_SHARD_FILES", 1)
    monkeypatch.setattr(
        consumer_gate,
        "admit_importer_groups",
        lambda *_: (
            consumer_gate.proof_child_environment(os.environ),
            (first, second),
            (),
            {},
        ),
    )
    assert consumer_gate.run(repo, ["lib.py"], pytest_args=None) == int(drift)
    if drift:
        assert (repo / "lib.py").read_text(encoding="utf-8") == "VALUE = 3"
        (repo / "lib.py").write_text("VALUE = 2\n", encoding="utf-8")
    assert consumer_gate.run(repo, ["lib.py"], pytest_args=None) == 0
    # A clean shard is reusable only if both runs saw the same tree.
    reruns = "aa" if flaky else "aaa"
    assert counts.read_text(encoding="utf-8") == reruns + "b" + reruns + (
        "b" if drift else ""
    )


def test_ambient_pytest_options_cannot_replace_the_importer_session(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = "tests/test_lib.py"
    (repo / path).write_text(
        "from pathlib import Path\n"
        "import os\n"
        "def test_value():\n"
        "    assert not any(name in os.environ for name in (\n"
        "        'PYTEST_ADDOPTS', 'PYTEST_PLUGINS', 'PYTEST_DISABLE_PLUGIN_AUTOLOAD'\n"
        "    ))\n"
        "    Path('executed').touch()\n",
        encoding="utf-8",
    )
    _graph(monkeypatch, (path,))
    monkeypatch.setenv("PYTEST_ADDOPTS", "--collect-only")
    monkeypatch.setenv("PYTEST_PLUGINS", "a_plugin_that_does_not_exist")
    monkeypatch.setenv("PYTEST_DISABLE_PLUGIN_AUTOLOAD", "1")

    assert consumer_gate.run(repo, [path], pytest_args=[]) == 0
    assert (repo / "executed").is_file()
